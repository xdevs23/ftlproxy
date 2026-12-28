// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::path::PathBuf;
use std::ptr::{self, NonNull};
use std::slice;
use std::sync::Arc;

use ftlproxy_exec_local::{Exports, LocalSession, NodeFile, SessionTables};
use ftlproxy_executor::{Session, discard_events};
use ftlproxy_host_driver::device_file::{drm_version, ioctl};
use ftlproxy_host_driver::{DeviceFile, Mapped, Node, page_size, prime, wire_errno};
use ftlproxy_uapi::drm::{
    DRM_IOCTL_GEM_CLOSE, DRM_IOCTL_MODE_CREATE_DUMB, DRM_IOCTL_MODE_MAP_DUMB, DrmGemClose,
    DrmModeCreateDumb, DrmModeMapDumb,
};
use ftlproxy_uapi_xe::{DRM_IOCTL_XE_GEM_CREATE, DrmXeGemCreate};
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::session::{ChangeList, ExportId, ObjectId, Range};
use ftlproxy_wire::{Errno, SessionId, segment};
use rustix::mm::{MapFlags, ProtFlags};
use zerocopy::{FromBytes, IntoBytes};

fn xe_vendor() -> Vendor {
    Vendor::from_drm_name(ftlproxy_xe::DRIVER_NAME.as_bytes()).unwrap()
}

const VGEM: &[u8] = b"vgem";

const SIZE: u64 = 4 * 4096;

fn vgem_node() -> PathBuf {
    let mut nodes: Vec<PathBuf> = (fs::read_dir("/dev/dri").expect("the kernel has DRM nodes"))
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_str().unwrap();
            name.starts_with("card")
        })
        .collect();
    nodes.sort();
    let vgem = nodes.into_iter().find(|path| {
        let file = open(path);
        drm_version(file.as_fd()).unwrap().name == VGEM
    });
    vgem.expect("a card node of vgem")
}

fn open(path: &PathBuf) -> File {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap()
}

fn create_dumb(file: BorrowedFd<'_>, size: u64) -> Result<u32, Errno> {
    let page = page_size().get();
    let mut create = DrmModeCreateDumb {
        width: u32::try_from(page).unwrap(),
        height: u32::try_from(size / page).unwrap(),
        bpp: 8,
        ..Default::default()
    };
    // SAFETY: the struct is the argument of the command, and the kernel follows none of its
    // fields.
    unsafe { ioctl(file, DRM_IOCTL_MODE_CREATE_DUMB, (&raw mut create).cast()) }?;
    assert_eq!(
        create.size, size,
        "vgem gives the dumb buffer the size asked for"
    );
    Ok(create.handle)
}

fn close_object(file: BorrowedFd<'_>, handle: u32) {
    let mut close = DrmGemClose { handle, pad: 0 };
    // SAFETY: as in `create_dumb`.
    unsafe { ioctl(file, DRM_IOCTL_GEM_CLOSE, (&raw mut close).cast()) }.unwrap();
}

struct DumbMapping {
    start: NonNull<u8>,
    len: usize,
}

// SAFETY: the mapping is memory that any thread may reach, which `read` and `write` copy.
unsafe impl Send for DumbMapping {}
// SAFETY: as for `Send`.
unsafe impl Sync for DumbMapping {}

impl DumbMapping {
    fn new(file: BorrowedFd<'_>, handle: u32, size: u64) -> Result<DumbMapping, Errno> {
        let mut map = DrmModeMapDumb {
            handle,
            ..Default::default()
        };
        // SAFETY: as in `create_dumb`.
        unsafe { ioctl(file, DRM_IOCTL_MODE_MAP_DUMB, (&raw mut map).cast()) }?;
        let len = usize::try_from(size).unwrap();
        let protection = ProtFlags::READ | ProtFlags::WRITE;
        // SAFETY: a new mapping at an address that the kernel picks overlaps no memory in use.
        let start = unsafe {
            rustix::mm::mmap(
                ptr::null_mut(),
                len,
                protection,
                MapFlags::SHARED,
                file,
                map.offset,
            )
        };
        let start = start.map_err(wire_errno)?;
        Ok(DumbMapping {
            start: NonNull::new(start.cast()).unwrap(),
            len,
        })
    }

