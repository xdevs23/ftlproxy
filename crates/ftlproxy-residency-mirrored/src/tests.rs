// SPDX-License-Identifier: GPL-3.0-only

use std::io;
use std::num::NonZeroU32;
use std::os::unix::fs::{FileExt, MetadataExt};

use ftlproxy_executor::{CallError, Session, TRANSFER_LEN};
use ftlproxy_residency::written::read_changed;
use ftlproxy_residency::{New, Residency, Resident, WriteBack};
use ftlproxy_wire::SessionId;
use ftlproxy_wire::pages::{PAGE_SIZE, PageRun};
use ftlproxy_wire::session::{ObjectId, SessionReply, SessionRequest, push_change};
use rustix::fs::{SealFlags, fcntl_get_seals};
use vm_memory::{Bytes, GuestAddress, GuestMemoryMmap};

use crate::Mirrored;

const RAM: u64 = 0x10_0000;
const SIZE: u64 = PAGE_SIZE as u64;
const EXPORTER: ObjectId = ObjectId(NonZeroU32::MIN);
const IMPORTER: ObjectId = ObjectId(NonZeroU32::MAX);

/// The executor side of one session, whose object shares its bytes with the object of the other
/// session in each test.
struct HostObject {
    object: ObjectId,
    bytes: Vec<u8>,
    writes: Vec<(u64, Vec<u8>)>,
    reads: usize,
    changed: Option<(u64, Vec<u8>)>,
}

impl HostObject {
    fn new(object: ObjectId, bytes: Vec<u8>) -> HostObject {
        HostObject {
            object,
            bytes,
            writes: Vec::new(),
            reads: 0,
            changed: None,
        }
    }
}

impl Session for HostObject {
    fn id(&self) -> SessionId {
        SessionId(self.object.get())
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        match request {
            SessionRequest::Write(changes) => {
                for change in changes.iter() {
                    assert_eq!(change.object, self.object);
                    let at = usize::try_from(change.offset).unwrap();
                    self.bytes[at..at + change.bytes.len()].copy_from_slice(change.bytes);
                    self.writes.push((change.offset, change.bytes.to_vec()));
                }
                Ok(SessionReply::Done)
            }
            SessionRequest::Read(range) => {
                assert_eq!(range.object, self.object);
                self.reads += 1;
                let at = usize::try_from(range.offset).unwrap();
                let len = usize::try_from(range.len).unwrap();
                Ok(SessionReply::Bytes(self.bytes[at..at + len].to_vec()))
            }
            SessionRequest::ReadChanged(_) => {
                let mut list = Vec::new();
                if let Some((offset, bytes)) = self.changed.take() {
                    let len = u32::try_from(bytes.len()).unwrap();
                    push_change(&mut list, self.object, offset, len)
                        .unwrap()
                        .copy_from_slice(&bytes);
                }
                Ok(SessionReply::Changes(list))
            }
            _ => unreachable!("a resident writes, reads, and reads changes"),
        }
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        Ok(())
    }
}

fn guest_ram() -> GuestMemoryMmap {
    GuestMemoryMmap::from_ranges(&[(GuestAddress(RAM), 4 * PAGE_SIZE)]).unwrap()
}

fn in_guest_ram(memory: &GuestMemoryMmap) -> Box<dyn Resident> {
    let runs = vec![PageRun {
        addr: RAM,
        len: SIZE,
    }];
    Mirrored
        .resident(New::GuestRam { size: SIZE, runs }, memory)
        .unwrap()
}

fn write_back(resident: &mut Box<dyn Resident>, memory: &GuestMemoryMmap, host: &mut HostObject) {
    let object = host.object;
    let mut write = WriteBack::new(host, TRANSFER_LEN);
    let synced = resident.synced().unwrap();
    synced.write_back(memory, object, &mut write).unwrap();
    write.finish().unwrap();
    write
        .take_written(|_, at, bytes| synced.written(at, bytes))
        .unwrap();
}

fn read_back(resident: &mut Box<dyn Resident>, memory: &GuestMemoryMmap, host: &mut HostObject) {
    let synced = resident.synced().unwrap();
    let compared = [(host.object, synced.compared_len())];
    for (_, changed) in read_changed(host, &compared, TRANSFER_LEN).unwrap() {
        synced.apply(memory, changed).unwrap();
    }
}

#[test]
fn a_change_of_the_guest_to_shared_pages_goes_to_the_host_once() {
    let memory = guest_ram();
    let mut exporter = in_guest_ram(&memory);
    let mut importer = exporter.share().unwrap();
    let mut exporting = HostObject::new(EXPORTER, vec![0; PAGE_SIZE]);
    let mut importing = HostObject::new(IMPORTER, vec![0; PAGE_SIZE]);
    memory.write_slice(&[3; 8], GuestAddress(RAM + 64)).unwrap();
    write_back(&mut exporter, &memory, &mut exporting);
    write_back(&mut importer, &memory, &mut importing);
    assert_eq!(exporting.writes.len(), 1);
    assert_eq!(&exporting.bytes[64..72], [3; 8]);
    assert_eq!(
        importing.writes,
        [],
        "the importer saw the change go to the host"
    );
}

