// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The vendors that the guest supports, and the choice of the vendor of a device.
//!
//! [`Vendor`] is the registry of one vendor. It implements [`Registry`] and [`Driver`] by passing
//! every call to that registry, so code written against the traits works with any vendor through
//! the one type. [`Vendor::from_drm_name`] chooses the vendor of a device by the name of the DRM
//! driver that the device uses, which the identity of the device contains. The host chooses its
//! vendor through `ftlproxy-vendors-host` the same way.
//!
//! The build registers every dependency of this crate whose crate has a `src/register.rs`, in the
//! order of the crate names. Cargo builds take the registrations from the build script, and kbuild
//! takes them from the directory in `FTLPROXY_VENDORS_GEN`. The crate builds under kbuild, so it
//! needs no allocator, and it builds with no vendor registered.
//!
//! # Adding a vendor
//!
//! 1. Add the crates of the vendor under `crates/`: the uAPI crate of its driver, its registry and
//!    guest driver, and its host half.
//! 2. Add a path entry for each of them to `[workspace.dependencies]` of the root manifest, which
//!    the layer check requires.
//! 3. Give the registry crate a `src/register.rs` with `pub type Vendor`, the registry type of the
//!    vendor. The registry type is [`Copy`], [`Default`] and [`Debug`], and implements
//!    [`DrmName`], [`Registry`] and [`Driver`]. Give the crate of the host half a
//!    `src/register.rs` with `pub type Vendor`, the same registry type, and `pub type Host`, the
//!    type of the host half, which is [`Default`] and implements [`Policy`], `HostDriver`,
//!    `GuestBindRewrite` and `SweepReport`.
//! 4. Add the registry crate to the `[dependencies]` of this crate, and the crate of the host half
//!    to the `[dependencies]` of `ftlproxy-vendors-host`.
//! 5. Add the list of the crates of the vendor to `[vendors]` in `layers.toml`. The layer check
//!    fails for a vendor that a crate of `vendors_listed_by` does not depend on, and for a crate of
//!    a vendor without `src/register.rs` that such a crate depends on.
//! 6. Add `nix/vendors/<name>.nix` with the uAPI header and the guest userspace of its driver,
//!    named as in `[vendors]`, and the programs of the vendor under `packages`, which become
//!    outputs of their names. The evaluation of the flake fails when the files of that directory
//!    and `[vendors]` list different vendors, and when two vendors define a package of one name.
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
//!
//! A queue or a bind of the driver uses a VM that an ioctl of the file created, or the implicit VM
//! that each open DRM file of the driver owns: its walks name that VM as [`VmRef::OfFile`] for a
//! new queue and through [`Visitor::file_vm`] for a bind, and [`Registry::file_vm`] states how its
//! work completes.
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
//! [`Registry::file_vm`]: ftlproxy_core::walk::Registry::file_vm
//! [`Visitor::file_vm`]: ftlproxy_core::walk::Visitor::file_vm
//! [`VmRef::OfFile`]: ftlproxy_core::walk::VmRef::OfFile

#![no_std]
#![forbid(unsafe_code)]
#![deny(unused_crate_dependencies)]

macro_rules! registrations {
    ($($name:ident => $registering:ident),* $(,)?) => {
        ftlproxy_core::registered_vendors!(pub Vendor(Registered) {
            $($name($registering::register::Vendor)),*
        });
    };
}

#[cfg(ftlproxy_kbuild)]
include!(concat!(
    env!(
        "FTLPROXY_VENDORS_GEN",
        "FTLPROXY_VENDORS_GEN must be the output of `nix-build nix -A vendors-registrations`; the dev shell sets it"
    ),
    "/registrations.rs"
));

#[cfg(not(ftlproxy_kbuild))]
include!(concat!(env!("OUT_DIR"), "/registrations.rs"));

#[cfg(test)]
mod tests;
