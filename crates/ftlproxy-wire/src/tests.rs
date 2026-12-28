// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::format;
use alloc::vec::Vec;
use core::fmt::Debug;
use core::sync::atomic::AtomicU32;

use crate::session;
use crate::{
    Buffer, CharacterMinors, DeviceIdentity, DrmVersion, Errno, NO_FILE, OutOfMemory,
    PciConfigHeader, Request, RequestId, SessionId, SessionIds,
};

pub(crate) fn assert_same(decoded: impl Debug, original: impl Debug) {
    assert_eq!(format!("{decoded:?}"), format!("{original:?}"));
}

pub(crate) fn request_frame(request: &Request<&[u8]>, id: u64) -> Vec<u8> {
    let mut frame = Vec::new();
    request.encode(RequestId(id), &mut frame).unwrap();
    frame
}

const CHARACTER_MINORS: [u8; 8] = {
    let [a, b, c, d] = 255_u32.to_ne_bytes();
    let [e, f, g, h] = 3_u32.to_ne_bytes();
    [a, b, c, d, e, f, g, h]
};

pub(crate) fn device() -> DeviceIdentity<&'static [u8]> {
    DeviceIdentity {
        pci_config: PciConfigHeader(core::array::from_fn(|index| u8::try_from(index).unwrap())),
        drm: DrmVersion {
            major: 1,
            minor: 1,
            patch: 0,
            name: b"stub",
            date: b"0",
            desc: b"Stub Graphics",
        },
        character_minors: CharacterMinors::new(&CHARACTER_MINORS[..]).unwrap(),
    }
}

#[test]
fn an_error_number_is_at_most_the_largest_of_the_system() {
    let largest = Errno::new(i32::MAX.cast_unsigned()).map(Errno::raw_os_error);
    assert_eq!(largest, Some(i32::MAX));
    assert_eq!(Errno::new(u32::MAX), None);
}

#[cfg(feature = "serde")]
#[test]
fn a_number_above_the_largest_error_number_does_not_deserialize() {
    use serde::Deserialize;
    use serde::de::IntoDeserializer;
    use serde::de::value::{Error, U32Deserializer};

    let number: U32Deserializer<Error> = u32::MAX.into_deserializer();
    assert!(Errno::deserialize(number).is_err());
}

#[test]
fn a_vector_appends_bytes_and_grows_by_zeros() {
    let mut buffer = Vec::from([1]);
    Buffer::append(&mut buffer, &[2, 3]).unwrap();
    assert_eq!(buffer.grow(2).unwrap(), [0, 0]);
    assert_eq!(buffer, [1, 2, 3, 0, 0]);
}

pub(crate) struct Limited {
    bytes: Vec<u8>,
    room: usize,
}

impl Limited {
    pub(crate) fn new(room: usize) -> Limited {
        Limited {
            bytes: Vec::new(),
            room,
        }
    }

    fn take(&mut self, len: usize) -> Result<(), OutOfMemory> {
        if self.bytes.len() + len > self.room {
            return Err(OutOfMemory);
        }
        Ok(())
    }
}

impl core::ops::Deref for Limited {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl core::ops::DerefMut for Limited {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}

impl Buffer for Limited {
    fn append(&mut self, bytes: &[u8]) -> Result<(), OutOfMemory> {
        self.take(bytes.len())?;
        Buffer::append(&mut self.bytes, bytes)
    }

    fn grow(&mut self, len: usize) -> Result<&mut [u8], OutOfMemory> {
        self.take(len)?;
        self.bytes.grow(len)
    }
}

pub(crate) fn object(id: u32) -> session::ObjectId {
    session::ObjectId::new(id).unwrap()
}

pub(crate) fn timeline(id: u32) -> session::TimelineId {
    session::TimelineId::new(id).unwrap()
}

pub(crate) fn watch() -> session::Watch {
    session::Watch {
        watch: session::WatchId(5),
        object: object(2),
        offset: 512,
        value: 0xc0ff_ee00,
        mask: u64::MAX,
        compare: session::Compare::GreaterOrEqual,
        queue: Some(queue(1)),
    }
}

pub(crate) fn queue_watch() -> session::QueueWatch {
    session::QueueWatch {
        watch: session::WatchId(6),
        queue: queue(2),
    }
}

pub(crate) fn queue(id: u32) -> session::QueueId {
    session::QueueId(core::num::NonZeroU32::new(id).unwrap())
}

pub(crate) fn created_vm(id: u32) -> session::SessionVm {
    session::SessionVm::Created(session::VmId::new(id).unwrap())
}

pub(crate) fn fence(queue_id: u32, point: u64) -> session::Fence {
    session::Fence {
        queue: queue(queue_id),
        point: core::num::NonZeroU64::new(point).unwrap(),
    }
}

#[test]
fn session_ids_start_at_one_and_each_comes_once() {
    let ids = SessionIds::default();
    assert_eq!(
        [ids.next(), ids.next()],
        [Some(SessionId(1)), Some(SessionId(2))]
    );
}

#[test]
fn session_ids_run_out_before_the_id_that_names_no_file() {
    let ids = SessionIds(AtomicU32::new(NO_FILE - 2));
    assert_eq!(ids.next(), Some(SessionId(NO_FILE - 1)));
    assert_eq!([ids.next(), ids.next()], [None, None]);
}