    fn bytes(&self, offset: usize, len: usize) -> NonNull<u8> {
        assert!(offset + len <= self.len, "a copy beyond the mapping");
        // SAFETY: the offset lies within the mapping, as asserted.
        unsafe { self.start.add(offset) }
    }
}

impl Mapped for DumbMapping {
    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), Errno> {
        let from = self.bytes(offset, out.len());
        // SAFETY: the bytes lie within the mapping, which the kernel backs with the pages of the
        // object, and nothing of the test refers to them as a Rust value.
        unsafe { ptr::copy_nonoverlapping(from.as_ptr(), out.as_mut_ptr(), out.len()) };
        Ok(())
    }

    fn write(&self, offset: usize, bytes: &[u8]) -> Result<(), Errno> {
        let to = self.bytes(offset, bytes.len());
        // SAFETY: as in `read`.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), to.as_ptr(), bytes.len()) };
        Ok(())
    }

    fn address(&self, offset: usize) -> u64 {
        self.bytes(offset, 0).as_ptr().addr() as u64
    }
}

impl Drop for DumbMapping {
    fn drop(&mut self) {
        // SAFETY: the mapping is this one, and no reference into it outlives it.
        unsafe { rustix::mm::munmap(self.start.as_ptr().cast(), self.len) }.unwrap();
    }
}

struct VgemNode(Arc<File>);

impl DeviceFile for VgemNode {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        if cmd != DRM_IOCTL_XE_GEM_CREATE {
            // SAFETY: the caller vouches for the argument.
            return unsafe { ioctl(self.0.as_fd(), cmd, arg) };
        }
        // SAFETY: the caller passes the argument struct of the command, which has the size that
        // the command encodes.
        let args = unsafe { slice::from_raw_parts_mut(arg.cast(), ftlproxy_uapi::ioc_size(cmd)) };
        let mut create = DrmXeGemCreate::read_from_bytes(args).unwrap();
        create.handle = create_dumb(self.0.as_fd(), create.size)?;
        args.copy_from_slice(create.as_bytes());
        Ok(())
    }
}

impl Node for VgemNode {
    fn map(&self, handle: u32, size: u64) -> Result<Arc<dyn Mapped>, Errno> {
        Ok(Arc::new(DumbMapping::new(self.0.as_fd(), handle, size)?))
    }

    fn interrupt(&self, _thread: RawPthread) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn handle_to_fd(&self, handle: u32) -> Result<OwnedFd, Errno> {
        prime::handle_to_fd(self.0.as_fd(), handle)
    }

    fn fd_to_handle(&self, buffer: BorrowedFd<'_>) -> Result<u32, Errno> {
        prime::fd_to_handle(self.0.as_fd(), buffer)
    }

