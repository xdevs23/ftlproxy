// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The vendors that the forwarder supports, and the choice of the vendor of a device.
//!
//! [`Vendor`] is the registry of one vendor. It implements [`Registry`] and [`Driver`] by passing
//! every call to that registry, so code written against the traits works with any vendor through
//! the one type. [`Vendor::from_drm_name`] chooses the vendor of a device by the name of the DRM
//! driver that the device uses, which the identity of the device contains. This is the only place
//! that chooses which vendor handles a device.
//!
//! With the feature `host`, [`Vendor`] also implements [`Policy`], and `HostDriver`,
//! `GuestBindRewrite` and `SweepReport` of `ftlproxy-host-driver`, by passing every call to the
//! host half of the vendor. The host half needs the standard library. kbuild enables none of the
//! features, so the kernel module builds without the feature and does not link the rules of the
//! host.
//!
//! # Adding a vendor
//!
//! 1. Add the crates of the vendor under `crates/`, which the workspace takes as members by its
//!    glob: the uAPI crate of its driver, its registry and guest driver, and its host half.
//! 2. Add a path entry for each of them to `[workspace.dependencies]` of the root manifest, which
//!    the layer check requires.
//! 3. Add the vendor crate to the `[dependencies]` of the manifest of this crate, and the crate of
//!    its host half as an optional dependency that the feature `host` enables.
//! 4. Add a line with the name of the variant, the registry type of the vendor and the type of its
//!    host half to the list of the `vendors!` invocation below. The registry type is [`Copy`],
//!    [`Default`] and [`Debug`], and implements [`DrmName`], [`Registry`] and [`Driver`]. The type
//!    of the host half is [`Default`] and implements [`Policy`], `HostDriver`,
//!    `GuestBindRewrite` and `SweepReport`. The build of this crate fails for a dependency of step 3
//!    that the list does not use.
//! 5. Add the list of the crates of the vendor to `[vendors]` in `layers.toml`. The layer check
//!    fails for a vendor there none of whose crates this crate depends on.
//! 6. Add `nix/vendors/<name>.nix` with the uAPI header and the guest userspace of its driver,
//!    named as in `[vendors]`, and the programs of the vendor under `packages`, which become
//!    outputs of their names. The evaluation of the flake fails when the files of that directory
//!    and `[vendors]` list different vendors, and when two vendors define a package of one name.
//!
//! The crate builds under kbuild, so without the feature `host` it needs no allocator.
//!
//! # What a vendor fits into
//!
//! The core, the workers and the module serve a vendor without a change when its driver fits their
//! concepts:
//!
//! - It maps how its work makes known that it completed onto [`Completion`]: syncobjs, or user
//!   fences alone.
//! - It maps the engine classes of its uAPI onto [`EngineClass`]. A class outside them arrives as
//!   `EngineClass::Unknown`. A new kind of work changes the plan language and is a separate
//!   change.
//! - Each queue and bind uses a VM that an ioctl of the file created.
//!
//! A driver that does not fit changes the shared concept first, in a change of its own.
//!
//! [`Completion`]: ftlproxy_core::walk::Completion
//! [`Debug`]: core::fmt::Debug
//! [`DrmName`]: ftlproxy_core::DrmName
//! [`Driver`]: ftlproxy_core::driver::Driver
//! [`EngineClass`]: ftlproxy_core::EngineClass
//! [`Policy`]: ftlproxy_core::policy::Policy
//! [`Registry`]: ftlproxy_core::walk::Registry

#![no_std]
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(unused_crate_dependencies))]

#[cfg(feature = "host")]
extern crate alloc;

