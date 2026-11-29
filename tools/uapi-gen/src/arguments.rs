// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

pub(crate) const DRM_IOCTL_PREFIX: &str = "DRM_IOCTL_";
pub(crate) const DRM_FILE: &str = "drm.rs";
pub(crate) const LINUX_FILE: &str = "linux.rs";
const NEUTRAL_FILES: [&str; 2] = [DRM_FILE, LINUX_FILE];

const USAGE: &str = "usage: ftlproxy-uapi-gen <output directory> uapi <include directory> \
                     [--vendor <module> <header> <ioctl prefix>]...\n       \
                     ftlproxy-uapi-gen <output directory> levelzero <include directory> \
                     <selection file>";

pub(crate) struct Arguments {
    pub(crate) out: PathBuf,
    pub(crate) sources: Sources,
}

pub(crate) enum Sources {
    Uapi {
        include: PathBuf,
        vendors: Vec<Vendor>,
    },
    LevelZero {
        include: PathBuf,
        selection: PathBuf,
    },
}

impl Arguments {
    pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, ArgumentError> {
        let mut args = args.into_iter();
        let mut next = |what| args.next().ok_or(ArgumentError::Missing(what));
        let out = next("output directory")?.into();
        let kind = next("kind of sources")?;
        let sources = match kind.to_str() {
            Some("uapi") => Sources::Uapi {
                include: next("include directory")?.into(),
                vendors: parse_vendors(args)?,
            },
            Some("levelzero") => {
                let sources = Sources::LevelZero {
                    include: next("include directory")?.into(),
                    selection: next("selection file")?.into(),
                };
                if let Some(argument) = args.next() {
                    return Err(ArgumentError::Unexpected(argument));
                }
                sources
            }
            _ => return Err(ArgumentError::Unexpected(kind)),
        };
        Ok(Self { out, sources })
    }
}

fn parse_vendors(mut args: impl Iterator<Item = OsString>) -> Result<Vec<Vendor>, ArgumentError> {
    let mut files: BTreeSet<String> = NEUTRAL_FILES.map(str::to_owned).into();
    let mut vendors = Vec::new();
    while let Some(flag) = args.next() {
        if flag != "--vendor" {
            return Err(ArgumentError::Unexpected(flag));
        }
        let mut value = |what| {
            let value = args.next().ok_or(ArgumentError::Missing(what))?;
            value.into_string().map_err(ArgumentError::NotUtf8)
        };
        let vendor = Vendor::new(
            value("vendor module")?,
            value("vendor header")?,
            value("vendor ioctl prefix")?,
        )?;
        for file in [vendor.layouts_file(), vendor.ioctls_file()] {
            if !files.insert(file.clone()) {
                return Err(ArgumentError::SameFile(file));
            }
        }
        vendors.push(vendor);
    }
    Ok(vendors)
}

pub(crate) struct Vendor {
    module: String,
    header: String,
    ioctl_prefix: String,
}

impl Vendor {
    fn new(module: String, header: String, ioctl_prefix: String) -> Result<Self, ArgumentError> {
        let is_name = module.starts_with(|first: char| first.is_ascii_lowercase())
            && module
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if !is_name {
            return Err(ArgumentError::Module(module));
        }
        if ioctl_prefix
            .strip_prefix(DRM_IOCTL_PREFIX)
            .is_none_or(str::is_empty)
        {
            return Err(ArgumentError::IoctlPrefix(ioctl_prefix));
        }
        Ok(Self {
            module,
            header,
            ioctl_prefix,
        })
    }

    pub(crate) fn module(&self) -> &str {
        &self.module
    }

    pub(crate) fn header(&self) -> &str {
        &self.header
    }

    pub(crate) fn ioctl_prefix(&self) -> &str {
        &self.ioctl_prefix
    }

    pub(crate) fn layouts_file(&self) -> String {
        format!("{}.rs", self.module)
    }

    pub(crate) fn ioctls_file(&self) -> String {
        format!("{}_ioctls.rs", self.module)
    }

    pub(crate) fn ioctl_table_name(&self) -> String {
        format!("{}_IOCTLS", self.module.to_ascii_uppercase())
    }
}

#[derive(Debug)]
pub(crate) enum ArgumentError {
    Missing(&'static str),
    Unexpected(OsString),
    NotUtf8(OsString),
    Module(String),
    IoctlPrefix(String),
    SameFile(String),
}

impl fmt::Display for ArgumentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(what) => write!(f, "the {what} is missing\n{USAGE}"),
            Self::Unexpected(argument) => {
                write!(f, "unexpected argument {}\n{USAGE}", argument.display())
            }
            Self::NotUtf8(argument) => write!(f, "{} is not valid UTF-8", argument.display()),
            Self::Module(name) => write!(
                f,
                "the module {name:?} must start with a lowercase letter and contain only \
                 lowercase letters, digits and underscores"
            ),
            Self::IoctlPrefix(prefix) => write!(
                f,
                "the ioctl prefix {prefix:?} must start with {DRM_IOCTL_PREFIX} and continue \
                 with the name of the vendor"
            ),
            Self::SameFile(file) => write!(f, "more than one module writes {file}"),
        }
    }
}

