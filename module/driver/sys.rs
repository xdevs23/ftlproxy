// SPDX-License-Identifier: GPL-2.0-only

pub(crate) use kernel::bindings::*;

macro_rules! c_functions {
    ($(
        $(#[$attribute:meta])*
        fn $name:ident($($argument:ident: $type:ty $(=> $untyped:ty)?),* $(,)?)
            $(-> $result:ty $(=> $untyped_result:ty)?)?;
    )*) => {
        mod untyped {
            use super::*;

            unsafe extern "C" {
                $(
                    $(#[$attribute])*
                    pub(super) fn $name($($argument: c_type!($type $(=> $untyped)?)),*)
                        $(-> c_type!($result $(=> $untyped_result)?))?;
                )*
            }
        }

        $(
            /// # Safety
            ///
            /// The arguments meet the conditions of the C function.
            pub(crate) unsafe extern "C" fn $name($($argument: $type),*) $(-> $result)? {
                // SAFETY: Calling C has no safe form. The caller ensures the conditions of the
                // function, and its declaration in `untyped` takes and returns the same values,
                // with each pointer untyped, which has the layout of the typed pointer.
                let result = unsafe { untyped::$name($(c_value!($argument $(=> $untyped)?)),*) };
                c_value!(result $($(=> $untyped_result)?)?)
            }
        )*
    };
}

macro_rules! c_type {
    ($type:ty) => {
        $type
    };
    ($type:ty => $untyped:ty) => {
        $untyped
    };
}

macro_rules! c_value {
    ($value:ident) => {
        $value
    };
    ($value:ident => $untyped:ty) => {
        $value.cast()
    };
}

include!(env!("FTLPROXY_SYS_BINDINGS"));