macro_rules! vendors {
    ($visibility:vis $($name:ident($vendor:ty, $host:ty)),+ $(,)?) => {
        /// The vendor of a device: the registry of its driver.
        #[derive(Clone, Copy, Debug)]
        $visibility enum Vendor {
            $(
                #[doc = concat!("The vendor `", stringify!($vendor), "`.")]
                $name($vendor),
            )+
        }

        impl Vendor {
            /// The vendor whose DRM driver has the name `name`, if there is one. The name is that of
            /// `DRM_IOCTL_VERSION`, as bytes without a terminator.
            #[must_use]
            $visibility fn from_drm_name(name: &[u8]) -> Option<Vendor> {
                Vendor::listed().find(|vendor| vendor.drm_name().as_bytes() == name)
            }

            /// The name of the DRM driver of the vendor.
            #[must_use]
            $visibility const fn drm_name(&self) -> &'static str {
                match self {
                    $(Vendor::$name(_) => <$vendor as ::ftlproxy_core::DrmName>::DRM_NAME,)+
                }
            }

            fn listed() -> impl Iterator<Item = Vendor> {
                [$(Vendor::$name(<$vendor>::default())),+].into_iter()
            }
        }

        const _: () = {
            use ::ftlproxy_core::driver::{Create, Driver, DriverState, GuestServices, Rewrite};
            use ::ftlproxy_core::walk::{Ioctl, Operation, Registry, Visitor};
            use ::ftlproxy_wire::Errno;
            use ::ftlproxy_wire::session::ObjectId;

            impl Registry for Vendor {
                fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
                    match self {
                        $(Vendor::$name(vendor) => Registry::ioctl(vendor, nr),)+
                    }
                }

                fn operation(&self, nr: u32, args: &[u8]) -> Option<Operation> {
                    match self {
                        $(Vendor::$name(vendor) => Registry::operation(vendor, nr, args),)+
                    }
                }

                fn selector(&self, nr: u32, args: &[u8]) -> Option<u32> {
                    match self {
                        $(Vendor::$name(vendor) => Registry::selector(vendor, nr, args),)+
                    }
                }
            }

            impl Driver for Vendor {
                fn commands(&self) -> &'static [::ftlproxy_uapi::Ioctl] {
                    match self {
                        $(Vendor::$name(vendor) => Driver::commands(vendor),)+
                    }
                }

                fn forwards(&self, nr: u32) -> bool {
                    match self {
                        $(Vendor::$name(vendor) => Driver::forwards(vendor, nr),)+
                    }
                }

                fn local(
                    &self,
                    nr: u32,
                    args: &mut [u8],
                    guest: &mut dyn GuestServices,
                ) -> Option<Result<(), Errno>> {
                    match self {
                        $(Vendor::$name(vendor) => Driver::local(vendor, nr, args, guest),)+
                    }
                }

                fn rewrite(&self, operation: Operation) -> Option<&'static Rewrite> {
                    match self {
                        $(Vendor::$name(vendor) => Driver::rewrite(vendor, operation),)+
                    }
                }

                fn create_memory_object(
                    &self,
                    size: u64,
                    state: &mut DriverState,
                    create: &mut Create<'_>,
                ) -> Result<ObjectId, Errno> {
                    match self {
                        $(
                            Vendor::$name(vendor) => {
                                Driver::create_memory_object(vendor, size, state, create)
                            }
                        )+
                    }
                }
            }
        };

        #[cfg(feature = "host")]
        const _: () = {
            use ::alloc::boxed::Box;
            use ::alloc::collections::BTreeSet;
            use ::alloc::sync::Arc;
            use ::core::num::NonZeroU64;
            use ::core::ops::Range;
            use ::ftlproxy_core::driver::Condition;
            use ::ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
            use ::ftlproxy_core::walk::{Feature, Operation};
            use ::ftlproxy_host_driver::bind::{
                BindCompletion, BindError, GuestBindRewrite, GuestRamObjects, MemoryBindError,
                MemoryBinder, RewrittenBind,
            };
            use ::ftlproxy_host_driver::copy::{CopyEngine, CopyFailure};
            use ::ftlproxy_host_driver::region::RegionSizeError;
            use ::ftlproxy_host_driver::sweep::{JsonPointer, Recorded, SweepReport};
            use ::ftlproxy_host_driver::{HostDriver, Node, SessionCall, UserFenceWait};
            use ::ftlproxy_log::CountedEngine;
            use ::ftlproxy_wire::Errno;
            use ::serde_json::Value;

            impl Policy for Vendor {
                fn check_use(&self, used: &dyn Feature) -> Result<(), UseDenied> {
                    match self {
                        $(Vendor::$name(_) => <$host>::default().check_use(used),)+
                    }
                }

                fn host_rewrite(&self, operation: Operation) -> Option<HostRewrite> {
                    match self {
                        $(Vendor::$name(_) => <$host>::default().host_rewrite(operation),)+
                    }
                }
            }

            impl HostDriver for Vendor {
                fn mmap_offset(&self, node: &dyn Node, handle: u32) -> Result<u64, Errno> {
                    match self {
                        $(Vendor::$name(_) => <$host>::default().mmap_offset(node, handle),)+
                    }
                }

                fn user_fence_wait(
                    &self,
                    addr: u64,
                    condition: Condition,
                    queue: Option<u32>,
                ) -> Result<Arc<dyn UserFenceWait>, Errno> {
                    match self {
                        $(
                            Vendor::$name(_) => {
                                <$host>::default().user_fence_wait(addr, condition, queue)
                            }
                        )+
                    }
                }

                fn counted_engine(&self, name: &str) -> CountedEngine {
                    match self {
                        $(Vendor::$name(_) => <$host>::default().counted_engine(name),)+
                    }
                }

                fn memory_binder(
                    &self,
                    node: &Arc<dyn Node>,
                ) -> Result<Box<dyn MemoryBinder>, MemoryBindError> {
                    match self {
                        $(Vendor::$name(_) => <$host>::default().memory_binder(node),)+
                    }
                }

                fn unbind(
                    &self,
                    node: &dyn Node,
                    vm: u32,
                    spans: &[Range<u64>],
                ) -> Result<(), BindError> {
                    match self {
                        $(Vendor::$name(_) => <$host>::default().unbind(node, vm, spans),)+
                    }
                }

                fn bind_completion(
                    &self,
                    queue: Option<u32>,
                ) -> Result<Box<dyn BindCompletion>, Errno> {
                    match self {
                        $(Vendor::$name(_) => <$host>::default().bind_completion(queue),)+
                    }
                }

                fn copy_engine(
                    &self,
                    node: &Arc<dyn Node>,
                ) -> Result<Option<Box<dyn CopyEngine>>, CopyFailure> {
                    match self {
                        $(Vendor::$name(_) => <$host>::default().copy_engine(node),)+
                    }
                }

                fn sweep(&self, call: &mut SessionCall<'_>) {
                    match self {
                        $(Vendor::$name(_) => <$host>::default().sweep(call),)+
                    }
                }

                fn shared_region_size(
                    &self,
                    call: &mut SessionCall<'_>,
                ) -> Result<Option<NonZeroU64>, RegionSizeError> {
                    match self {
                        $(Vendor::$name(_) => <$host>::default().shared_region_size(call),)+
                    }
                }
            }

            impl GuestBindRewrite for Vendor {
                fn rewrite_guest_bind(
                    &self,
                    args: &[u8],
                    segments: &[u8],
                    objects: &mut dyn GuestRamObjects,
                ) -> Result<RewrittenBind, Errno> {
                    match self {
                        $(
                            Vendor::$name(_) => {
                                <$host>::default().rewrite_guest_bind(args, segments, objects)
                            }
                        )+
                    }
                }
            }

            impl SweepReport for Vendor {
                fn report_sweep(&self, calls: &[Recorded]) -> Value {
                    match self {
                        $(Vendor::$name(_) => <$host>::default().report_sweep(calls),)+
                    }
                }

                fn guest_rewritten(
                    &self,
                    report: &Value,
                ) -> Result<BTreeSet<JsonPointer>, ::serde_json::Error> {
                    match self {
                        $(Vendor::$name(_) => <$host>::default().guest_rewritten(report),)+
                    }
                }
            }
        };
    };
}

vendors! {
    pub Xe(ftlproxy_xe::Xe, ftlproxy_xe_host::XeHost),
}

#[cfg(test)]
mod tests;
