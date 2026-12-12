// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

#[doc(hidden)]
pub use ftlproxy_uapi::Ioctl;
#[doc(hidden)]
pub use ftlproxy_wire::Errno;
#[doc(hidden)]
pub use ftlproxy_wire::session::ObjectId;

/// Defines the type that chooses a registered vendor and passes every call to it.
///
/// `registered_vendors!(pub Vendor(Registered) { Name(Type), .. })` defines the private enum
/// `Registered` with one variant for each vendor, and `Vendor`, which wraps it. `Vendor` chooses a
/// vendor by the name of its DRM driver and implements [`walk::Registry`] and [`driver::Driver`]
/// by passing each call to the chosen vendor. The registry type of each vendor in the list must be
/// [`Copy`], [`Default`] and [`Debug`](core::fmt::Debug), and implement [`DrmName`],
/// [`walk::Registry`] and [`driver::Driver`]. The list may be empty, and then no name chooses a
/// vendor.
///
/// [`DrmName`]: crate::DrmName
/// [`driver::Driver`]: crate::driver::Driver
/// [`walk::Registry`]: crate::walk::Registry
#[macro_export]
macro_rules! registered_vendors {
    ($visibility:vis $chosen:ident($registered:ident) { $($name:ident($vendor:ty)),* $(,)? }) => {
        #[derive(Clone, Copy, Debug)]
        enum $registered {
            $($name($vendor),)*
        }

        /// The vendor of a device: the registry of its driver.
        #[derive(Clone, Copy, Debug)]
        $visibility struct $chosen($registered);

        impl $chosen {
            /// The vendor whose DRM driver has the name `name`, as `DRM_IOCTL_VERSION` reports it.
            #[must_use]
            $visibility fn from_drm_name(name: &[u8]) -> Option<$chosen> {
                $chosen::listed().find(|vendor| vendor.drm_name().as_bytes() == name)
            }

            /// The name of the DRM driver of the vendor.
            #[must_use]
            $visibility const fn drm_name(&self) -> &'static str {
                match self.0 {
                    $($registered::$name(_) => <$vendor as $crate::DrmName>::DRM_NAME,)*
                }
            }

            fn listed() -> impl Iterator<Item = $chosen> {
                [$($chosen($registered::$name(<$vendor>::default()))),*].into_iter()
            }
        }

        impl $crate::walk::Registry for $chosen {
            fn ioctl<V: $crate::walk::Visitor>(&self, nr: u32) -> Option<$crate::walk::Ioctl<V>> {
                match (self.0, nr) {
                    $(($registered::$name(vendor), nr) => $crate::walk::Registry::ioctl(&vendor, nr),)*
                }
            }

            fn operation(&self, nr: u32, args: &[u8]) -> Option<$crate::walk::Operation> {
                match (self.0, nr, args) {
                    $(
                        ($registered::$name(vendor), nr, args) => {
                            $crate::walk::Registry::operation(&vendor, nr, args)
                        }
                    )*
                }
            }

            fn selector(&self, nr: u32, args: &[u8]) -> Option<u32> {
                match (self.0, nr, args) {
                    $(
                        ($registered::$name(vendor), nr, args) => {
                            $crate::walk::Registry::selector(&vendor, nr, args)
                        }
                    )*
                }
            }

            fn file_vm(&self) -> Option<$crate::walk::Completion> {
                match self.0 {
                    $($registered::$name(vendor) => $crate::walk::Registry::file_vm(&vendor),)*
                }
            }
        }

        impl $crate::driver::Driver for $chosen {
            fn commands(&self) -> &'static [Option<$crate::registered::Ioctl>] {
                match self.0 {
                    $($registered::$name(vendor) => $crate::driver::Driver::commands(&vendor),)*
                }
            }

            fn forwards(&self, nr: u32) -> bool {
                match (self.0, nr) {
                    $(($registered::$name(vendor), nr) => $crate::driver::Driver::forwards(&vendor, nr),)*
                }
            }

            fn local(
                &self,
                nr: u32,
                args: &mut [u8],
                guest: &mut dyn $crate::driver::GuestServices,
            ) -> Option<Result<(), $crate::registered::Errno>> {
                match (self.0, nr, args, guest) {
                    $(
                        ($registered::$name(vendor), nr, args, guest) => {
                            $crate::driver::Driver::local(&vendor, nr, args, guest)
                        }
                    )*
                }
            }

            fn rewrite(
                &self,
                operation: $crate::walk::Operation,
            ) -> Option<&'static $crate::driver::Rewrite> {
                match (self.0, operation) {
                    $(
                        ($registered::$name(vendor), operation) => {
                            $crate::driver::Driver::rewrite(&vendor, operation)
                        }
                    )*
                }
            }

            fn create_memory_object(
                &self,
                size: u64,
                state: &mut $crate::driver::DriverState,
                create: &mut $crate::driver::Create<'_>,
            ) -> Result<$crate::registered::ObjectId, $crate::registered::Errno> {
                match (self.0, size, state, create) {
                    $(
                        ($registered::$name(vendor), size, state, create) => {
                            $crate::driver::Driver::create_memory_object(&vendor, size, state, create)
                        }
                    )*
                }
            }
        }
    };
}

#[cfg(test)]
mod tests;
