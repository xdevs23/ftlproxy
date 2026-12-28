// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The character devices that a vendor presents besides the DRM device of a GPU.
//!
//! A driver whose userspace opens device files other than the DRM device lists them as
//! [`CharacterDevices`]. The guest presents each of them, and every file that a guest process opens
//! on one is a session on the matching file of the host, whose ioctls cross through the registry of
//! the device. [`VendorFile`] is the registry of one such host file of a vendor: of its render node
//! or of one of its character devices.

use core::convert::Infallible;
use core::ffi::CStr;
use core::fmt::Debug;

use ftlproxy_uapi::{ioc_nr, ioc_size};
use ftlproxy_wire::session::ObjectId;
use ftlproxy_wire::{Errno, SessionFile};

use crate::driver::{Create, Driver, DriverState, GuestServices, Rewrite};
use crate::walk::{ArgumentSize, Completion, Ioctl, Operation, Registry, Visitor};

/// The node of a character device in the guest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CharacterNode {
    /// The name of the node under `/dev`, which the minor follows for a node at
    /// [`Minor::OfHostFile`].
    pub name: &'static CStr,
    /// The major number, which the userspace of the vendor expects.
    pub major: u32,
    /// The minor number.
    pub minor: Minor,
    /// The permission bits of the node, which the userspace of the vendor expects.
    pub mode: u16,
    /// What a mapping of a file of the device maps.
    pub maps: Memory,
}

/// The memory that a mapping of a file of a character device maps, which decides how the CPU of
/// the guest caches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Memory {
    /// None: the files of the device do not map.
    Nothing,
    /// System memory, which the CPU may cache and combine writes to.
    System,
    /// Memory of the device, such as its registers, which the CPU accesses uncached and in the
    /// order of the program.
    Device,
}

/// The minor number of the node of a character device in the guest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Minor {
    /// The minor that the userspace of the vendor expects whatever the host.
    Fixed(u32),
    /// The minor of the host file of the device, which the userspace of the vendor learns from the
    /// host.
    OfHostFile,
}

/// A character device of a vendor, with the registry `R` of its ioctls.
#[derive(Clone, Copy, Debug)]
pub struct CharacterDevice<R> {
    /// The node of the device in the guest.
    pub node: CharacterNode,
    /// The ioctls that cross to the host file of the device.
    pub registry: R,
}

/// The character devices of a vendor.
pub trait CharacterDevices {
    /// The registry of the ioctls of a character device of the vendor.
    type Registry: Registry + Driver + Copy + Debug + 'static;

    /// The character devices, at the index that [`SessionFile::Character`] gives.
    const CHARACTER_DEVICES: &'static [CharacterDevice<Self::Registry>];
}

/// The registry of the ioctls of one host file of a vendor, which finds the registries of the other
/// files of that vendor.
///
/// The provided methods are those of a vendor whose only file is its render node.
pub trait FileRegistry: Registry + Sized {
    /// The registry of the file `file` of the vendor, if the vendor has that file.
    #[must_use]
    fn on(self, file: SessionFile) -> Option<Self> {
        matches!(file, SessionFile::Render).then_some(self)
    }

    /// The host file whose ioctls this registry serves.
    fn file(&self) -> SessionFile {
        SessionFile::Render
    }

    /// What a mapping of the host file that [`FileRegistry::file`] gives maps.
    fn maps(&self) -> Memory {
        Memory::Nothing
    }

    /// The indices that [`SessionFile::Character`] gives the host files of the character devices
    /// of the vendor.
    fn character_indices(self) -> impl Iterator<Item = u8>
    where
        Self: Copy,
    {
        (0..=u8::MAX).map_while(move |index| self.on(SessionFile::Character(index)).map(|_| index))
    }
}

/// The registry of the character devices of a vendor that has none.
#[derive(Clone, Copy, Debug)]
pub enum NoCharacterDevices {}

impl Registry for NoCharacterDevices {
    fn ioctl<V: Visitor>(&self, _: u32) -> Option<Ioctl<V>> {
        match *self {}
    }
}

impl Driver for NoCharacterDevices {
    fn commands(&self) -> &'static [Option<ftlproxy_uapi::Ioctl>] {
        match *self {}
    }

    fn forwards(&self, _: u32) -> bool {
        match *self {}
    }

    fn local(&self, _: u32, _: &mut [u8], _: &mut dyn GuestServices) -> Option<Result<(), Errno>> {
        match *self {}
    }

    fn rewrite(&self, _: Operation) -> Option<&'static Rewrite> {
        match *self {}
    }

    fn create_memory_object(
        &self,
        _: u64,
        _: &mut DriverState,
        _: &mut Create<'_>,
    ) -> Result<ObjectId, Errno> {
        match *self {}
    }
}

/// The registry of one host file of the vendor `V`: of its render node, or of one of its character
/// devices.
#[derive(Clone, Copy, Debug)]
pub struct VendorFile<V: CharacterDevices> {
    vendor: V,
    file: OnFile<V::Registry>,
}

