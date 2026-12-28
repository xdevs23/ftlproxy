// SPDX-License-Identifier: GPL-3.0-only

//! The calls of nvidia-open that name a device file, from the backend to the host file that the
//! executor passes to the driver.

use std::ffi::c_void;
use std::fs::File;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::slice;
use std::sync::{Arc, Mutex};

use ftlproxy_backend_objects::{
    CallArgs, ExecutorSessions, Forwarded, Listed, Objects, SessionPeers, Shares,
};
use ftlproxy_backend_region::SessionIds;
use ftlproxy_core::character::FileRegistry;
use ftlproxy_core::walk::NO_FILE;
use ftlproxy_exec_local::{LocalSession, NodeFile, SessionTables};
use ftlproxy_executor::{CancelFlag, Session, discard_events};
use ftlproxy_host_driver::{DeviceFile, Mapped, Node, page_size};
use ftlproxy_residency_mirrored::Mirrored;
use ftlproxy_uapi::{ioc_nr, ioc_size};
use ftlproxy_uapi_nvidia::escape::{ALLOC_OS_EVENT, ATTACH_GPUS_TO_FD, REGISTER_FD, RM_ALLOC};
use ftlproxy_uapi_nvidia::rm::{
    NV01_EVENT_OS_EVENT, Nv0005AllocParameters, NvIoctlAllocOsEvent, NvIoctlRegisterFd,
    Nvos64Parameters,
};
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::segment;
use ftlproxy_wire::{Called, Errno, SessionFile, SessionId};
use vm_memory::{GuestAddress, GuestMemoryMmap};
use zerocopy::{FromBytes, IntoBytes};

use crate::NoHold;

/// The guest session of the calling file and the executor session that runs its calls.
const CALLER: SessionIds = SessionIds {
    device: SessionId(11),
    executor: SessionId(1),
};

/// The id by which the driver names the GPU of the device.
const GPU: u32 = 0x100;

/// The guest session of the file that the calls name and the executor session that holds its host
/// file.
const NAMED: SessionIds = SessionIds {
    device: SessionId(12),
    executor: SessionId(2),
};

/// What a call of the resource manager passed to the driver: the bytes of its struct.
#[derive(Debug, PartialEq, Eq)]
enum Issued {
    RegisterFd(Vec<u8>),
    OsEvent(Vec<u8>),
    AllocOsEvent(Vec<u8>),
    AttachGpus(Vec<u8>),
}

/// A host file of nvidia-open that answers every call and keeps what each one passed.
#[derive(Default)]
struct ResourceManagerFile(Mutex<Vec<Issued>>);

impl DeviceFile for ResourceManagerFile {
    unsafe fn ioctl(&self, cmd: u32, arg: *mut c_void) -> Result<(), Errno> {
        // SAFETY: the executor passes the argument struct of `cmd`, which lives until the ioctl
        // returns.
        let arg = unsafe { slice::from_raw_parts(arg.cast::<u8>(), ioc_size(cmd)) };
        let issued = match cmd {
            REGISTER_FD => Issued::RegisterFd(arg.to_vec()),
            ALLOC_OS_EVENT => Issued::AllocOsEvent(arg.to_vec()),
            attach if ioc_nr(attach) == ioc_nr(ATTACH_GPUS_TO_FD) => {
                Issued::AttachGpus(arg.to_vec())
            }
            RM_ALLOC => {
                let alloc = Nvos64Parameters::read_from_bytes(arg).unwrap();
                assert_eq!(alloc.h_class, NV01_EVENT_OS_EVENT);
                // SAFETY: the executor rebuilt the parameters of the walk of the class at
                // `p_alloc_parms` in a buffer of its own that the driver writes, which lives until
                // the ioctl returns.
                let params = unsafe {
                    slice::from_raw_parts_mut(
                        alloc.p_alloc_parms as *mut u8,
                        size_of::<Nv0005AllocParameters>(),
                    )
                };
                let issued = Issued::OsEvent(params.to_vec());
                let source = Nv0005AllocParameters::mut_from_bytes(params).unwrap();
                source.h_src_resource = alloc.h_object_parent;
                source.data = HOST_KERNEL_EVENT;
                issued
            }
            other => panic!("the test does not call {other:#x}"),
        };
        self.0.lock().unwrap().push(issued);
        Ok(())
    }
}

impl Node for ResourceManagerFile {
    fn map(&self, _: u32, _: u64) -> Result<Arc<dyn Mapped>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn interrupt(&self, _: RawPthread) -> Result<(), Errno> {
        Ok(())
    }

