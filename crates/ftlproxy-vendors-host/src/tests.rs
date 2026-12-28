// SPDX-License-Identifier: GPL-3.0-only

use std::any::type_name;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashSet};
use std::num::NonZeroU64;
use std::ops::Range;
use std::sync::Arc;

use ftlproxy_core::DrmName;
use ftlproxy_core::character::{CharacterDevice, CharacterDevices, NoCharacterDevices, VendorFile};
use ftlproxy_core::driver::{Condition, Create, Driver, DriverState, GuestServices, Rewrite};
use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::walk::{Feature, Ioctl, Operation, Registry, Visitor};
use ftlproxy_host_driver::bind::{
    BindCompletion, GuestBindRewrite, GuestRamObjects, MemoryBindError, MemoryBinder, MemoryMap,
    RewrittenBind,
};
use ftlproxy_host_driver::copy::{CopyEngine, CopyFailure};
use ftlproxy_host_driver::region::RegionSizeError;
use ftlproxy_host_driver::sweep::{JsonPointer, Recorded, Replied, SweepReport};
use ftlproxy_host_driver::{FileCall, HostDriver, Node, SessionCall, UserFenceWait};
use ftlproxy_log::CountedEngine;
use ftlproxy_wire::session::{Compare, ObjectId};
use ftlproxy_wire::{Called, Errno, SessionFile};
use serde_json::{Value, json};

mod registered {
    use std::collections::HashSet;

    use crate::Vendor;

    #[test]
    fn no_two_vendors_have_the_same_drm_name() {
        let mut names = HashSet::new();
        for vendor in Vendor::listed() {
            let name = vendor.drm_name();
            assert!(names.insert(name), "two vendors have the DRM name {name:?}");
        }
    }

    #[test]
    fn every_vendor_is_chosen_by_its_drm_name() {
        for vendor in Vendor::listed() {
            let chosen = Vendor::from_drm_name(vendor.drm_name().as_bytes());
            assert_eq!(
                chosen.map(|chosen| chosen.drm_name()),
                Some(vendor.drm_name())
            );
        }
    }
}

mod without_vendors {
    vendors! { pub(super) }

