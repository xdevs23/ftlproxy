// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

mod listed {
    extern crate std;

    use std::collections::HashSet;

    use ftlproxy_core::driver::Driver;
    use ftlproxy_uapi::drm::{DRM_COMMAND_BASE, DRM_COMMAND_END};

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
    fn the_table_of_a_vendor_is_dense() {
        for vendor in Vendor::listed() {
            ftlproxy_uapi::assert_dense_table(vendor.commands());
        }
    }

    #[test]
    fn the_table_of_a_vendor_fits_the_range_of_driver_ioctls() {
        let range = usize::try_from(DRM_COMMAND_END - DRM_COMMAND_BASE).unwrap();
        for vendor in Vendor::listed() {
            let len = vendor.commands().len();
            assert!(
                len <= range,
                "the table of {:?} has {len} ioctls for a range of {range}",
                vendor.drm_name()
            );
        }
    }
}

mod delegation {
    extern crate std;

    use core::cell::RefCell;
    use core::convert::Infallible;
    use core::ptr;

    use std::vec::Vec;

    use ftlproxy_core::DrmName;
    use ftlproxy_core::driver::{Create, Driver, DriverState, GuestServices, Rewrite};
    use ftlproxy_core::walk::{Ioctl, Operation, Registry, Visitor};
    use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
    use ftlproxy_wire::Errno;
    use ftlproxy_wire::session::{ObjectId, QueueId};

    #[derive(Clone, Copy, Debug, Default)]
    pub(super) struct Fake<const ID: u8>;

    impl DrmName for Fake<1> {
        const DRM_NAME: &'static str = "alpha";
    }

    impl DrmName for Fake<2> {
        const DRM_NAME: &'static str = "alphabet";
    }

    vendors! {
        First(Fake<1>, Fake<1>),
        Second(Fake<2>, Fake<2>),
    }

    #[derive(Debug, PartialEq)]
    enum Call {
        Ioctl {
            fake: u8,
            nr: u32,
        },
        Operation {
            fake: u8,
            nr: u32,
        },
        Selector {
            fake: u8,
            nr: u32,
        },
        #[cfg(feature = "host")]
        CheckUse {
            fake: u8,
            used: &'static str,
        },
        #[cfg(feature = "host")]
        HostRewrite {
            fake: u8,
            operation: Operation,
        },
        Forwards {
            fake: u8,
            nr: u32,
        },
        Local {
            fake: u8,
            nr: u32,
        },
        Rewrite {
            fake: u8,
            operation: Operation,
        },
        CreateMemoryObject {
            fake: u8,
            size: u64,
        },
        #[cfg(feature = "host")]
        UserFenceWait {
            fake: u8,
            addr: u64,
            queue: Option<u32>,
        },
        #[cfg(feature = "host")]
        CountedEngine {
            fake: u8,
        },
        #[cfg(feature = "host")]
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

    static REWRITE: Rewrite = Rewrite::SystemMemory(|_, _| Ok(()));

    const COMMANDS: [ftlproxy_uapi::Ioctl; 2] = [
        ftlproxy_uapi::Ioctl::new(DRM_IOCTL_GEM_CLOSE, c"ONE"),
        ftlproxy_uapi::Ioctl::new(DRM_IOCTL_GEM_CLOSE, c"TWO"),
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
    }

    struct Refusing;

    impl GuestServices for Refusing {
        fn mmap_offset(&mut self, _handle: u32) -> Result<u64, Errno> {
            Err(Errno::ENOENT)
        }

        fn check_queue(&mut self, _queue: QueueId) -> Result<(), Errno> {
            Err(Errno::EIO)
        }

        fn clock(&mut self, _clock: ftlproxy_core::rewrite::ClockId) -> Result<u64, Errno> {
            Err(Errno::EIO)
        }

        fn ticks(&mut self, _timeout: i64, _absolute: bool) -> u64 {
            0
        }

        fn wait(
            &mut self,
            _addr: u64,
            _condition: ftlproxy_core::driver::Condition,
            _queue: Option<QueueId>,
            _ticks: u64,
        ) -> Result<(), Errno> {
            Err(Errno::EIO)
        }
    }

    impl<const ID: u8> Driver for Fake<ID> {
        fn commands(&self) -> &'static [ftlproxy_uapi::Ioctl] {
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

    fn vendors() -> [(u8, Vendor); 2] {
        [(1, Vendor::First(Fake)), (2, Vendor::Second(Fake))]
    }

    #[test]
    fn the_name_of_a_driver_chooses_its_vendor() {
        assert!(matches!(
            Vendor::from_drm_name(b"alpha"),
            Some(Vendor::First(_))
        ));
        assert!(matches!(
            Vendor::from_drm_name(b"alphabet"),
            Some(Vendor::Second(_))
        ));
    }

    #[test]
    fn a_name_that_is_not_exactly_one_of_the_names_chooses_no_vendor() {
        for name in [&b""[..], b"alph", b"alpha\0", b"Alpha", b"alphabets", b"xe"] {
            assert!(
                Vendor::from_drm_name(name).is_none(),
                "{name:?} chose a vendor"
            );
        }
    }

