// SPDX-License-Identifier: GPL-3.0-only

//! The vendors that the host supports, and the choice of the vendor of a device.
//!
//! [`Vendor`] is the registry of one vendor. Like `Vendor` of `ftlproxy-vendors`, it implements
//! [`Registry`] and [`Driver`] and chooses the vendor of a device by the name of its DRM driver.
//! It also implements [`Policy`], [`HostDriver`], [`GuestBindRewrite`] and [`SweepReport`] by
//! passing every call to the host half of the vendor.
//!
//! The build script registers every dependency of this crate whose crate has a `src/register.rs`,
//! in the order of the crate names. The documentation of `ftlproxy-vendors` lists the steps that
//! add a vendor.
//!
//! [`Driver`]: ftlproxy_core::driver::Driver
//! [`GuestBindRewrite`]: ftlproxy_host_driver::bind::GuestBindRewrite
//! [`HostDriver`]: ftlproxy_host_driver::HostDriver
//! [`Policy`]: ftlproxy_core::policy::Policy
//! [`Registry`]: ftlproxy_core::walk::Registry
//! [`SweepReport`]: ftlproxy_host_driver::sweep::SweepReport

#![forbid(unsafe_code)]
#![deny(unused_crate_dependencies)]

macro_rules! vendors {
    ($visibility:vis $($name:ident($vendor:ty, $host:ty)),* $(,)?) => {
        ftlproxy_core::registered_vendors!($visibility Vendor(Registered) { $($name($vendor)),* });

        const _: () = {
            use ::std::collections::BTreeSet;
            use ::std::num::NonZeroU64;
            use ::std::path::{Path, PathBuf};
            use ::std::sync::Arc;

            use ::ftlproxy_core::driver::Condition;
            use ::ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
            use ::ftlproxy_core::walk::{Feature, Operation};
            use ::ftlproxy_host_driver::bind::{
                BindCompletion, GuestBindRewrite, GuestRamObjects, MemoryBindError, MemoryBinder,
                RewrittenBind,
            };
            use ::ftlproxy_host_driver::character::CharacterFileUnknown;
            use ::ftlproxy_host_driver::copy::{CopyEngine, CopyFailure};
            use ::ftlproxy_host_driver::region::RegionSizeError;
            use ::ftlproxy_host_driver::sweep::{JsonPointer, Recorded, SweepReport};
            use ::ftlproxy_host_driver::{
                FileCall, HostDriver, Node, SessionCall, UserFenceWait,
            };
            use ::ftlproxy_log::CountedEngine;
            use ::ftlproxy_wire::Errno;
            use ::serde_json::Value;

            impl Policy for Vendor {
                fn check_use(&self, used: &dyn Feature) -> Result<(), UseDenied> {
                    match (self.0, used) {
                        $((Registered::$name(_), used) => <$host>::default().check_use(used),)*
                    }
                }

                fn host_rewrite(&self, operation: Operation) -> Option<HostRewrite> {
                    match (self.0, operation) {
                        $(
                            (Registered::$name(_), operation) => {
                                <$host>::default().host_rewrite(operation)
                            }
                        )*
                    }
                }
            }

            impl HostDriver for Vendor {
                fn mmap_offset(&self, node: &dyn Node, handle: u32) -> Result<u64, Errno> {
                    match (self.0, node, handle) {
                        $(
                            (Registered::$name(_), node, handle) => {
                                <$host>::default().mmap_offset(node, handle)
                            }
                        )*
                    }
                }

                fn user_fence_wait(
                    &self,
                    addr: u64,
                    condition: Condition,
                    queue: Option<u32>,
                ) -> Result<Arc<dyn UserFenceWait>, Errno> {
                    match (self.0, addr, condition, queue) {
                        $(
                            (Registered::$name(_), addr, condition, queue) => {
                                <$host>::default().user_fence_wait(addr, condition, queue)
                            }
                        )*
                    }
                }

                fn counted_engine(&self, name: &str) -> CountedEngine {
                    match (self.0, name) {
                        $(
                            (Registered::$name(_), name) => {
                                <$host>::default().counted_engine(name)
                            }
                        )*
                    }
                }

                fn memory_binder(
                    &self,
                    node: &Arc<dyn Node>,
                ) -> Result<Box<dyn MemoryBinder>, MemoryBindError> {
                    match (self.0, node) {
                        $((Registered::$name(_), node) => <$host>::default().memory_binder(node),)*
                    }
                }

                fn bind_completion(
                    &self,
                    queue: Option<u32>,
                ) -> Result<Box<dyn BindCompletion>, Errno> {
                    match (self.0, queue) {
                        $(
                            (Registered::$name(_), queue) => {
                                <$host>::default().bind_completion(queue)
                            }
                        )*
                    }
                }

                fn copy_engine(
                    &self,
                    node: &Arc<dyn Node>,
                ) -> Result<Option<Box<dyn CopyEngine>>, CopyFailure> {
                    match (self.0, node) {
                        $((Registered::$name(_), node) => <$host>::default().copy_engine(node),)*
                    }
                }

                fn sweep(&self, call: &mut SessionCall<'_>) {
                    match (self.0, call) {
                        $((Registered::$name(_), call) => <$host>::default().sweep(call),)*
                    }
                }

                fn shared_region_size(
                    &self,
                    query: &mut FileCall<'_>,
                ) -> Result<Option<NonZeroU64>, RegionSizeError> {
                    match (self.0, query) {
                        $(
                            (Registered::$name(_), query) => {
                                <$host>::default().shared_region_size(query)
                            }
                        )*
                    }
                }

                fn queue_banned(&self, node: &dyn Node, handle: u32) -> Result<bool, Errno> {
                    match (self.0, node, handle) {
                        $(
                            (Registered::$name(_), node, handle) => {
                                <$host>::default().queue_banned(node, handle)
                            }
                        )*
                    }
                }

                fn character_driver(&self) -> Option<&'static str> {
                    match self.0 {
                        $(Registered::$name(_) => <$host>::default().character_driver(),)*
                    }
                }

                fn check_release(&self) -> Result<(), CharacterFileUnknown> {
                    match self.0 {
                        $(Registered::$name(_) => <$host>::default().check_release(),)*
                    }
                }

                fn character_file(
                    &self,
                    index: u8,
                    render: &Path,
                ) -> Result<PathBuf, CharacterFileUnknown> {
                    match (self.0, index, render) {
                        $(
                            (Registered::$name(_), index, render) => {
                                <$host>::default().character_file(index, render)
                            }
                        )*
                    }
                }

                fn gpu(&self, render: &dyn Node) -> Result<Option<u32>, Errno> {
                    match (self.0, render) {
                        $((Registered::$name(_), render) => <$host>::default().gpu(render),)*
                    }
                }
            }

            impl Vendor {
                /// The vendor whose character devices belong to the GPUs that the driver `driver`
                /// of the kernel binds.
                #[must_use]
                $visibility fn of_character_driver(driver: &str) -> Option<Vendor> {
                    Vendor::listed().find(|vendor| vendor.character_driver() == Some(driver))
                }
            }

            impl GuestBindRewrite for Vendor {
                fn rewrite_guest_bind(
                    &self,
                    args: &[u8],
                    segments: &[u8],
                    objects: &mut dyn GuestRamObjects,
                ) -> Result<RewrittenBind, Errno> {
                    match (self.0, args, segments, objects) {
                        $(
                            (Registered::$name(_), args, segments, objects) => {
                                <$host>::default().rewrite_guest_bind(args, segments, objects)
                            }
                        )*
                    }
                }
            }

            impl SweepReport for Vendor {
                fn report_sweep(
                    &self,
                    calls: &[Recorded],
                ) -> Result<Value, ::serde_json::Error> {
                    match (self.0, calls) {
                        $((Registered::$name(_), calls) => <$host>::default().report_sweep(calls),)*
                    }
                }

                fn guest_rewritten(
                    &self,
                    report: &Value,
                ) -> Result<BTreeSet<JsonPointer>, ::serde_json::Error> {
                    match (self.0, report) {
                        $(
                            (Registered::$name(_), report) => {
                                <$host>::default().guest_rewritten(report)
                            }
                        )*
                    }
                }
            }
        };
    };
}

macro_rules! registrations {
    ($($name:ident => $registering:ident),* $(,)?) => {
        vendors! {
            pub $($name($registering::register::Vendor, $registering::register::Host)),*
        }
    };
}

include!(concat!(env!("OUT_DIR"), "/registrations.rs"));

#[cfg(test)]
mod tests;