#[derive(Clone, Copy, Debug)]
enum OnFile<R> {
    Render,
    Character { index: u8, registry: R },
}

impl<V: CharacterDevices> VendorFile<V> {
    /// The render node of `vendor`.
    pub const fn render(vendor: V) -> Self {
        VendorFile {
            vendor,
            file: OnFile::Render,
        }
    }

    /// The node of the character device of the vendor whose host file [`SessionFile::Character`]
    /// gives the index `index`, if the vendor has that device.
    pub fn character_node(index: u8) -> Option<CharacterNode> {
        (V::CHARACTER_DEVICES.get(usize::from(index))).map(|device| device.node)
    }
}

impl<V: Registry + CharacterDevices> FileRegistry for VendorFile<V> {
    fn on(self, file: SessionFile) -> Option<Self> {
        let file = match file {
            SessionFile::Render => OnFile::Render,
            SessionFile::Character(index) => OnFile::Character {
                index,
                registry: V::CHARACTER_DEVICES.get(usize::from(index))?.registry,
            },
        };
        Some(VendorFile {
            vendor: self.vendor,
            file,
        })
    }

    fn file(&self) -> SessionFile {
        match self.file {
            OnFile::Render => SessionFile::Render,
            OnFile::Character { index, .. } => SessionFile::Character(index),
        }
    }

    fn maps(&self) -> Memory {
        match self.file {
            OnFile::Render => Memory::Nothing,
            OnFile::Character { index, .. } => {
                Self::character_node(index).map_or(Memory::Nothing, |node| node.maps)
            }
        }
    }
}

impl<V: Registry + CharacterDevices> Registry for VendorFile<V> {
    fn ioctl<W: Visitor>(&self, nr: u32) -> Option<Ioctl<W>> {
        match self.file {
            OnFile::Render => self.vendor.ioctl(nr),
            OnFile::Character { registry, .. } => registry.ioctl(nr),
        }
    }

    fn operation(&self, nr: u32, args: &[u8]) -> Option<Operation> {
        match self.file {
            OnFile::Render => self.vendor.operation(nr, args),
            OnFile::Character { registry, .. } => registry.operation(nr, args),
        }
    }

    fn selector(&self, nr: u32, args: &[u8]) -> Option<u32> {
        match self.file {
            OnFile::Render => self.vendor.selector(nr, args),
            OnFile::Character { registry, .. } => registry.selector(nr, args),
        }
    }

    fn argument_size(&self, nr: u32) -> Option<ArgumentSize> {
        match self.file {
            OnFile::Render => self.vendor.argument_size(nr),
            OnFile::Character { registry, .. } => registry.argument_size(nr),
        }
    }

    fn file_vm(&self) -> Option<Completion> {
        match self.file {
            OnFile::Render => self.vendor.file_vm(),
            OnFile::Character { registry, .. } => registry.file_vm(),
        }
    }
}

impl<V: Driver + CharacterDevices> Driver for VendorFile<V> {
    fn commands(&self) -> &'static [Option<ftlproxy_uapi::Ioctl>] {
        match self.file {
            OnFile::Render => self.vendor.commands(),
            OnFile::Character { registry, .. } => registry.commands(),
        }
    }

    fn forwards(&self, nr: u32) -> bool {
        match self.file {
            OnFile::Render => self.vendor.forwards(nr),
            OnFile::Character { registry, .. } => registry.forwards(nr),
        }
    }

    fn local(
        &self,
        nr: u32,
        args: &mut [u8],
        guest: &mut dyn GuestServices,
    ) -> Option<Result<(), Errno>> {
        match self.file {
            OnFile::Render => self.vendor.local(nr, args, guest),
            OnFile::Character { registry, .. } => registry.local(nr, args, guest),
        }
    }

    fn rewrite(&self, operation: Operation) -> Option<&'static Rewrite> {
        match self.file {
            OnFile::Render => self.vendor.rewrite(operation),
            OnFile::Character { registry, .. } => registry.rewrite(operation),
        }
    }

    fn create_memory_object(
        &self,
        size: u64,
        state: &mut DriverState,
        create: &mut Create<'_>,
    ) -> Result<ObjectId, Errno> {
        match self.file {
            OnFile::Render => self.vendor.create_memory_object(size, state, create),
            OnFile::Character { registry, .. } => {
                registry.create_memory_object(size, state, create)
            }
        }
    }
}

/// The number of the ioctl of `registry` that the command `cmd` of a call on the file of a character
/// device calls, if `registry` has an ioctl of that number whose command for the length that `cmd`
/// encodes is `cmd`.
#[must_use]
pub fn called_ioctl<R: Registry>(registry: &R, cmd: u32) -> Option<u32> {
    let nr = ioc_nr(cmd);
    let ioctl = registry.ioctl::<Infallible>(nr)?;
    (ioctl.command(ioc_size(cmd)))
        .is_ok_and(|accepted| accepted == cmd)
        .then_some(nr)
}

#[cfg(test)]
mod tests;
