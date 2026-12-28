// SPDX-License-Identifier: GPL-3.0-only

//! The guest half of a call that names an open file of a character device of the vendor, in its
//! argument struct and in an array that the callee reads and writes, as the stand-in driver with
//! one more ioctl makes it.

use ftlproxy_core::driver::{Create, Driver, DriverState, GuestServices, Rewrite};
use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::walk::{
    Completion, Dir, Feature, Ioctl, NO_FILE, Name, Operation, Registry, Visitor, Walk,
};
use ftlproxy_file_vm_stand_in::StandIn;
use ftlproxy_guest::wait::{Slept, Target, WatchState};
use ftlproxy_guest::{Backend, UserMemory, Wait, Waits, forward};
use ftlproxy_uapi::drm::DRM_IOCTL_BASE;
use ftlproxy_uapi::{ioc_nr, iowr};
use ftlproxy_wire::segment::{self, Segments};
use ftlproxy_wire::session::{Executed, ObjectId, WatchId};
use ftlproxy_wire::{Called, Errno, Reply, Request, RequestId, SessionId, SessionObject};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use super::CREATOR;
use super::file::GuestFile;
use crate::tests::{BASE, GUEST_PAGE_SIZE, Guest, Memory};

/// The arguments of an ioctl that names a file of the caller and points at one [`Entry`].
#[derive(Clone, Copy, Debug, Default, FromBytes, IntoBytes, Immutable, KnownLayout)]
#[repr(C)]
struct NamedFile {
    fd: u32,
    pad: u32,
    entry: u64,
}

/// An entry that names a file of the caller, and a value that the callee writes.
#[derive(Clone, Copy, Debug, Default, FromBytes, IntoBytes, Immutable, KnownLayout)]
#[repr(C)]
struct Entry {
    fd: u32,
    written: u32,
}

const IOCTL_NAMED_FILE: u32 = iowr::<NamedFile>(DRM_IOCTL_BASE, 0x60);

struct NamedFileWalk;

impl Walk for NamedFileWalk {
    type Struct = NamedFile;

    fn walk<V: Visitor>(s: &mut NamedFile, v: &mut V) -> Result<(), V::Error> {
        v.names(&mut s.fd, Name::CharacterFile)?;
        v.reserved(&s.pad)?;
        v.array::<EntryWalk>(&mut s.entry, 1, Dir::InOut)
    }
}

struct EntryWalk;

impl Walk for EntryWalk {
    type Struct = Entry;

    fn walk<V: Visitor>(s: &mut Entry, v: &mut V) -> Result<(), V::Error> {
        v.names(&mut s.fd, Name::CharacterFile)?;
        v.scalar(&mut s.written)
    }
}

/// The stand-in driver with the ioctl of [`NamedFile`].
struct NamingFiles(StandIn);

impl Registry for NamingFiles {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        let named = Ioctl::new::<NamedFileWalk, IOCTL_NAMED_FILE>();
        if named.nr() == nr {
            Some(named)
        } else {
            self.0.ioctl(nr)
        }
    }

    fn file_vm(&self) -> Option<Completion> {
        self.0.file_vm()
    }
}

impl Policy for NamingFiles {
    fn check_use(&self, feature: &dyn Feature) -> Result<(), UseDenied> {
        self.0.check_use(feature)
    }

    fn host_rewrite(&self, operation: Operation) -> Option<HostRewrite> {
        self.0.host_rewrite(operation)
    }
}

impl Driver for NamingFiles {
    fn commands(&self) -> &'static [Option<ftlproxy_uapi::Ioctl>] {
        self.0.commands()
    }

    fn forwards(&self, nr: u32) -> bool {
        nr == ioc_nr(IOCTL_NAMED_FILE) || self.0.forwards(nr)
    }

    fn local(
        &self,
        nr: u32,
        args: &mut [u8],
        guest: &mut dyn GuestServices,
    ) -> Option<Result<(), Errno>> {
        self.0.local(nr, args, guest)
    }

    fn rewrite(&self, operation: Operation) -> Option<&'static Rewrite> {
        self.0.rewrite(operation)
    }

    fn create_memory_object(
        &self,
        size: u64,
        state: &mut DriverState,
        create: &mut Create<'_>,
    ) -> Result<ObjectId, Errno> {
        self.0.create_memory_object(size, state, create)
    }
}

