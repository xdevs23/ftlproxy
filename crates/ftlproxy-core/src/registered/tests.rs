// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use core::cell::RefCell;
use core::convert::Infallible;
use core::ptr;

use std::vec::Vec;

use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_wire::session::{ObjectId, QueueId};
use ftlproxy_wire::{Errno, SessionFile};

use crate::DrmName;
use crate::character::{
    CharacterDevice, CharacterDevices, CharacterNode, FileRegistry, Memory, Minor,
    NoCharacterDevices, VendorFile,
};
use crate::driver::{Condition, Create, Driver, DriverState, GuestServices, Rewrite};
use crate::rewrite::ClockId;
use crate::walk::{Completion, Ioctl, Operation, Registry, Visitor};

#[derive(Clone, Copy, Debug, Default)]
struct Fake<const ID: u8>;

impl DrmName for Fake<1> {
    const DRM_NAME: &'static str = "alpha";
}

impl DrmName for Fake<2> {
    const DRM_NAME: &'static str = "alphabet";
}

impl CharacterDevices for Fake<1> {
    type Registry = NoCharacterDevices;

    const CHARACTER_DEVICES: &'static [CharacterDevice<NoCharacterDevices>] = &[];
}

const CONTROL: CharacterNode = CharacterNode {
    name: c"alphactl",
    major: 240,
    minor: Minor::Fixed(7),
    mode: 0o666,
    maps: Memory::System,
};

impl CharacterDevices for Fake<2> {
    type Registry = Fake<3>;

    const CHARACTER_DEVICES: &'static [CharacterDevice<Fake<3>>] = &[CharacterDevice {
        node: CONTROL,
        registry: Fake,
    }];
}

registered_vendors!(Vendor(Registered) {
    First(Fake<1>),
    Second(Fake<2>),
});

mod without_vendors {
    use crate::character::FileRegistry;

    registered_vendors!(Vendor(Registered) {});

    #[test]
    fn no_name_chooses_a_vendor_when_none_is_registered() {
        assert_eq!(Vendor::listed().count(), 0);
        assert!(Vendor::from_drm_name(b"alpha").is_none());
    }

    #[test]
    fn no_vendor_has_files_when_none_is_registered() {
        let files = Vendor::listed().filter_map(|vendor| {
            let nodes = vendor.character_nodes().count();
            vendor
                .on(super::SessionFile::Render)
                .map(|render| (render.file(), nodes))
        });
        assert_eq!(files.count(), 0);
    }
}

#[derive(Debug, PartialEq)]
enum Call {
    Ioctl { fake: u8, nr: u32 },
    Operation { fake: u8, nr: u32 },
    Selector { fake: u8, nr: u32 },
    FileVm { fake: u8 },
    Forwards { fake: u8, nr: u32 },
    Local { fake: u8, nr: u32 },
    Rewrite { fake: u8, operation: Operation },
    CreateMemoryObject { fake: u8, size: u64 },
}

std::thread_local! {
    static CALLS: RefCell<Vec<Call>> = const { RefCell::new(Vec::new()) };
}

fn record(call: Call) {
    CALLS.with_borrow_mut(|calls| calls.push(call));
}

fn recorded() -> Vec<Call> {
    CALLS.take()
}

static REWRITE: Rewrite = Rewrite::SystemMemory(|_, _| Ok(()));

const COMMANDS: [Option<ftlproxy_uapi::Ioctl>; 3] = [
    Some(ftlproxy_uapi::Ioctl::new(DRM_IOCTL_GEM_CLOSE, c"ONE")),
    Some(ftlproxy_uapi::Ioctl::new(DRM_IOCTL_GEM_CLOSE, c"TWO")),
    Some(ftlproxy_uapi::Ioctl::new(DRM_IOCTL_GEM_CLOSE, c"THREE")),
];

impl<const ID: u8> Registry for Fake<ID> {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        record(Call::Ioctl { fake: ID, nr });
        None
    }

    fn operation(&self, nr: u32, _: &[u8]) -> Option<Operation> {
        record(Call::Operation { fake: ID, nr });
        let selector = (ID == 2).then_some(3);
        Some(Operation { nr, selector })
    }

    fn selector(&self, nr: u32, _: &[u8]) -> Option<u32> {
        record(Call::Selector { fake: ID, nr });
        (ID == 2).then_some(3)
    }

    fn file_vm(&self) -> Option<Completion> {
        record(Call::FileVm { fake: ID });
        (ID == 2).then_some(Completion::Syncobj)
    }
}

