// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The neutral interfaces of the forwarder.
//!
//! * [`EngineClass`] is the class of the engines that a queue runs on, in the words that the
//!   walks, the executor log and the vendor crates share.
//! * [`drm`] contains the ioctls of the DRM core, which every DRM driver shares, such as
//!   [`drm::GemClose`], the close of a buffer object by its handle.
//! * [`rewrite`] contains the data that the guest and a vendor crate use when the guest rewrites
//!   the reply to a device query: the readings of a clock, the system memory that the guest
//!   reports, and the error for data of the wrong layout.
//! * [`character`] contains the [`character::CharacterDevices`] that a vendor presents besides the
//!   DRM device of a GPU, and the [`character::VendorFile`], the registry of one host file of a
//!   vendor.
//! * [`driver`] contains the trait [`driver::Driver`], which the vendor crate of a driver
//!   implements for the guest, and the types that the guest and that crate use to handle the
//!   ioctls of the driver: the [`driver::Rewrite`] of the data that a call returns, the
//!   [`driver::Condition`] of a wait, the types with which a driver creates the object for memory
//!   of the caller, and the [`driver::GuestServices`] that the guest gives the driver for the
//!   ioctls that the guest runs itself.
//! * [`policy`] contains the host policy, the rules of the host for the calls that it forwards. A
//!   [`policy::Policy`] checks the uses that a walk reports and selects the rewrites of the data
//!   that calls return, and a [`policy::UseDenied`] contains why the policy does not allow a use.
//!   The vendor crate of a driver implements the trait on its registry.
//! * [`host`] contains [`host::HostVendor`], the one bound that the host places on the registry of
//!   a vendor: a [`walk::Registry`] with a [`policy::Policy`] that the host can copy into its
//!   threads.
//! * [`walk`] contains the traits with which a vendor crate describes the ioctls of its driver. A
//!   [`walk::Walk`] hands the fields of the argument struct of an ioctl to a [`walk::Visitor`], an
//!   [`walk::Ioctl`] ties an ioctl command to that walk, and a [`walk::Registry`] lists the ioctls
//!   of a driver.
//!
//! The crate `ftlproxy-walk` contains the helpers that the workers build on the walk traits.
//!
//! [`DrmName`] is the name that the DRM core reports for a driver. The guest and the host select
//! the vendor of a device by that name.
//!
//! [`registered_vendors!`] defines the type that chooses the vendor of a device among the vendors
//! that the code wiring them together registers.
//!
//! This crate does not refer to a driver.

#![no_std]
#![forbid(unsafe_code)]

pub mod character;
pub mod driver;
pub mod drm;
pub mod host;
pub mod policy;
#[doc(hidden)]
pub mod registered;
pub mod rewrite;
pub mod walk;

/// The class of the engines that a queue runs on.
///
/// Every vendor maps the classes of its own uAPI onto these, so that the walks, the log and the
/// plans speak one vocabulary. A class that a driver defines and this enum does not list arrives
/// as [`EngineClass::Unknown`] with its number in that uAPI.
///
/// With the `serde` feature, a class is written by its name in snake case, and a class that the
/// enum does not list as an object with its number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum EngineClass {
    /// The render engine.
    Render,
    /// A copy engine.
    Copy,
    /// A video engine, which decodes and encodes video.
    VideoDecode,
    /// A video enhancement engine, which processes video frames, such as by scaling them.
    VideoEnhance,
    /// A compute engine.
    Compute,
    /// The engine that runs the binds of a bind queue.
    VmBind,
    /// A class with this number in the uAPI of a driver, which the walks do not list.
    Unknown(u16),
}

/// The name of the DRM driver of a vendor.
///
/// It is the name that `DRM_IOCTL_VERSION` reports for the driver, which Mesa and the compute
/// runtimes use to choose their backend. The guest and the host select the vendor of a device by
/// it: the identity of the device contains the name, and the code that wires the vendors together
/// compares it with the name of each vendor.
pub trait DrmName {
    /// The name that the DRM core reports for the driver.
    const DRM_NAME: &'static str;
}