    fn handle_to_fd(&self, _: u32) -> Result<OwnedFd, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn fd_to_handle(&self, _: BorrowedFd<'_>) -> Result<u32, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn reopen(&self) -> Result<Arc<dyn Node>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

/// The vendor on the host file of the character device at `index`.
fn nvidia_on(index: u8) -> Vendor {
    Vendor::from_drm_name(ftlproxy_nvidia::DRIVER_NAME.as_bytes())
        .and_then(|vendor| vendor.on(SessionFile::Character(index)))
        .unwrap()
}

/// A session of the executor on a character device of nvidia-open, on `node`.
fn session(
    ids: SessionIds,
    index: u8,
    node: Arc<ResourceManagerFile>,
    file: Arc<File>,
    tables: &SessionTables,
) -> LocalSession<Vendor> {
    LocalSession::new(
        ids.executor,
        nvidia_on(index),
        NodeFile { node, file },
        discard_events(),
        None,
        page_size(),
        tables.clone(),
    )
    .unwrap()
}

/// The calling file on `nvidiactl` and the named file on `nvidia0`, both open on the host.
struct Files {
    driver: Arc<ResourceManagerFile>,
    caller: LocalSession<Vendor>,
    objects: Objects<Vendor>,
    named_fd: u32,
    named_host_file: Option<LocalSession<Vendor>>,
    named_guest_file: Option<Listed>,
    memory: GuestMemoryMmap<()>,
}

impl Files {
    fn new() -> Files {
        let tables = SessionTables {
            gpu: Some(GPU),
            ..SessionTables::default()
        };
        let driver = Arc::new(ResourceManagerFile::default());
        let named_file = Arc::new(File::open("/dev/null").unwrap());
        let named_fd = named_file.as_raw_fd().cast_unsigned();
        let named = session(NAMED, 1, driver.clone(), named_file, &tables);
        let caller_file = Arc::new(File::open("/dev/null").unwrap());
        let caller = session(CALLER, 0, driver.clone(), caller_file, &tables);
        let sessions = Arc::<ExecutorSessions>::default();
        let objects = Objects::new(
            nvidia_on(0),
            Arc::new(Mirrored),
            None,
            None,
            Box::new(NoHold),
            SessionPeers {
                shares: Arc::new(Shares::new(Arc::new(|_| {}))),
                listed: sessions.list(CALLER).unwrap(),
            },
            Arc::default(),
        );
        Files {
            driver,
            caller,
            objects,
            named_fd,
            named_host_file: Some(named),
            named_guest_file: Some(sessions.list(NAMED).unwrap()),
            memory: GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 1 << 20)]).unwrap(),
        }
    }

    /// Runs the call `nr`, which succeeds, and gives what it passed to the driver and what it
    /// returned.
    fn call(&mut self, nr: u32, args: &[u8], segments: &[u8]) -> (Issued, Called<Vec<u8>>) {
        let forwarded = self.objects.call(
            &mut self.caller as &mut dyn Session,
            &self.memory,
            CallArgs {
                nr,
                args,
                segments,
                pages: &mut [],
                max_return_segments: u32::MAX,
            },
            |_| Ok(()),
        );
        let executed = match forwarded.unwrap() {
            Forwarded::Ready { executed, .. } => executed,
            Forwarded::Concurrent { call, .. } => call.run(&CancelFlag::new()).unwrap(),
            Forwarded::DeferredBind { .. } => panic!("the calls of the test bind nothing"),
        };
        let mut issued = self.driver.0.lock().unwrap();
        assert_eq!(issued.len(), 1);
        (issued.pop().unwrap(), executed.called)
    }

    fn close_named_host_file(&mut self) {
        self.named_host_file = None;
    }

    fn close_named_guest_file(&mut self) {
        self.named_guest_file = None;
    }

    fn register_fd(&mut self, guest: SessionId) -> Issued {
        let args = NvIoctlRegisterFd {
            ctl_fd: guest.0.cast_signed(),
        };
        let (issued, returned) = self.call(ioc_nr(REGISTER_FD), args.as_bytes(), &[]);
        assert_eq!(returned.result, Ok(Vec::new()));
        issued
    }
}

fn registered(fd: u32) -> Issued {
    let args = NvIoctlRegisterFd {
        ctl_fd: fd.cast_signed(),
    };
    Issued::RegisterFd(args.as_bytes().to_vec())
}

