// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

use ftlproxy_backend::Immediate;
use ftlproxy_core::character::{FileRegistry, Memory};
use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::walk::{Feature, Ioctl, Operation, Registry, Visitor};
use ftlproxy_executor::InProcessExecutor;
use ftlproxy_host_driver::page_size;
use ftlproxy_residency_direct::Direct;
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::{Errno, Reply, Request, SessionFile, SessionId};

use super::backend_channel::Shmem;
use super::driver::Driver;
use super::fake::{FakeExecutor, gated_executor};
use super::{Served, reply, serve_device};
use crate::xe_vendor;

/// The file of a character device whose mappings map system memory, beside the render node of xe.
const MAPPED_FILE: SessionFile = SessionFile::Character(0);

/// The vendor xe with the character device of [`MAPPED_FILE`].
#[derive(Clone, Copy)]
struct WithMappedFile {
    vendor: Vendor,
    file: SessionFile,
}

impl FileRegistry for WithMappedFile {
    fn on(self, file: SessionFile) -> Option<WithMappedFile> {
        matches!(file, SessionFile::Render | MAPPED_FILE).then_some(WithMappedFile { file, ..self })
    }

    fn file(&self) -> SessionFile {
        self.file
    }

    fn maps(&self) -> Memory {
        if self.file == MAPPED_FILE {
            Memory::System
        } else {
            Memory::Nothing
        }
    }
}

impl Registry for WithMappedFile {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        self.vendor.ioctl(nr)
    }
}

impl Policy for WithMappedFile {
    fn check_use(&self, used: &dyn Feature) -> Result<(), UseDenied> {
        self.vendor.check_use(used)
    }

    fn host_rewrite(&self, operation: Operation) -> Option<HostRewrite> {
        self.vendor.host_rewrite(operation)
    }
}

fn serve_with_region(executor: FakeExecutor) -> (Driver, Served) {
    let executor: Arc<dyn InProcessExecutor> = Arc::new(executor);
    serve_device(move |listener, log| {
        ftlproxy_backend::serve_in_process(
            executor,
            WithMappedFile {
                vendor: xe_vendor(),
                file: SessionFile::Render,
            },
            Arc::new(Direct::new(xe_vendor())),
            NonZeroU64::new(2 * page_size().get()),
            listener,
            log,
            Arc::new(Immediate),
        )
    })
}

/// Maps the file of `session` and returns where it lies and whether the frontend and the guest
/// map it for writes alike.
fn map_file(
    driver: &mut Driver,
    shmem: &Receiver<Shmem>,
    id: u64,
    session: SessionId,
) -> (u64, bool) {
    let len = page_size().get();
    driver.send(id, &Request::MapFile { session, len });
    let sent = shmem.recv().unwrap();
    let Shmem::Map {
        offset,
        len: mapped,
        writable,
    } = sent
    else {
        panic!("{sent:?} is not a map");
    };
    assert_eq!(mapped, len);
    let mut frame = driver.used(0);
    let replied = reply(&mut frame, id);
    assert!(
        matches!(replied, Reply::FileMapped { offset: at, writable: guest } if at == offset && guest == writable),
        "{replied:?}"
    );
    (offset, writable)
}

fn assert_unmapped(shmem: &Receiver<Shmem>, offset: u64) {
    let unmapped = shmem.recv().unwrap();
    assert!(
        matches!(unmapped, Shmem::Unmap { offset: at, len } if at == offset && len == page_size().get()),
        "{unmapped:?}"
    );
}

#[test]
fn the_file_of_a_session_stays_mapped_until_the_guest_unmaps_it() {
    let (mut driver, _served) = serve_with_region(gated_executor().0);
    let shmem = driver.backend_channel();
    let session = driver.open_file(1, MAPPED_FILE);
    let (offset, writable) = map_file(&mut driver, &shmem, 2, session);
    assert!(writable);
    let mut frame = driver.request(3, &Request::UnmapFile { session });
    assert!(matches!(reply(&mut frame, 3), Reply::Done));
    assert_unmapped(&shmem, offset);
    assert_eq!(map_file(&mut driver, &shmem, 4, session), (offset, true));
}

#[test]
fn a_file_that_the_host_kernel_maps_read_only_maps_read_only_for_the_guest() {
    let executor = gated_executor().0.with_read_only_files();
    let (mut driver, _served) = serve_with_region(executor);
    let shmem = driver.backend_channel();
    let session = driver.open_file(1, MAPPED_FILE);
    assert_eq!(map_file(&mut driver, &shmem, 2, session), (0, false));
}

#[test]
fn a_file_mapped_again_keeps_its_mapping_without_asking_the_host_kernel_again() {
    let executor = gated_executor().0.with_files_that_map_once();
    let (mut driver, _served) = serve_with_region(executor);
    let shmem = driver.backend_channel();
    let session = driver.open_file(1, MAPPED_FILE);
    let (offset, writable) = map_file(&mut driver, &shmem, 2, session);
    let len = page_size().get();
    let mut frame = driver.request(3, &Request::MapFile { session, len });
    let kept = reply(&mut frame, 3);
    assert!(
        matches!(kept, Reply::FileMapped { offset: at, writable: guest } if at == offset && guest == writable),
        "{kept:?}"
    );
    let len = 2 * len;
    let mut frame = driver.request(4, &Request::MapFile { session, len });
    assert!(matches!(reply(&mut frame, 4), Reply::Failed(Errno::EBUSY)));
    assert!(shmem.try_recv().is_err(), "the frontend maps nothing more");
}

#[test]
fn a_closed_session_unmaps_its_file() {
    let (mut driver, _served) = serve_with_region(gated_executor().0);
    let shmem = driver.backend_channel();
    let session = driver.open_file(1, MAPPED_FILE);
    let (offset, _) = map_file(&mut driver, &shmem, 2, session);
    let mut frame = driver.request(3, &Request::CloseSession { session });
    assert!(matches!(reply(&mut frame, 3), Reply::SessionClosed));
    assert_unmapped(&shmem, offset);
}

#[test]
fn a_file_whose_mappings_map_nothing_is_not_mapped() {
    let (mut driver, _served) = serve_with_region(gated_executor().0);
    let session = driver.open(1);
    let len = page_size().get();
    let mut frame = driver.request(2, &Request::MapFile { session, len });
    assert!(matches!(reply(&mut frame, 2), Reply::Failed(Errno::ENODEV)));
}