    #[test]
    fn a_vendor_reports_the_name_of_its_driver() {
        assert_eq!(Vendor::First(Fake).drm_name(), "alpha");
        assert_eq!(Vendor::Second(Fake).drm_name(), "alphabet");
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

    #[cfg(feature = "host")]
    mod host {
        extern crate std;

        use core::any::type_name;
        use std::borrow::ToOwned;
        use std::boxed::Box;
        use std::collections::BTreeSet;
        use std::format;
        use std::num::NonZeroU64;
        use std::ops::Range;
        use std::string::String;
        use std::sync::Arc;
        use std::vec::Vec;

        use ftlproxy_core::driver::Condition;
        use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
        use ftlproxy_core::walk::{Feature, Operation};
        use ftlproxy_host_driver::bind::{
            BindCompletion, BindError, GuestBindRewrite, GuestRamObjects, MemoryBindError,
            MemoryBinder, MemoryMap, RewrittenBind,
        };
        use ftlproxy_host_driver::copy::{CopyEngine, CopyFailure};
        use ftlproxy_host_driver::region::RegionSizeError;
        use ftlproxy_host_driver::sweep::{JsonPointer, Recorded, Replied, SweepReport};
        use ftlproxy_host_driver::{HostDriver, Node, SessionCall, UserFenceWait};
        use ftlproxy_log::CountedEngine;
        use ftlproxy_wire::session::{Compare, ObjectId};
        use ftlproxy_wire::{Called, Errno};
        use serde_json::{Value, json};

        use super::{Call, Fake, record, recorded, vendors};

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

            fn unbind(
                &self,
                _node: &dyn Node,
                _vm: u32,
                _spans: &[Range<u64>],
            ) -> Result<(), BindError> {
                Err(BindError::Refused(Errno::EOPNOTSUPP))
            }

            fn bind_completion(
                &self,
                queue: Option<u32>,
            ) -> Result<Box<dyn BindCompletion>, Errno> {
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
                let _reply = call(u32::from(ID), &[], &[ID]);
            }

            fn shared_region_size(
                &self,
                call: &mut SessionCall<'_>,
            ) -> Result<Option<NonZeroU64>, RegionSizeError> {
                let called = call(u32::from(ID), &[ID], &[]);
                let size = NonZeroU64::new(u64::from(ID));
                called.map(|_| size).ok_or(RegionSizeError::NotRun)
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
                Ok(RewrittenBind {
                    args: std::vec![ID],
                    segments: segments.to_vec(),
                })
            }
        }

        impl<const ID: u8> SweepReport for Fake<ID> {
            fn report_sweep(&self, calls: &[Recorded]) -> Value {
                let calls: Vec<u32> = calls.iter().map(|call| call.nr).collect();
                json!({ "fake": ID, "calls": calls })
            }

            fn guest_rewritten(
                &self,
                report: &Value,
            ) -> Result<BTreeSet<JsonPointer>, serde_json::Error> {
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
                _object: ObjectId,
                _offset: u64,
                _range: u64,
                _addr: u64,
                _read_only: bool,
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
                let rewritten = vendor.rewrite_guest_bind(&[], &[7], &mut objects).unwrap();
                assert_eq!(rewritten.args, [fake]);
                assert_eq!(rewritten.segments, [7]);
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
                assert_eq!(issued, [(u32::from(fake), std::vec![fake])]);
            }
        }

        #[test]
        fn the_host_driver_passes_the_size_of_the_shared_region_to_its_vendor() {
            for (fake, vendor) in vendors() {
                let mut issued = Vec::new();
                let size = vendor.shared_region_size(&mut |nr, args, _| {
                    issued.push((nr, args.to_vec()));
                    Some(Called {
                        result: Ok(Vec::new()),
                        args: args.to_vec(),
                    })
                });
                assert_eq!(size, Ok(NonZeroU64::new(u64::from(fake))));
                assert_eq!(issued, [(u32::from(fake), std::vec![fake])]);
            }
        }

        #[test]
        fn the_report_on_a_sweep_goes_to_its_vendor() {
            let call = Recorded {
                nr: 5,
                args: std::vec![],
                segments: std::vec![],
                reply: Replied::Failed {
                    args: std::vec![],
                    errno: Errno::EINVAL,
                },
            };
            for (fake, vendor) in vendors() {
                let report = vendor.report_sweep(core::slice::from_ref(&call));
                assert_eq!(report, json!({ "fake": fake, "calls": [5] }));
                let rewritten: Vec<String> = vendor
                    .guest_rewritten(&report)
                    .unwrap()
                    .iter()
                    .map(std::string::ToString::to_string)
                    .collect();
                assert_eq!(
                    rewritten,
                    [format!("/calls/{fake}"), format!("/fake/{fake}")]
                );
            }
        }
    }
}
