// SPDX-License-Identifier: GPL-3.0-only

// The values and declarations copied from libva link to the lines of libva 2.24.1, the version of
// nixpkgs, and were checked against those lines on 2026-10-29.

use std::collections::BTreeSet;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::fmt;
use std::fs::OpenOptions;
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::ptr;

use libloading::Library;
use serde::Serialize;

use crate::codec::Codec;
use crate::error::as_text;

const LIBVA: &str = "libva.so.2";
const LIBVA_DRM: &str = "libva-drm.so.2";

/// `VA_STATUS_SUCCESS` of `va.h`, <https://github.com/intel/libva/blob/2.24.1/va/va.h#L264>.
const SUCCESS: VaStatus = 0;
/// `VA_STATUS_ERROR_UNSUPPORTED_PROFILE` of `va.h`,
/// <https://github.com/intel/libva/blob/2.24.1/va/va.h#L276>.
const UNSUPPORTED_PROFILE: VaStatus = 0x0c;

/// `VADisplay`, <https://github.com/intel/libva/blob/2.24.1/va/va.h#L260>.
type VaDisplay = *mut c_void;
/// `VAStatus`, <https://github.com/intel/libva/blob/2.24.1/va/va.h#L262>.
type VaStatus = c_int;
/// `VAMessageCallback`, <https://github.com/intel/libva/blob/2.24.1/va/va.h#L430>, which may be
/// null.
type VaMessageCallback = Option<unsafe extern "C" fn(*mut c_void, *const c_char)>;
const NO_INFO_MESSAGES_ON_STANDARD_OUTPUT: VaMessageCallback = None;

/// A VA-API profile, by its value in `VAProfile` of `va.h`,
/// <https://github.com/intel/libva/blob/2.24.1/va/va.h#L502-L547>.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) enum Profile {
    #[serde(rename = "VAProfileNone")]
    None,
    #[serde(rename = "VAProfileH264High")]
    H264High,
    #[serde(rename = "VAProfileHEVCMain")]
    HevcMain,
    #[serde(rename = "VAProfileVP9Profile0")]
    Vp9Profile0,
    #[serde(rename = "VAProfileAV1Profile0")]
    Av1Profile0,
    #[serde(rename = "other")]
    Other(c_int),
}

impl Profile {
    fn of(value: c_int) -> Profile {
        match value {
            -1 => Profile::None,
            7 => Profile::H264High,
            17 => Profile::HevcMain,
            19 => Profile::Vp9Profile0,
            32 => Profile::Av1Profile0,
            other => Profile::Other(other),
        }
    }

    fn of_codec(codec: Codec) -> Profile {
        match codec {
            Codec::H264 => Profile::H264High,
            Codec::Hevc => Profile::HevcMain,
            Codec::Vp9 => Profile::Vp9Profile0,
            Codec::Av1 => Profile::Av1Profile0,
        }
    }
}

/// A VA-API entrypoint, by its value in `VAEntrypoint` of `va.h`,
/// <https://github.com/intel/libva/blob/2.24.1/va/va.h#L552-L616>.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) enum Entrypoint {
    #[serde(rename = "VAEntrypointVLD")]
    Decode,
    #[serde(rename = "VAEntrypointEncSlice")]
    EncodeSlice,
    #[serde(rename = "VAEntrypointEncSliceLP")]
    EncodeSliceLowPower,
    #[serde(rename = "VAEntrypointVideoProc")]
    VideoProcessing,
    #[serde(rename = "other")]
    Other(c_int),
}