#[test]
fn a_change_of_the_gpu_that_one_session_reads_back_is_no_change_for_the_other() {
    let memory = guest_ram();
    let mut exporter = in_guest_ram(&memory);
    let mut importer = exporter.share().unwrap();
    let mut exporting = HostObject::new(EXPORTER, vec![0; PAGE_SIZE]);
    let mut importing = HostObject::new(IMPORTER, vec![0; PAGE_SIZE]);
    importing.changed = Some((128, vec![9; 16]));
    read_back(&mut importer, &memory, &mut importing);
    let mut guest = [0; 16];
    memory
        .read_slice(&mut guest, GuestAddress(RAM + 128))
        .unwrap();
    assert_eq!(guest, [9; 16]);
    write_back(&mut exporter, &memory, &mut exporting);
    assert_eq!(
        exporting.writes,
        [],
        "the bytes of the GPU are no change of the guest"
    );
}

#[test]
fn the_share_of_a_mirror_outlives_the_resident_that_it_came_from() {
    let memory = guest_ram();
    let exporter = in_guest_ram(&memory);
    let mut importer = exporter.share().unwrap();
    drop(exporter);
    let mut importing = HostObject::new(IMPORTER, vec![0; PAGE_SIZE]);
    memory.write_slice(&[5; 4], GuestAddress(RAM)).unwrap();
    write_back(&mut importer, &memory, &mut importing);
    assert_eq!(importing.writes, [(0, vec![5; 4])]);
}

#[test]
fn a_shared_object_on_the_host_maps_one_copy_that_outlives_the_session_that_made_it() {
    let memory = guest_ram();
    let mut exporter = Mirrored
        .resident(New::Host { size: SIZE }, &memory)
        .unwrap();
    let mut importer = exporter.share().unwrap();
    let mut exporting = HostObject::new(EXPORTER, vec![4; PAGE_SIZE]);
    let mut importing = HostObject::new(IMPORTER, vec![4; PAGE_SIZE]);
    let exporter_source = exporter
        .mappable()
        .unwrap()
        .source(&mut exporting, EXPORTER)
        .unwrap();
    assert_eq!(exporting.reads, 1);
    drop(exporter);
    let importer_source = importer
        .mappable()
        .unwrap()
        .source(&mut importing, IMPORTER)
        .unwrap();
    assert_eq!(
        importing.reads, 0,
        "the importer maps the copy of the exporter"
    );
    let inode = |source: &ftlproxy_residency::Source| source.file.metadata().unwrap().ino();
    assert_eq!(inode(&importer_source), inode(&exporter_source));
    let mut mapped = [0; 4];
    importer_source.file.read_exact_at(&mut mapped, 0).unwrap();
    assert_eq!(mapped, [4; 4]);
    importer_source.file.write_all_at(&[6; 2], 32).unwrap();
    write_back(&mut importer, &memory, &mut importing);
    assert_eq!(importing.writes, [(32, vec![6; 2])]);
}

#[test]
fn a_change_of_the_gpu_reaches_the_copy_that_every_session_maps() {
    let memory = guest_ram();
    let mut exporter = Mirrored
        .resident(New::Host { size: SIZE }, &memory)
        .unwrap();
    let mut importer = exporter.share().unwrap();
    let mut exporting = HostObject::new(EXPORTER, vec![0; PAGE_SIZE]);
    let mut importing = HostObject::new(IMPORTER, vec![0; PAGE_SIZE]);
    let source = exporter
        .mappable()
        .unwrap()
        .source(&mut exporting, EXPORTER)
        .unwrap();
    importing.changed = Some((256, vec![8; 8]));
    read_back(&mut importer, &memory, &mut importing);
    let mut mapped = [0; 8];
    source.file.read_exact_at(&mut mapped, 256).unwrap();
    assert_eq!(mapped, [8; 8]);
    write_back(&mut exporter, &memory, &mut exporting);
    assert_eq!(
        exporting.writes,
        [],
        "the bytes of the GPU are no change of the guest"
    );
}

#[test]
fn the_copy_that_a_session_maps_refuses_to_shrink() {
    let memory = guest_ram();
    let mut resident = Mirrored
        .resident(New::Host { size: SIZE }, &memory)
        .unwrap();
    let mut host = HostObject::new(EXPORTER, vec![0; PAGE_SIZE]);
    let source = resident
        .mappable()
        .unwrap()
        .source(&mut host, EXPORTER)
        .unwrap();
    let seals = fcntl_get_seals(&*source.file).unwrap();
    assert!(seals.contains(SealFlags::SHRINK), "sealed with {seals:?}");
    assert_eq!(
        source.file.set_len(0).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(source.file.metadata().unwrap().len(), SIZE);
}
