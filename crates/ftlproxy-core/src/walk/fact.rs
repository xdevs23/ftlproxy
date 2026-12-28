// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

/// A value about a buffer object. The callee writes the value into a field. The value is valid only
/// for the open DRM file on which the call ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectFact {
    /// The offset at which `mmap` on the DRM file maps the object.
    MmapOffset,
    /// The size of the object in bytes.
    Size,
}

/// A value about the device of the call that the callee writes into a field, which the guest has
/// for its own device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceFact {
    /// The index of the primary node of the DRM device, the `N` of `/dev/dri/cardN`.
    PrimaryIndex,
}

/// The object about which the callee writes a fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FactObject {
    /// The object that the call creates.
    New,
    /// The object that the call refers to with this handle.
    Handle(u32),
}