struct Refusing;

impl GuestServices for Refusing {
    fn mmap_offset(&mut self, _handle: u32) -> Result<u64, Errno> {
        Err(Errno::ENOENT)
    }

    fn check_queue(&mut self, _queue: QueueId) -> Result<(), Errno> {
        Err(Errno::EIO)
    }

    fn queue_banned(&mut self, _queue: QueueId) -> Result<bool, Errno> {
        Err(Errno::ENOENT)
    }

    fn clock(&mut self, _clock: ClockId) -> Result<u64, Errno> {
        Err(Errno::EIO)
    }

    fn ticks(&mut self, _timeout: i64, _absolute: bool) -> u64 {
        0
    }

    fn wait(
        &mut self,
        _addr: u64,
        _condition: Condition,
        _queue: Option<QueueId>,
        _ticks: u64,
    ) -> Result<(), Errno> {
        Err(Errno::EIO)
    }
}

impl<const ID: u8> Driver for Fake<ID> {
    fn commands(&self) -> &'static [Option<ftlproxy_uapi::Ioctl>] {
        &COMMANDS[..usize::from(ID)]
    }

    fn forwards(&self, nr: u32) -> bool {
        record(Call::Forwards { fake: ID, nr });
        true
    }

    fn local(
        &self,
        nr: u32,
        args: &mut [u8],
        guest: &mut dyn GuestServices,
    ) -> Option<Result<(), Errno>> {
        record(Call::Local { fake: ID, nr });
        args[0] = ID;
        Some(guest.mmap_offset(nr).map(drop))
    }

    fn rewrite(&self, operation: Operation) -> Option<&'static Rewrite> {
        record(Call::Rewrite {
            fake: ID,
            operation,
        });
        Some(&REWRITE)
    }

    fn create_memory_object(
        &self,
        size: u64,
        state: &mut DriverState,
        create: &mut Create<'_>,
    ) -> Result<ObjectId, Errno> {
        record(Call::CreateMemoryObject { fake: ID, size });
        create(u32::from(ID), &mut [])?;
        *state = DriverState(u32::from(ID));
        ObjectId::new(u32::from(ID)).ok_or(Errno::EIO)
    }
}

fn first() -> Vendor {
    Vendor(Registered::First(VendorFile::render(Fake)))
}

fn second() -> Vendor {
    Vendor(Registered::Second(VendorFile::render(Fake)))
}

fn second_control() -> Vendor {
    second().on(SessionFile::Character(0)).unwrap()
}

/// Each fake with the registry that serves it: the render nodes of both vendors, and the character
/// device of the second, which the fake 3 serves.
fn vendors() -> [(u8, Vendor); 3] {
    [(1, first()), (2, second()), (3, second_control())]
}

#[test]
fn the_name_of_a_driver_chooses_its_vendor() {
    assert!(matches!(
        Vendor::from_drm_name(b"alpha"),
        Some(Vendor(Registered::First(_)))
    ));
    assert!(matches!(
        Vendor::from_drm_name(b"alphabet"),
        Some(Vendor(Registered::Second(_)))
    ));
}

#[test]
fn a_name_that_is_not_exactly_one_of_the_names_chooses_no_vendor() {
    for name in [
        &b""[..],
        b"alph",
        b"alpha\0",
        b"Alpha",
        b"alphabets",
        b"beta",
    ] {
        assert!(
            Vendor::from_drm_name(name).is_none(),
            "{name:?} chose a vendor"
        );
    }
}

#[test]
fn a_vendor_reports_the_name_of_its_driver() {
    assert_eq!(first().drm_name(), "alpha");
    assert_eq!(second().drm_name(), "alphabet");
    assert_eq!(second_control().drm_name(), "alphabet");
}

#[test]
fn every_registered_vendor_is_listed_in_the_order_of_registration() {
    let names: Vec<&str> = Vendor::listed().map(|vendor| vendor.drm_name()).collect();
    assert_eq!(names, ["alpha", "alphabet"]);
}

