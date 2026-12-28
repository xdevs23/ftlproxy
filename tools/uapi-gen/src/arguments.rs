// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use crate::search::HeaderSearch;

pub(crate) const DRM_IOCTL_PREFIX: &str = "DRM_IOCTL_";
pub(crate) const DRM_FILE: &str = "drm.rs";
pub(crate) const LINUX_FILE: &str = "linux.rs";
const NEUTRAL_FILES: [&str; 2] = [DRM_FILE, LINUX_FILE];

const USAGE: &str = "usage: ftlproxy-uapi-gen <output directory> uapi <include directory> \
                     [--vendor <module> <header> <ioctl prefix> \
                     [--include <directory>]... [--define <macro>]...]... \
                     [--layouts <root directory> <selection file>]...\n       \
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
        layouts: Vec<LayoutsInput>,
        files: OutputFiles,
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
            Some("uapi") => {
                let include = next("include directory")?.into();
                parse_uapi(include, args)?
            }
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

fn parse_uapi(
    include: PathBuf,
    mut args: impl Iterator<Item = OsString>,
) -> Result<Sources, ArgumentError> {
    let mut files = OutputFiles::default();
    let mut vendors: Vec<Vendor> = Vec::new();
    let mut layouts = Vec::new();
    let mut after_vendor = false;
    while let Some(flag) = args.next() {
        let mut value = |what| args.next().ok_or(ArgumentError::Missing(what));
        let mut text = |what| value(what)?.into_string().map_err(ArgumentError::NotUtf8);
        let vendor_search = vendors
            .last_mut()
            .filter(|_| after_vendor)
            .map(|vendor| &mut vendor.search);
        match (flag.to_str(), vendor_search) {
            (Some("--include"), Some(search)) => {
                search.directories.push(value("include directory")?.into());
            }
            (Some("--define"), Some(search)) => search.defines.push(text("macro")?),
            (Some("--vendor"), _) => {
                let vendor = Vendor::new(
                    HeaderSearch::in_directory(include.clone()),
                    text("vendor module")?,
                    text("vendor header")?,
                    text("vendor ioctl prefix")?,
                )?;
                files.claim(vendor.layouts_file())?;
                files.claim(vendor.ioctls_file())?;
                vendors.push(vendor);
                after_vendor = true;
            }
            (Some("--layouts"), _) => {
                layouts.push(LayoutsInput {
                    root: value("root directory")?.into(),
                    selection: value("selection file")?.into(),
                });
                after_vendor = false;
            }
            _ => return Err(ArgumentError::Unexpected(flag)),
        }
    }
    Ok(Sources::Uapi {
        include,
        vendors,
        layouts,
        files,
    })
}

/// The files that the generated parts of a run write, of which each part writes its own.
#[derive(Debug)]
pub(crate) struct OutputFiles(BTreeSet<String>);

impl Default for OutputFiles {
    fn default() -> Self {
        Self(NEUTRAL_FILES.map(str::to_owned).into())
    }
}

impl OutputFiles {
    pub(crate) fn claim(&mut self, file: String) -> Result<(), ArgumentError> {
        if self.0.insert(file.clone()) {
            Ok(())
        } else {
            Err(ArgumentError::SameFile(file))
        }
    }
}

/// A selection file of the layouts to generate from the headers under a root directory.
pub(crate) struct LayoutsInput {
    pub(crate) root: PathBuf,
    pub(crate) selection: PathBuf,
}

pub(crate) struct Vendor {
    search: HeaderSearch,
    module: String,
    header: String,
    ioctl_prefix: String,
}

impl Vendor {
    fn new(
        search: HeaderSearch,
        module: String,
        header: String,
        ioctl_prefix: String,
    ) -> Result<Self, ArgumentError> {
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
            search,
            module,
            header,
            ioctl_prefix,
        })
    }

    /// The Linux uAPI headers, then the include directories of the vendor.
    pub(crate) fn search(&self) -> &HeaderSearch {
        &self.search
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
    use std::path::Path;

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
    fn a_vendor_searches_the_uapi_headers_first_and_then_its_own_include_directories() {
        let vendors = vendors(&[
            "--vendor",
            "alpha",
            "alpha_ioctl.h",
            "DRM_IOCTL_ALPHA_",
            "--define",
            "ALPHA_LINUX",
            "--include",
            "vendor/inc",
            "--vendor",
            "beta",
            "drm/beta_drm.h",
            "DRM_IOCTL_BETA_",
        ])
        .unwrap();
        let searches: Vec<_> = vendors.iter().map(Vendor::search).collect();
        assert_eq!(
            searches,
            [
                &HeaderSearch {
                    directories: vec!["include".into(), "vendor/inc".into()],
                    defines: vec!["ALPHA_LINUX".to_owned()],
                },
                &HeaderSearch::in_directory("include".into()),
            ]
        );
    }

    #[test]
    fn an_include_directory_outside_a_vendor_is_refused() {
        for args in [
            &["--include", "inc"][..],
            &["--vendor", "xe", "drm/xe_drm.h", "DRM_IOCTL_XE_"]
                .into_iter()
                .chain(["--layouts", "root", "sel.toml", "--define", "X"])
                .collect::<Vec<_>>(),
        ] {
            assert!(matches!(vendors(args), Err(ArgumentError::Unexpected(_))));
        }
    }

    #[test]
    fn a_run_reads_its_layouts_in_order() {
        let arguments = parse(&[
            "out",
            "uapi",
            "include",
            "--layouts",
            "root",
            "first.toml",
            "--layouts",
            "root",
            "second.toml",
        ])
        .unwrap();
        let Sources::Uapi { layouts, .. } = arguments.sources else {
            panic!("a uAPI run expected");
        };
        let selections: Vec<_> = layouts.iter().map(|input| &input.selection).collect();
        assert_eq!(
            selections,
            [&PathBuf::from("first.toml"), &PathBuf::from("second.toml")]
        );
        assert!(layouts.iter().all(|input| input.root == Path::new("root")));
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