impl Error for ArgumentError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Arguments, ArgumentError> {
        Arguments::parse(args.iter().map(OsString::from))
    }

    fn vendors(vendor_arguments: &[&str]) -> Result<Vec<Vendor>, ArgumentError> {
        let args = ["out", "uapi", "include"].iter().chain(vendor_arguments);
        match Arguments::parse(args.map(OsString::from))?.sources {
            Sources::Uapi { vendors, .. } => Ok(vendors),
            Sources::LevelZero { .. } => panic!("a uAPI run expected"),
        }
    }

    const XE: [&str; 4] = ["--vendor", "xe", "drm/xe_drm.h", "DRM_IOCTL_XE_"];

    #[test]
    fn a_vendor_names_its_files_and_its_table_after_its_module() {
        let vendors = vendors(&XE).unwrap();
        let [vendor] = vendors.as_slice() else {
            panic!("one vendor expected");
        };
        assert_eq!(vendor.layouts_file(), "xe.rs");
        assert_eq!(vendor.ioctls_file(), "xe_ioctls.rs");
        assert_eq!(vendor.ioctl_table_name(), "XE_IOCTLS");
    }

    #[test]
    fn a_run_without_a_vendor_generates_the_neutral_files_only() {
        assert!(vendors(&[]).unwrap().is_empty());
    }

    #[test]
    fn a_level_zero_run_reads_an_include_directory_and_a_selection_file() {
        let arguments = parse(&["out", "levelzero", "ze", "bindings.toml"]).unwrap();
        assert_eq!(arguments.out, PathBuf::from("out"));
        let Sources::LevelZero { include, selection } = arguments.sources else {
            panic!("a Level Zero run expected");
        };
        assert_eq!(include, PathBuf::from("ze"));
        assert_eq!(selection, PathBuf::from("bindings.toml"));

        let missing = parse(&["out", "levelzero", "ze"]);
        assert!(matches!(missing, Err(ArgumentError::Missing(_))));
        let more = parse(&["out", "levelzero", "ze", "bindings.toml", XE[0]]);
        assert!(matches!(more, Err(ArgumentError::Unexpected(_))));
    }

    #[test]
    fn two_vendors_can_be_generated_in_one_run() {
        let vendors = vendors(&[
            XE[0],
            XE[1],
            XE[2],
            XE[3],
            "--vendor",
            "msm",
            "drm/msm_drm.h",
            "DRM_IOCTL_MSM_",
        ])
        .unwrap();
        assert_eq!(vendors.len(), 2);
    }

    #[test]
    fn a_module_that_is_no_lowercase_name_is_refused() {
        for module in ["", "Xe", "1xe", "x-e"] {
            let result = vendors(&["--vendor", module, "h", "DRM_IOCTL_XE_"]);
            assert!(matches!(result, Err(ArgumentError::Module(_))), "{module}");
        }
    }

    #[test]
    fn an_ioctl_prefix_must_continue_after_the_drm_prefix() {
        for prefix in ["XE_", "DRM_IOCTL_", ""] {
            let result = vendors(&["--vendor", "xe", "h", prefix]);
            assert!(
                matches!(result, Err(ArgumentError::IoctlPrefix(_))),
                "{prefix}"
            );
        }
    }

    #[test]
    fn two_modules_cannot_write_one_file() {
        let result = vendors(&[XE[0], XE[1], XE[2], XE[3], XE[0], XE[1], "h", XE[3]]);
        assert!(matches!(result, Err(ArgumentError::SameFile(_))));
        let neutral = vendors(&["--vendor", "drm", "h", "DRM_IOCTL_X_"]);
        assert!(matches!(neutral, Err(ArgumentError::SameFile(_))));
    }

    #[test]
    fn a_missing_value_or_an_unknown_flag_is_refused() {
        assert!(matches!(parse(&[]), Err(ArgumentError::Missing(_))));
        assert!(matches!(
            parse(&["out", "uapi"]),
            Err(ArgumentError::Missing(_))
        ));
        assert!(matches!(
            vendors(&["--vendor", "xe"]),
            Err(ArgumentError::Missing(_))
        ));
        assert!(matches!(
            vendors(&["--other"]),
            Err(ArgumentError::Unexpected(_))
        ));
        assert!(matches!(
            parse(&["out", "other", "i"]),
            Err(ArgumentError::Unexpected(_))
        ));
    }
}