    #[test]
    fn no_name_chooses_a_vendor_when_none_is_registered() {
        assert_eq!(Vendor::listed().count(), 0);
        assert!(Vendor::from_drm_name(b"alpha").is_none());
        assert!(Vendor::of_character_driver("alpha").is_none());
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Fake<const ID: u8>;

impl DrmName for Fake<1> {
    const DRM_NAME: &'static str = "alpha";
}

impl DrmName for Fake<2> {
    const DRM_NAME: &'static str = "alphabet";
}

impl<const ID: u8> CharacterDevices for Fake<ID> {
    type Registry = NoCharacterDevices;

    const CHARACTER_DEVICES: &'static [CharacterDevice<NoCharacterDevices>] = &[];
}

vendors! {
    First(Fake<1>, Fake<1>),
    Second(Fake<2>, Fake<2>),
}

fn vendors() -> [(u8, Vendor); 2] {
    [
        (1, Vendor(Registered::First(VendorFile::render(Fake)))),
        (2, Vendor(Registered::Second(VendorFile::render(Fake)))),
    ]
}

#[derive(Debug, PartialEq)]
enum Call {
    CheckUse {
        fake: u8,
        used: &'static str,
    },
    HostRewrite {
        fake: u8,
        operation: Operation,
    },
    UserFenceWait {
        fake: u8,
        addr: u64,
        queue: Option<u32>,
    },
    CountedEngine {
        fake: u8,
    },
    BindCompletion {
        fake: u8,
        queue: Option<u32>,
    },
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

impl<const ID: u8> Registry for Fake<ID> {
    fn ioctl<V: Visitor>(&self, _: u32) -> Option<Ioctl<V>> {
        None
    }
}

impl<const ID: u8> Driver for Fake<ID> {
    fn commands(&self) -> &'static [Option<ftlproxy_uapi::Ioctl>] {
        &[]
    }

    fn forwards(&self, _: u32) -> bool {
        false
    }

    fn local(&self, _: u32, _: &mut [u8], _: &mut dyn GuestServices) -> Option<Result<(), Errno>> {
        None
    }

    fn rewrite(&self, _: Operation) -> Option<&'static Rewrite> {
        None
    }

    fn create_memory_object(
        &self,
        _: u64,
        _: &mut DriverState,
        _: &mut Create<'_>,
    ) -> Result<ObjectId, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

#[derive(Debug)]
struct Used;

impl Feature for Used {}

impl<const ID: u8> Policy for Fake<ID> {
    fn check_use(&self, used: &dyn Feature) -> Result<(), UseDenied> {
        record(Call::CheckUse {
            fake: ID,
            used: used.type_name(),
        });
        Err(UseDenied::Use)
    }

    fn host_rewrite(&self, operation: Operation) -> Option<HostRewrite> {
        record(Call::HostRewrite {
            fake: ID,
            operation,
        });
        Some(HostRewrite::Unsupported)
    }
}

impl<const ID: u8> HostDriver for Fake<ID> {
    fn mmap_offset(&self, _node: &dyn Node, _handle: u32) -> Result<u64, Errno> {
        Ok(u64::from(ID))
    }

    fn user_fence_wait(
        &self,
        addr: u64,
        _condition: Condition,
        queue: Option<u32>,
    ) -> Result<Arc<dyn UserFenceWait>, Errno> {
        record(Call::UserFenceWait {
            fake: ID,
            addr,
            queue,
        });
        Err(Errno::EOPNOTSUPP)
    }

    fn counted_engine(&self, name: &str) -> CountedEngine {
        record(Call::CountedEngine { fake: ID });
        CountedEngine::Unknown(name.to_owned())
    }

    fn memory_binder(
        &self,
        _node: &Arc<dyn Node>,
    ) -> Result<Box<dyn MemoryBinder>, MemoryBindError> {
        Err(MemoryBindError::NoCoherentMapping)
    }

    fn bind_completion(&self, queue: Option<u32>) -> Result<Box<dyn BindCompletion>, Errno> {
        record(Call::BindCompletion { fake: ID, queue });
        Err(Errno::EOPNOTSUPP)
    }

    fn copy_engine(
        &self,
        _node: &Arc<dyn Node>,
    ) -> Result<Option<Box<dyn CopyEngine>>, CopyFailure> {
        Ok(None)
    }

    fn sweep(&self, call: &mut SessionCall<'_>) {
        assert!(call(u32::from(ID), &[], &[ID]).is_none());
    }

    fn shared_region_size(
        &self,
        query: &mut FileCall<'_>,
    ) -> Result<Option<NonZeroU64>, RegionSizeError> {
        let called = query(SessionFile::Render, u32::from(ID), &[ID], &[]);
        let size = NonZeroU64::new(u64::from(ID));
        called.map(|_| size).ok_or(RegionSizeError::NotRun)
    }

    fn queue_banned(&self, _node: &dyn Node, _handle: u32) -> Result<bool, Errno> {
        Ok(ID == 2)
    }

    fn character_driver(&self) -> Option<&'static str> {
        (ID == 2).then_some("beta")
    }
}

impl<const ID: u8> GuestBindRewrite for Fake<ID> {
    fn rewrite_guest_bind(
        &self,
        _args: &[u8],
        segments: &[u8],
        objects: &mut dyn GuestRamObjects,
    ) -> Result<RewrittenBind, Errno> {
        objects.unmap(0..u64::from(ID));
        Ok(RewrittenBind::Ioctl {
            args: vec![ID],
            segments: segments.to_vec(),
        })
    }
}

impl<const ID: u8> SweepReport for Fake<ID> {
    fn report_sweep(&self, calls: &[Recorded]) -> Result<Value, serde_json::Error> {
        let calls: Vec<u32> = calls.iter().map(|call| call.nr).collect();
        Ok(json!({ "fake": ID, "calls": calls }))
    }