/// The descriptor of an open guest file of the vendor, in the caller.
const NAMED_FD: u32 = 9;

/// The session of that file.
const NAMED: SessionId = SessionId(12);

/// A descriptor of the caller that is no open file of the vendor.
const OTHER_FD: u32 = 10;

/// The value that the host returns in each named field: a name of the file of the host side.
const HOST_NAME: u32 = 2;

/// The value that the callee writes into the entry.
const WRITTEN: u32 = 5;

/// A call that reached the host: its argument struct and its segments.
struct Sent {
    args: Vec<u8>,
    segments: Vec<Vec<u8>>,
}

/// A host that returns each named field with its own name of the file, and writes the entry.
#[derive(Default)]
struct NamingHost {
    sent: Vec<Sent>,
    request: Vec<u8>,
    reply: Vec<u8>,
}

impl NamingHost {
    /// The argument struct and the segments that the call returns for `args` and `segments`.
    fn run(args: &[u8], segments: &[Vec<u8>]) -> (Vec<u8>, Vec<u8>) {
        let [entry] = segments else {
            panic!("the call sends its entry");
        };
        let mut entry = Entry::read_from_bytes(entry).unwrap();
        entry.fd = HOST_NAME;
        entry.written = WRITTEN;
        let mut returned = Vec::new();
        segment::push(&mut returned, u32::try_from(size_of::<Entry>()).unwrap())
            .unwrap()
            .copy_from_slice(entry.as_bytes());
        let mut args = NamedFile::read_from_bytes(args).unwrap();
        args.fd = HOST_NAME;
        (args.as_bytes().to_vec(), returned)
    }
}

impl Backend for NamingHost {
    fn session(&mut self) -> Result<SessionId, Errno> {
        Ok(CREATOR)
    }

    fn call(
        &mut self,
        request: &Request<&[u8]>,
        _: usize,
        _: Wait,
    ) -> Result<Reply<&mut [u8]>, Errno> {
        self.request.clear();
        request.encode(RequestId(1), &mut self.request).unwrap();
        let (id, Request::Call(call)) = Request::decode(&mut self.request).unwrap() else {
            panic!("this host receives only calls");
        };
        assert_eq!(call.nr, ioc_nr(IOCTL_NAMED_FILE));
        let sent = Sent {
            args: call.args.to_vec(),
            segments: Segments::new(call.segments)
                .map(|segment| segment.unwrap().to_vec())
                .collect(),
        };
        let (args, returned) = NamingHost::run(&sent.args, &sent.segments);
        self.sent.push(sent);
        let executed = Executed {
            called: Called {
                result: Ok(&returned[..]),
                args: &args[..],
            },
            fence: None,
            banned_queue: None,
        };
        self.reply.clear();
        Reply::Called(executed).encode(id, &mut self.reply).unwrap();
        Ok(Reply::decode(&mut self.reply).unwrap().1)
    }

    fn wake(&mut self) {}
}

impl Waits for NamingHost {
    fn opened(&mut self) -> Result<Option<SessionId>, Errno> {
        Ok(Some(CREATOR))
    }

    fn woken(&mut self) -> u64 {
        0
    }

    fn sleep(&mut self, _: u64, _: u64) -> Slept {
        unreachable!("the ioctl of the test waits for nothing")
    }

    fn ticks(&mut self, timeout: i64, _: bool) -> u64 {
        timeout.unsigned_abs()
    }

    fn mapped(&mut self, _: u64) -> Option<(SessionObject, u64)> {
        None
    }