impl Entrypoint {
    fn of(value: c_int) -> Entrypoint {
        match value {
            1 => Entrypoint::Decode,
            6 => Entrypoint::EncodeSlice,
            8 => Entrypoint::EncodeSliceLowPower,
            10 => Entrypoint::VideoProcessing,
            other => Entrypoint::Other(other),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Encoding {
    LowPower,
    Slice,
}

impl Encoding {
    const PREFERRED: [Encoding; 2] = [Encoding::LowPower, Encoding::Slice];

    fn entrypoint(self) -> Entrypoint {
        match self {
            Encoding::LowPower => Entrypoint::EncodeSliceLowPower,
            Encoding::Slice => Entrypoint::EncodeSlice,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct Advertised {
    pub profile: Profile,
    pub entrypoint: Entrypoint,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Capabilities {
    pub driver: Option<String>,
    pub advertised: BTreeSet<Advertised>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Missing {
    pub profile: Profile,
    pub entrypoints: Vec<Entrypoint>,
}

impl Capabilities {
    pub(crate) fn of(device: &Path) -> Result<Capabilities, VaError> {
        let node = OpenOptions::new().read(true).write(true).open(device);
        let node = node.map_err(|source| VaError::Open { source })?;
        let libva = Libva::load().map_err(|source| VaError::Load { source })?;
        let display = libva.open_display(node.as_raw_fd())?;
        let advertised = display.advertised()?;
        Ok(Capabilities {
            driver: display.vendor(),
            advertised,
        })
    }

    fn advertises(&self, profile: Profile, entrypoint: Entrypoint) -> bool {
        self.advertised.contains(&Advertised {
            profile,
            entrypoint,
        })
    }

    fn requires(&self, profile: Profile, entrypoint: Entrypoint) -> Result<(), Missing> {
        if self.advertises(profile, entrypoint) {
            Ok(())
        } else {
            Err(Missing {
                profile,
                entrypoints: vec![entrypoint],
            })
        }
    }

    pub(crate) fn decodes(&self, codec: Codec) -> Result<(), Missing> {
        self.requires(Profile::of_codec(codec), Entrypoint::Decode)
    }

    pub(crate) fn encodes(&self, codec: Codec) -> Result<Encoding, Missing> {
        let profile = Profile::of_codec(codec);
        let advertised = |encoding: &Encoding| self.advertises(profile, encoding.entrypoint());
        Encoding::PREFERRED
            .into_iter()
            .find(advertised)
            .ok_or_else(|| Missing {
                profile,
                entrypoints: Encoding::PREFERRED.map(Encoding::entrypoint).to_vec(),
            })
    }

    pub(crate) fn processes(&self) -> Result<(), Missing> {
        self.requires(Profile::None, Entrypoint::VideoProcessing)
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum VaError {
    Open {
        #[serde(serialize_with = "as_text")]
        source: io::Error,
    },
    Load {
        #[serde(serialize_with = "as_text")]
        source: libloading::Error,
    },
    NoDisplay,
    Call {
        function: &'static str,
        status: VaStatus,
    },
    Count {
        function: &'static str,
        count: c_int,
    },
}

impl fmt::Display for VaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VaError::Open { source } => write!(f, "opening the render node failed: {source}"),
            VaError::Load { source } => write!(f, "loading libva failed: {source}"),
            VaError::NoDisplay => f.write_str("libva did not return a display"),
            VaError::Call { function, status } => {
                write!(f, "{function} returned the status {status:#x}")
            }
            VaError::Count { function, count } => {
                write!(f, "{function} returned the count {count}")
            }
        }
    }
}

impl std::error::Error for VaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            VaError::Open { source } => Some(source),
            VaError::Load { source } => Some(source),
            VaError::NoDisplay | VaError::Call { .. } | VaError::Count { .. } => None,
        }
    }
}

fn check(function: &'static str, status: VaStatus) -> Result<(), VaError> {
    if status == SUCCESS {
        Ok(())
    } else {
        Err(VaError::Call { function, status })
    }
}

/// <https://github.com/intel/libva/blob/2.24.1/va/va.h#L442-L488>,
/// <https://github.com/intel/libva/blob/2.24.1/va/va.h#L1524-L1561> and
/// <https://github.com/intel/libva/blob/2.24.1/va/va_drm.h#L52-L53>.
struct Libva {
    get_display_drm: unsafe extern "C" fn(c_int) -> VaDisplay,
    set_info_callback:
        unsafe extern "C" fn(VaDisplay, VaMessageCallback, *mut c_void) -> VaMessageCallback,
    initialize: unsafe extern "C" fn(VaDisplay, *mut c_int, *mut c_int) -> VaStatus,
    terminate: unsafe extern "C" fn(VaDisplay) -> VaStatus,
    query_vendor_string: unsafe extern "C" fn(VaDisplay) -> *const c_char,
    max_num_profiles: unsafe extern "C" fn(VaDisplay) -> c_int,
    max_num_entrypoints: unsafe extern "C" fn(VaDisplay) -> c_int,
    query_config_profiles: unsafe extern "C" fn(VaDisplay, *mut c_int, *mut c_int) -> VaStatus,
    query_config_entrypoints:
        unsafe extern "C" fn(VaDisplay, c_int, *mut c_int, *mut c_int) -> VaStatus,
    _libraries: [Library; 2],
}

/// # Safety
///
/// `F` must be the type of the function `name`, and the function must not be called after
/// `library` is unloaded.
unsafe fn function<F: Copy>(library: &Library, name: &CStr) -> Result<F, libloading::Error> {
    // SAFETY: the caller ensures that `F` is the type of the function and that the function is
    // called only while the library is loaded.
    unsafe { library.get::<F>(name.to_bytes_with_nul()) }.map(|symbol| *symbol)
}

impl Libva {
    fn load() -> Result<Libva, libloading::Error> {
        // SAFETY: libloading does not have a safe form of loading a library, since the library
        // runs its initializers. Those of libva only set up its own state.
        let va = unsafe { Library::new(LIBVA)? };
        // SAFETY: as for libva, whose display for DRM devices this library adds.
        let drm = unsafe { Library::new(LIBVA_DRM)? };
        Ok(Libva {
            // SAFETY: the type is the declaration in `va_drm.h` of libva 2, and the value owns the
            // library.
            get_display_drm: unsafe { function(&drm, c"vaGetDisplayDRM") }?,
            // SAFETY: the type is the declaration in `va.h` of libva 2, and the value owns the
            // library.
            set_info_callback: unsafe { function(&va, c"vaSetInfoCallback") }?,
            // SAFETY: as for `vaSetInfoCallback`.
            initialize: unsafe { function(&va, c"vaInitialize") }?,
            // SAFETY: as for `vaSetInfoCallback`.
            terminate: unsafe { function(&va, c"vaTerminate") }?,
            // SAFETY: as for `vaSetInfoCallback`.
            query_vendor_string: unsafe { function(&va, c"vaQueryVendorString") }?,
            // SAFETY: as for `vaSetInfoCallback`.
            max_num_profiles: unsafe { function(&va, c"vaMaxNumProfiles") }?,
            // SAFETY: as for `vaSetInfoCallback`.
            max_num_entrypoints: unsafe { function(&va, c"vaMaxNumEntrypoints") }?,
            // SAFETY: as for `vaSetInfoCallback`.
            query_config_profiles: unsafe { function(&va, c"vaQueryConfigProfiles") }?,
            // SAFETY: as for `vaSetInfoCallback`.
            query_config_entrypoints: unsafe { function(&va, c"vaQueryConfigEntrypoints") }?,
            _libraries: [va, drm],
        })
    }

    fn open_display(&self, fd: c_int) -> Result<InitializedDisplay<'_>, VaError> {
        // SAFETY: `va_drm.h` requires an open file descriptor of a DRM device, which the caller
        // leaves open until the display ends.
        let display = unsafe { (self.get_display_drm)(fd) };
        if display.is_null() {
            return Err(VaError::NoDisplay);
        }
        // SAFETY: libva returned the display, and a null callback turns the messages off.
        let _previous = unsafe {
            (self.set_info_callback)(
                display,
                NO_INFO_MESSAGES_ON_STANDARD_OUTPUT,
                ptr::null_mut(),
            )
        };
        let (mut major, mut minor) = (0, 0);
        // SAFETY: libva returned the display, and both versions are valid for writes.
        let status = unsafe { (self.initialize)(display, &raw mut major, &raw mut minor) };
        check("vaInitialize", status)?;
        Ok(InitializedDisplay {
            libva: self,
            display,
        })
    }
}

struct InitializedDisplay<'a> {
    libva: &'a Libva,
    display: VaDisplay,
}

impl InitializedDisplay<'_> {
    fn vendor(&self) -> Option<String> {
        // SAFETY: the display is initialized.
        let vendor = unsafe { (self.libva.query_vendor_string)(self.display) };
        // SAFETY: libva returns null or a C string that lives until the display ends.
        let vendor = (!vendor.is_null()).then(|| unsafe { CStr::from_ptr(vendor) });
        vendor
            .and_then(|vendor| vendor.to_str().ok())
            .map(str::to_owned)
    }

    fn advertised(&self) -> Result<BTreeSet<Advertised>, VaError> {
        let display = self.display;
        // SAFETY: the display is initialized.
        let room = unsafe { (self.libva.max_num_profiles)(display) };
        let profiles = list("vaQueryConfigProfiles", room, |profiles, count| {
            // SAFETY: the display is initialized, and `list` passes room for `room` profiles,
            // which `vaMaxNumProfiles` returned, and a count that is valid for writes.
            unsafe { (self.libva.query_config_profiles)(display, profiles, count) }
        })?;
        // SAFETY: the display is initialized.
        let room = unsafe { (self.libva.max_num_entrypoints)(display) };
        let mut advertised = BTreeSet::new();
        for profile in profiles {
            let entrypoints = list("vaQueryConfigEntrypoints", room, |entrypoints, count| {
                // SAFETY: the display is initialized, and `list` passes room for `room`
                // entrypoints, which `vaMaxNumEntrypoints` returned, and a count that is valid
                // for writes.
                unsafe {
                    (self.libva.query_config_entrypoints)(display, profile, entrypoints, count)
                }
            });
            let entrypoints = match entrypoints {
                Err(VaError::Call {
                    status: UNSUPPORTED_PROFILE,
                    ..
                }) => continue,
                entrypoints => entrypoints?,
            };
            advertised.extend(entrypoints.into_iter().map(|entrypoint| Advertised {
                profile: Profile::of(profile),
                entrypoint: Entrypoint::of(entrypoint),
            }));
        }
        Ok(advertised)
    }
}

impl Drop for InitializedDisplay<'_> {
    fn drop(&mut self) {
        // SAFETY: the display is initialized, and the display is not used after this call.
        let _status = unsafe { (self.libva.terminate)(self.display) };
    }
}

