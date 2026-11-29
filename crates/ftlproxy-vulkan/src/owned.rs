// SPDX-License-Identifier: GPL-3.0-only

use crate::device::Device;

pub trait Destroyer {
    fn device(&self) -> &Device<'_>;
}

pub trait Destroy<D>: Copy {
    /// # Safety
    ///
    /// The object belongs to the device of `by`, and work of the device does not use it.
    unsafe fn destroy(self, by: &D);
}

#[macro_export]
macro_rules! destroy {
    ($by:ident<$lifetime:lifetime> { $($handle:ty => $($path:ident).+,)* }) => {
        $(impl<$lifetime> $crate::Destroy<$by<$lifetime>> for $handle {
            unsafe fn destroy(self, by: &$by<$lifetime>) {
                // SAFETY: ash declares the functions that destroy objects only as `unsafe fn`. As
                // they require, the caller guarantees that the object belongs to the device of
                // `by` and that work of the device does not use it.
                unsafe { by.$($path).+(self, None) }
            }
        })*
    };
}

pub struct Owned<'d, H, D = Device<'d>>
where
    H: Destroy<D>,
    D: Destroyer,
{
    by: &'d D,
    handle: H,
}

impl<'d, H, D> Owned<'d, H, D>
where
    H: Destroy<D>,
    D: Destroyer,
{
    /// # Safety
    ///
    /// `handle` is an object of the device of `by`, and nothing else destroys it.
    pub unsafe fn new(by: &'d D, handle: H) -> Owned<'d, H, D> {
        Owned { by, handle }
    }

    #[must_use]
    pub fn handle(&self) -> H {
        self.handle
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.by.device().is_busy()
    }
}

impl<H, D> Drop for Owned<'_, H, D>
where
    H: Destroy<D>,
    D: Destroyer,
{
    fn drop(&mut self) {
        if !self.is_busy() {
            // SAFETY: `Destroy::destroy` is an `unsafe fn`. As it requires, the object belongs to
            // the device of `by`, which `Owned::new` requires of its caller, and work of the
            // device does not use it: `Device::run` waits until its work completed before it
            // returns, and a device on which that wait failed, so that work may still run, is
            // busy.
            unsafe { self.handle.destroy(self.by) };
        }
    }
}