    fn watch(&mut self, _: Target) -> Result<WatchId, Errno> {
        unreachable!("the ioctl of the test waits for nothing")
    }

    fn state(&mut self, _: SessionId, _: WatchId) -> Option<WatchState> {
        unreachable!("the ioctl of the test waits for nothing")
    }

    fn cancel(&mut self, _: SessionId, _: WatchId) {
        unreachable!("the ioctl of the test waits for nothing")
    }
}

/// A guest file whose caller has the file of [`NAMED`] open as [`NAMED_FD`], with an [`Entry`]
/// at [`BASE`].
struct NamedFiles {
    host: NamingHost,
    file: GuestFile,
    memory: Memory,
}

impl NamedFiles {
    fn new() -> NamedFiles {
        let mut file = GuestFile::default();
        let previous = file.character_files.insert(NAMED_FD, NAMED);
        assert_eq!(previous, None);
        NamedFiles {
            host: NamingHost::default(),
            file,
            memory: Memory(vec![0; 0x1000]),
        }
    }

    /// Runs the ioctl with `fd` in its struct and `entry_fd` in its entry, and gives the struct
    /// that the caller gets back.
    fn call(&mut self, fd: u32, entry_fd: u32) -> NamedFile {
        let entry = Entry {
            fd: entry_fd,
            written: 0,
        };
        self.memory.write(BASE, entry.as_bytes()).unwrap();
        let mut args = NamedFile {
            fd,
            pad: 0,
            entry: BASE,
        };
        let mut guest = Guest {
            now: 0,
            page_size: GUEST_PAGE_SIZE,
        };
        forward::<_, _, _, _, Vec<u8>>(
            &NamingFiles(StandIn::new(None)),
            &mut self.host,
            &mut self.file,
            &mut self.memory,
            &mut guest,
            ioc_nr(IOCTL_NAMED_FILE),
            args.as_mut_bytes(),
        )
        .unwrap();
        self.file.end_call();
        args
    }

    fn sent(&self) -> &Sent {
        self.host.sent.last().unwrap()
    }

    fn sent_fd(&self) -> u32 {
        NamedFile::read_from_bytes(&self.sent().args).unwrap().fd
    }

    fn sent_entry(&self) -> Entry {
        let [entry] = &self.sent().segments[..] else {
            panic!("the call sent one entry");
        };
        Entry::read_from_bytes(entry).unwrap()
    }

    fn entry(&mut self) -> Entry {
        let mut entry = Entry::default();
        self.memory.read(BASE, entry.as_mut_bytes()).unwrap();
        entry
    }
}

#[test]
fn a_named_device_file_crosses_as_its_session_and_the_caller_keeps_its_descriptor() {
    let mut files = NamedFiles::new();
    let returned = files.call(NAMED_FD, NAMED_FD);
    assert_eq!(files.sent_fd(), NAMED.0);
    assert_eq!(returned.fd, NAMED_FD);
}

#[test]
fn a_descriptor_of_another_file_crosses_as_no_file() {
    let mut files = NamedFiles::new();
    let returned = files.call(OTHER_FD, OTHER_FD);
    assert_eq!(files.sent_fd(), NO_FILE);
    assert_eq!(files.sent_entry().fd, NO_FILE);
    assert_eq!(returned.fd, OTHER_FD);
}

#[test]
fn a_named_device_file_in_an_array_crosses_as_its_session() {
    let mut files = NamedFiles::new();
    let returned = files.call(OTHER_FD, NAMED_FD);
    assert_eq!(files.sent_entry().fd, NAMED.0);
    assert_eq!(returned.fd, OTHER_FD);
}

#[test]
fn an_array_that_the_callee_writes_gives_the_caller_its_own_descriptor_back() {
    let mut files = NamedFiles::new();
    let returned = files.call(NAMED_FD, NAMED_FD);
    assert_eq!(returned.fd, NAMED_FD);
    let entry = files.entry();
    assert_eq!((entry.fd, entry.written), (NAMED_FD, WRITTEN));
}
