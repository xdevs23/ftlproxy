// SPDX-License-Identifier: GPL-3.0-only

macro_rules! loaded_functions {
    ($(
        $(#[$documentation:meta])*
        $name:ident($arguments:ident) = $symbol:literal:
            unsafe extern $abi:literal fn($($argument:ident: $type:ty),* $(,)?) -> $result:ty;
    )*) => {
        $(
            #[derive(Clone, Copy)]
            pub struct $arguments {
                $(pub $argument: $type,)*
            }
        )*

        pub struct LevelZero {
            _library: libloading::Library,
            $($name: unsafe extern $abi fn($($argument: $type),*) -> $result,)*
        }

        impl LevelZero {
            /// # Errors
            /// The error of libloading.
            ///
            /// # Safety
            /// `path` is the Level Zero loader that the bindings were generated from.
            pub unsafe fn load(
                path: impl AsRef<std::ffi::OsStr>,
            ) -> Result<Self, libloading::Error> {
                // SAFETY: libloading has no safe form of loading a library, which runs its
                // initialization. The caller ensures that the library is the Level Zero loader.
                let library = unsafe { libloading::Library::new(path) }?;
                $(
                    // SAFETY: libloading has no safe form of looking up a function. The type is
                    // the declaration of the function in `ze_api.h`, as bindgen generated it, and
                    // the caller ensures that the loader is of that header. Only the methods of
                    // the table call the function, and the table owns the library.
                    let $name = *unsafe {
                        library.get::<unsafe extern $abi fn($($argument: $type),*) -> $result>(
                            concat!($symbol, "\0").as_bytes(),
                        )
                    }?;
                )*
                Ok(Self {
                    _library: library,
                    $($name,)*
                })
            }

            $(
                $(#[$documentation])*
                /// # Safety
                /// The arguments meet the conditions of `ze_api.h` for the function.
                pub unsafe fn $name(&self, arguments: $arguments) -> $result {
                    let $arguments { $($argument),* } = arguments;
                    // SAFETY: Level Zero has no safe form of this C call. The caller ensures the
                    // conditions of `ze_api.h` on the arguments, and the function is one of the
                    // library that the table owns, which is loaded while `self` exists.
                    unsafe { (self.$name)($($argument),*) }
                }
            )*
        }
    };
}

pub mod ze {
    use zerocopy::{IntoBytes, TryFromBytes};

    include!(concat!(
        env!(
            "FTLPROXY_LEVELZERO_SRC",
            "FTLPROXY_LEVELZERO_SRC must be the output of `nix-build nix -A levelzero-src`; the dev shell sets it"
        ),
        "/levelzero.rs"
    ));

    impl ZeResult {
        #[must_use]
        pub fn known(self) -> Option<ZeKnownResult> {
            ZeKnownResult::try_read_from_bytes(self.0.as_bytes()).ok()
        }
    }
}