fn list(
    function: &'static str,
    room: c_int,
    query: impl FnOnce(*mut c_int, *mut c_int) -> VaStatus,
) -> Result<Vec<c_int>, VaError> {
    let count_error = |count| VaError::Count { function, count };
    let length = usize::try_from(room).map_err(|_| count_error(room))?;
    let mut values = vec![0; length];
    let mut count = 0;
    check(function, query(values.as_mut_ptr(), &raw mut count))?;
    let written = usize::try_from(count)
        .ok()
        .filter(|written| *written <= length);
    values.truncate(written.ok_or_else(|| count_error(count))?);
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn advertised(profile: Profile, entrypoint: Entrypoint) -> Advertised {
        Advertised {
            profile,
            entrypoint,
        }
    }

    #[test]
    fn the_values_of_libva_are_the_profiles_and_entrypoints_of_va_h() {
        assert_eq!(Profile::of(-1), Profile::None);
        assert_eq!(Profile::of(7), Profile::H264High);
        assert_eq!(Profile::of(32), Profile::Av1Profile0);
        assert_eq!(Profile::of(5), Profile::Other(5));
        assert_eq!(Entrypoint::of(1), Entrypoint::Decode);
        assert_eq!(Entrypoint::of(8), Entrypoint::EncodeSliceLowPower);
        assert_eq!(Entrypoint::of(10), Entrypoint::VideoProcessing);
        assert_eq!(Entrypoint::of(11), Entrypoint::Other(11));
    }

    #[test]
    fn a_path_runs_only_where_the_driver_advertises_its_profile_and_entrypoint() {
        let capabilities = Capabilities {
            driver: None,
            advertised: BTreeSet::from([
                advertised(Profile::H264High, Entrypoint::Decode),
                advertised(Profile::None, Entrypoint::VideoProcessing),
            ]),
        };
        assert_eq!(capabilities.decodes(Codec::H264), Ok(()));
        assert_eq!(capabilities.processes(), Ok(()));
        assert_eq!(
            capabilities.decodes(Codec::Av1),
            Err(Missing {
                profile: Profile::Av1Profile0,
                entrypoints: vec![Entrypoint::Decode],
            })
        );
    }

    #[test]
    fn an_encode_uses_low_power_where_advertised_and_the_slice_entrypoint_otherwise() {
        let capabilities = Capabilities {
            driver: None,
            advertised: BTreeSet::from([
                advertised(Profile::H264High, Entrypoint::EncodeSlice),
                advertised(Profile::H264High, Entrypoint::EncodeSliceLowPower),
                advertised(Profile::HevcMain, Entrypoint::EncodeSlice),
                advertised(Profile::Vp9Profile0, Entrypoint::EncodeSliceLowPower),
            ]),
        };
        assert_eq!(
            capabilities.encodes(Codec::H264),
            Ok(Encoding::LowPower),
            "both advertised"
        );
        assert_eq!(
            capabilities.encodes(Codec::Hevc),
            Ok(Encoding::Slice),
            "only the slice entrypoint advertised"
        );
        assert_eq!(
            capabilities.encodes(Codec::Vp9),
            Ok(Encoding::LowPower),
            "only low power advertised"
        );
    }

    #[test]
    fn an_encode_lacks_both_entrypoints_where_the_driver_advertises_neither() {
        let capabilities = Capabilities {
            driver: None,
            advertised: BTreeSet::from([
                advertised(Profile::Av1Profile0, Entrypoint::Decode),
                advertised(Profile::HevcMain, Entrypoint::EncodeSlice),
            ]),
        };
        assert_eq!(
            capabilities.encodes(Codec::Av1),
            Err(Missing {
                profile: Profile::Av1Profile0,
                entrypoints: vec![Entrypoint::EncodeSliceLowPower, Entrypoint::EncodeSlice],
            }),
            "an entrypoint of another profile does not count"
        );
    }

    #[test]
    fn a_listing_has_the_values_that_libva_counted() {
        let listed = list("f", 3, |values, count| {
            // SAFETY: `list` passes room for three values.
            unsafe { values.write(7) };
            // SAFETY: the second of the three values is in the room that `list` passes.
            let second = unsafe { values.add(1) };
            // SAFETY: `second` points into the room for three values.
            unsafe { second.write(17) };
            // SAFETY: `list` passes a count that is valid for writes.
            unsafe { count.write(2) };
            SUCCESS
        });
        assert_eq!(listed.unwrap(), [7, 17]);
        let beyond = list("f", 1, |_, count| {
            // SAFETY: `list` passes a count that is valid for writes.
            unsafe { count.write(2) };
            SUCCESS
        });
        assert!(matches!(beyond, Err(VaError::Count { count: 2, .. })));
        assert!(matches!(
            list("f", -1, |_, _| SUCCESS),
            Err(VaError::Count { .. })
        ));
        assert!(matches!(
            list("f", 1, |_, _| UNSUPPORTED_PROFILE),
            Err(VaError::Call { .. })
        ));
    }
}