    fn reopen(&self) -> Result<Arc<dyn Node>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

fn session(path: &PathBuf, id: u32, exports: &Arc<Exports>) -> LocalSession<Vendor> {
    let file = Arc::new(open(path));
    let node = NodeFile {
        node: Arc::new(VgemNode(file.clone())),
        file,
    };
    let events = discard_events();
    LocalSession::new(
        SessionId(id),
        xe_vendor(),
        node,
        events,
        None,
        page_size(),
        SessionTables {
            exports: exports.clone(),
            ..SessionTables::default()
        },
    )
    .unwrap()
}

fn create(session: &mut LocalSession<Vendor>) -> ObjectId {
    let create = DrmXeGemCreate {
        size: SIZE,
        placement: 1,
        cpu_caching: 1,
        ..Default::default()
    };
    let mut no_extensions = Vec::new();
    segment::append(&mut no_extensions, &[]).unwrap();
    let nr = ftlproxy_uapi::ioc_nr(DRM_IOCTL_XE_GEM_CREATE);
    let executed = session.call(nr, create.as_bytes(), &no_extensions).unwrap();
    let created = DrmXeGemCreate::read_from_bytes(&executed.called.args).unwrap();
    ObjectId::new(created.handle).unwrap()
}

fn write(session: &mut LocalSession<Vendor>, object: ObjectId, offset: u64, bytes: &[u8]) {
    let mut changes = ChangeList::<Vec<u8>>::new();
    changes.push(object, offset, bytes).unwrap();
    session.write(changes.shared()).unwrap();
}

fn read(session: &mut LocalSession<Vendor>, object: ObjectId, offset: u64, len: u32) -> Vec<u8> {
    session
        .read(Range {
            object,
            offset,
            len,
        })
        .unwrap()
}

fn export(session: &mut LocalSession<Vendor>, object: ObjectId) -> ExportId {
    session.export(object).unwrap()
}

fn import(session: &mut LocalSession<Vendor>, export: ExportId) -> Result<ObjectId, Errno> {
    session.import(export).map_err(|error| error.errno())
}

#[test]
fn a_dma_buf_brings_the_bytes_of_its_object_into_another_file_once_the_exporting_file_closed() {
    let path = vgem_node();
    let written: Vec<u8> = (1..=255).collect();
    let buffer = {
        let exporting = open(&path);
        let object = create_dumb(exporting.as_fd(), SIZE).unwrap();
        DumbMapping::new(exporting.as_fd(), object, SIZE)
            .unwrap()
            .write(4096, &written)
            .unwrap();
        let buffer = prime::handle_to_fd(exporting.as_fd(), object).unwrap();
        close_object(exporting.as_fd(), object);
        buffer
    };
    let importing = open(&path);
    let object = prime::fd_to_handle(importing.as_fd(), buffer.as_fd()).unwrap();
    assert_eq!(
        prime::fd_to_handle(importing.as_fd(), buffer.as_fd()),
        Ok(object),
        "a file that has the object gets its handle again"
    );
    let mapping = DumbMapping::new(importing.as_fd(), object, SIZE).unwrap();
    let mut read = vec![0; written.len()];
    mapping.read(4096, &mut read).unwrap();
    assert_eq!(read, written);
}

#[test]
fn a_file_imports_no_dma_buf_from_a_file_that_is_none() {
    let importing = open(&vgem_node());
    let other = File::open("/proc/self/stat").unwrap();
    assert_eq!(
        prime::fd_to_handle(importing.as_fd(), other.as_fd()),
        Err(Errno::EINVAL)
    );
}

#[test]
fn a_session_imports_the_bytes_of_an_export_whose_session_closed() {
    let path = vgem_node();
    let exports = Arc::new(Exports::default());
    let written = [1, 2, 3];
    let shared = {
        let mut exporting = session(&path, 1, &exports);
        let object = create(&mut exporting);
        write(&mut exporting, object, SIZE - 3, &written);
        export(&mut exporting, object)
    };
    let mut importing = session(&path, 2, &exports);
    let object = import(&mut importing, shared).unwrap();
    assert_eq!(read(&mut importing, object, SIZE - 3, 3), written);
    assert_eq!(
        import(&mut importing, shared),
        Err(Errno::EEXIST),
        "the kernel gives the file the handle that the session holds already"
    );
    write(&mut importing, object, 0, &[9]);
    let mut third = session(&path, 3, &exports);
    let again = import(&mut third, shared).unwrap();
    assert_eq!(read(&mut third, again, 0, 1), [9]);
    assert_eq!(exports.release(shared), Ok(()));
    assert_eq!(
        import(&mut session(&path, 4, &exports), shared),
        Err(Errno::ENOENT)
    );
    assert_eq!(
        read(&mut third, again, SIZE - 3, 3),
        written,
        "an import outlives its export"
    );
}