#[test]
fn a_device_file_that_a_call_names_reaches_the_driver_as_the_host_file_of_its_session() {
    let mut files = Files::new();
    let issued = files.register_fd(NAMED.device);
    assert_eq!(issued, registered(files.named_fd));
}

#[test]
fn a_device_file_whose_guest_file_closed_reaches_the_driver_as_no_file() {
    let mut files = Files::new();
    files.close_named_guest_file();
    assert_eq!(files.register_fd(NAMED.device), registered(NO_FILE));
}

#[test]
fn a_device_file_whose_host_file_closed_reaches_the_driver_as_no_file() {
    let mut files = Files::new();
    files.close_named_host_file();
    assert_eq!(files.register_fd(NAMED.device), registered(NO_FILE));
}

const EVENT_PARENT: u32 = 5;

/// The address of an event in the host kernel, which the driver writes over the file in the
/// parameters (`osUserHandleToKernelPtr` in `src/nvidia/arch/nvalloc/unix/src/os.c`).
const HOST_KERNEL_EVENT: u64 = 0xffff_8881_0420_1000;

/// The parameters of an allocation of an OS event whose file is `file`.
fn os_event(file: u32, source: u32) -> Nv0005AllocParameters {
    Nv0005AllocParameters {
        h_src_resource: source,
        h_class: NV01_EVENT_OS_EVENT,
        notify_index: 3,
        data: u64::from(file),
        ..Default::default()
    }
}

/// The segment list of one segment that holds `params`.
fn one_segment(params: &Nv0005AllocParameters) -> Vec<u8> {
    let mut segments = Vec::new();
    let len = u32::try_from(size_of::<Nv0005AllocParameters>()).unwrap();
    segment::push(&mut segments, len)
        .unwrap()
        .copy_from_slice(params.as_bytes());
    segments
}

/// Allocates an OS event whose file is the guest file of the session `named`, and gives what the
/// driver received and the segments that the call returned.
fn allocate_os_event(files: &mut Files, named: SessionId) -> (Issued, Vec<u8>) {
    let alloc = Nvos64Parameters {
        h_root: 1,
        h_object_parent: EVENT_PARENT,
        h_object_new: 3,
        h_class: NV01_EVENT_OS_EVENT,
        p_alloc_parms: 0x1000,
        ..Default::default()
    };
    let sent = one_segment(&os_event(named.0, 0));
    let (issued, returned) = files.call(ioc_nr(RM_ALLOC), alloc.as_bytes(), &sent);
    (issued, returned.result.unwrap())
}

#[test]
fn the_low_half_of_the_parameters_of_an_os_event_reaches_the_driver_as_the_host_file() {
    let mut files = Files::new();
    let (issued, _) = allocate_os_event(&mut files, NAMED.device);
    let received = os_event(files.named_fd, 0);
    assert_eq!(issued, Issued::OsEvent(received.as_bytes().to_vec()));
}

#[test]
fn the_returned_parameters_of_an_os_event_name_the_file_as_the_guest_sent_it_without_the_kernel_address()
 {
    let mut files = Files::new();
    let (_, returned) = allocate_os_event(&mut files, NAMED.device);
    let written = os_event(NAMED.device.0, EVENT_PARENT);
    assert_eq!(returned, one_segment(&written));
}

/// The parameters of `NV_ESC_ALLOC_OS_EVENT` whose file is `fd`.
fn alloc_os_event(fd: u32) -> NvIoctlAllocOsEvent {
    NvIoctlAllocOsEvent {
        h_client: 1,
        h_device: 2,
        fd,
        status: 0,
    }
}

#[test]
fn the_returned_parameters_of_an_event_of_a_file_name_the_file_as_the_guest_sent_it() {
    let mut files = Files::new();
    let sent = alloc_os_event(NAMED.device.0);
    let (issued, returned) = files.call(ioc_nr(ALLOC_OS_EVENT), sent.as_bytes(), &[]);
    let received = alloc_os_event(files.named_fd);
    assert_eq!(issued, Issued::AllocOsEvent(received.as_bytes().to_vec()));
    assert_eq!(returned.args, sent.as_bytes());
}

#[test]
fn a_file_attaches_the_gpu_of_its_device_alone() {
    let mut files = Files::new();
    let other = GPU + 1;
    let attached = [GPU, other, 0];
    let (issued, returned) = files.call(ioc_nr(ATTACH_GPUS_TO_FD), attached.as_bytes(), &[]);
    let alone = [GPU, 0, 0];
    assert_eq!(issued, Issued::AttachGpus(alone.as_bytes().to_vec()));
    assert_eq!(returned.args, alone.as_bytes());
}