#[test]
fn the_registry_passes_an_ioctl_to_its_vendor() {
    for (fake, vendor) in vendors() {
        assert!(vendor.ioctl::<Infallible>(7).is_none());
        assert_eq!(recorded(), [Call::Ioctl { fake, nr: 7 }]);
    }
}

#[test]
fn the_registry_passes_the_operation_of_a_call_to_its_vendor() {
    for (fake, vendor) in vendors() {
        let selector = (fake == 2).then_some(3);
        assert_eq!(
            vendor.operation(9, &[]),
            Some(Operation { nr: 9, selector })
        );
        assert_eq!(recorded(), [Call::Operation { fake, nr: 9 }]);
    }
}

#[test]
fn the_registry_passes_the_selector_of_a_call_to_its_vendor() {
    for (fake, vendor) in vendors() {
        assert_eq!(vendor.selector(9, &[]), (fake == 2).then_some(3));
        assert_eq!(recorded(), [Call::Selector { fake, nr: 9 }]);
    }
}

#[test]
fn the_registry_passes_the_vm_of_the_file_to_its_vendor() {
    for (fake, vendor) in vendors() {
        let file_vm = (fake == 2).then_some(Completion::Syncobj);
        assert_eq!(vendor.file_vm(), file_vm);
        assert_eq!(recorded(), [Call::FileVm { fake }]);
    }
}

#[test]
fn the_driver_returns_the_table_of_its_vendor() {
    for (fake, vendor) in vendors() {
        assert_eq!(vendor.commands().len(), usize::from(fake));
    }
}

#[test]
fn the_driver_passes_the_forwarding_of_an_ioctl_to_its_vendor() {
    for (fake, vendor) in vendors() {
        assert!(vendor.forwards(5));
        assert_eq!(recorded(), [Call::Forwards { fake, nr: 5 }]);
    }
}

#[test]
fn the_driver_passes_a_local_ioctl_with_its_bytes_and_services_to_its_vendor() {
    for (fake, vendor) in vendors() {
        let mut args = [0; 2];
        let result = vendor.local(6, &mut args, &mut Refusing);
        assert_eq!(result, Some(Err(Errno::ENOENT)));
        assert_eq!(args, [fake, 0]);
        assert_eq!(recorded(), [Call::Local { fake, nr: 6 }]);
    }
}

#[test]
fn the_driver_passes_the_rewrite_of_an_operation_to_its_vendor() {
    let operation = Operation {
        nr: 8,
        selector: None,
    };
    for (fake, vendor) in vendors() {
        assert!(
            vendor
                .rewrite(operation)
                .is_some_and(|r| ptr::eq(r, &raw const REWRITE))
        );
        assert_eq!(recorded(), [Call::Rewrite { fake, operation }]);
    }
}

#[test]
fn the_driver_passes_the_creation_of_a_memory_object_to_its_vendor() {
    for (fake, vendor) in vendors() {
        let mut state = DriverState::default();
        let mut created = Vec::new();
        let id = vendor.create_memory_object(4096, &mut state, &mut |nr, _| {
            created.push(nr);
            Ok(())
        });
        assert_eq!(id, Ok(ObjectId::new(u32::from(fake)).unwrap()));
        assert_eq!(state, DriverState(u32::from(fake)));
        assert_eq!(created, [u32::from(fake)]);
        assert_eq!(recorded(), [Call::CreateMemoryObject { fake, size: 4096 }]);
    }
}

#[test]
fn a_vendor_has_the_files_of_its_character_devices_besides_its_render_node() {
    assert_eq!(second().file(), SessionFile::Render);
    assert_eq!(second_control().file(), SessionFile::Character(0));
    assert_eq!(
        second_control()
            .on(SessionFile::Render)
            .map(|render| render.file()),
        Some(SessionFile::Render)
    );
    assert!(second().on(SessionFile::Character(1)).is_none());
    assert!(first().on(SessionFile::Character(0)).is_none());
}

#[test]
fn a_vendor_lists_the_nodes_of_its_character_devices() {
    assert_eq!(first().character_nodes().count(), 0);
    let nodes: Vec<_> = second_control().character_nodes().collect();
    assert_eq!(nodes, [(0, CONTROL)]);
}