    fn guest_rewritten(&self, report: &Value) -> Result<BTreeSet<JsonPointer>, serde_json::Error> {
        let keys = report
            .as_object()
            .into_iter()
            .flat_map(|report| report.keys());
        Ok(keys
            .map(|key| JsonPointer::default().child(key).child(ID))
            .collect())
    }
}

#[test]
fn the_name_of_a_driver_chooses_its_vendor() {
    let chosen: HashSet<&str> = [&b"alpha"[..], b"alphabet"]
        .into_iter()
        .filter_map(Vendor::from_drm_name)
        .map(|vendor| vendor.drm_name())
        .collect();
    assert_eq!(chosen, HashSet::from(["alpha", "alphabet"]));
}

#[test]
fn the_driver_of_the_kernel_that_binds_a_gpu_chooses_the_vendor_of_its_character_devices() {
    let chosen = Vendor::of_character_driver("beta").map(|vendor| vendor.drm_name());
    assert_eq!(chosen, Some("alphabet"));
    assert!(Vendor::of_character_driver("alpha").is_none());
}

#[test]
fn the_policy_passes_a_use_to_its_vendor() {
    for (fake, vendor) in vendors() {
        let result = vendor.check_use(&Used);
        assert_eq!(result, Err(UseDenied::Use));
        assert_eq!(
            recorded(),
            [Call::CheckUse {
                fake,
                used: type_name::<Used>()
            }]
        );
    }
}

#[test]
fn the_policy_passes_an_operation_to_its_vendor() {
    let operation = Operation {
        nr: 3,
        selector: Some(4),
    };
    for (fake, vendor) in vendors() {
        assert!(matches!(
            vendor.host_rewrite(operation),
            Some(HostRewrite::Unsupported)
        ));
        assert_eq!(recorded(), [Call::HostRewrite { fake, operation }]);
    }
}

#[test]
fn the_host_driver_passes_a_wait_to_its_vendor() {
    let condition = Condition {
        value: 1,
        mask: u64::MAX,
        compare: Compare::Equal,
    };
    for (fake, vendor) in vendors() {
        let wait = vendor.user_fence_wait(16, condition, Some(2));
        assert_eq!(wait.err(), Some(Errno::EOPNOTSUPP));
        assert_eq!(
            recorded(),
            [Call::UserFenceWait {
                fake,
                addr: 16,
                queue: Some(2)
            }]
        );
    }
}

#[test]
fn the_host_driver_passes_the_completion_of_a_bind_to_its_vendor() {
    for (fake, vendor) in vendors() {
        let completion = vendor.bind_completion(Some(3));
        assert_eq!(completion.err(), Some(Errno::EOPNOTSUPP));
        assert_eq!(
            recorded(),
            [Call::BindCompletion {
                fake,
                queue: Some(3)
            }]
        );
    }
}

#[derive(Default)]
struct Unmaps(Vec<(u64, u64)>);

impl GuestRamObjects for Unmaps {
    fn is_in_guest_ram(&mut self, _object: ObjectId) -> bool {
        false
    }

    fn map_pages(
        &mut self,
        _: ObjectId,
        _: u64,
        _: u64,
        _: u64,
        _: bool,
        _: bool,
    ) -> Result<Vec<MemoryMap>, Errno> {
        Err(Errno::EINVAL)
    }

    fn mapped_spans(&mut self, _object: ObjectId) -> Vec<Range<u64>> {
        Vec::new()
    }

    fn unmap(&mut self, span: Range<u64>) {
        self.0.push((span.start, span.end));
    }

    fn finish_operation(&mut self) -> Result<(), Errno> {
        Ok(())
    }
}

#[test]
fn the_rewrite_of_a_bind_of_the_guest_goes_to_its_vendor() {
    for (fake, vendor) in vendors() {
        let mut objects = Unmaps::default();
        let RewrittenBind::Ioctl { args, segments } =
            vendor.rewrite_guest_bind(&[], &[7], &mut objects).unwrap()
        else {
            panic!("expected Ioctl rewrite");
        };
        assert_eq!(args, [fake]);
        assert_eq!(segments, [7]);
        assert_eq!(objects.0, [(0, u64::from(fake))]);
    }
}

#[test]
fn the_host_driver_passes_the_name_of_an_engine_to_its_vendor() {
    for (fake, vendor) in vendors() {
        assert_eq!(
            vendor.counted_engine("rcs"),
            CountedEngine::Unknown("rcs".to_owned())
        );
        assert_eq!(recorded(), [Call::CountedEngine { fake }]);
    }
}

#[test]
fn the_host_driver_passes_the_sweep_of_a_snapshot_to_its_vendor() {
    for (fake, vendor) in vendors() {
        let mut issued = Vec::new();
        vendor.sweep(&mut |nr, _, segments| {
            issued.push((nr, segments.to_vec()));
            None
        });
        assert_eq!(issued, [(u32::from(fake), vec![fake])]);
    }
}

#[test]
fn the_host_driver_passes_the_size_of_the_shared_region_to_its_vendor() {
    for (fake, vendor) in vendors() {
        let mut issued = Vec::new();
        let size = vendor.shared_region_size(&mut |file, nr, args, _| {
            assert_eq!(file, SessionFile::Render);
            issued.push((nr, args.to_vec()));
            Some(Called {
                result: Ok(Vec::new()),
                args: args.to_vec(),
            })
        });
        assert_eq!(size, Ok(NonZeroU64::new(u64::from(fake))));
        assert_eq!(issued, [(u32::from(fake), vec![fake])]);
    }
}

#[test]
fn the_report_on_a_sweep_goes_to_its_vendor() {
    let call = Recorded {
        nr: 5,
        args: vec![],
        segments: vec![],
        reply: Replied::Failed {
            args: vec![],
            errno: Errno::EINVAL,
        },
    };
    for (fake, vendor) in vendors() {
        let report = vendor.report_sweep(std::slice::from_ref(&call)).unwrap();
        assert_eq!(report, json!({ "fake": fake, "calls": [5] }));
        let rewritten: Vec<String> = vendor
            .guest_rewritten(&report)
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            rewritten,
            [format!("/calls/{fake}"), format!("/fake/{fake}")]
        );
    }
}
