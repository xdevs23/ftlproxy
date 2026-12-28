// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::ffi::NulError;
use std::path::PathBuf;
use std::{fmt, io};

use crate::arguments::ArgumentError;
use crate::levelzero::LevelZeroError;

#[derive(Debug)]
pub(crate) enum GenerateError {
    Arguments(ArgumentError),
    NotUtf8Path(PathBuf),
    CreateDirectory {
        path: PathBuf,
        source: io::Error,
    },
    RemoveDirectory {
        path: PathBuf,
        source: io::Error,
    },
    WriteFile {
        path: PathBuf,
        source: io::Error,
    },
    ReadFile {
        path: PathBuf,
        source: io::Error,
    },
    Selection {
        path: PathBuf,
        source: toml::de::Error,
    },
    LayoutSelection {
        path: PathBuf,
        source: toml::de::Error,
    },
    HeaderNotFound {
        header: String,
        directories: Vec<PathBuf>,
    },
    Bindgen {
        header: String,
        source: bindgen::BindgenError,
    },
    Syntax {
        file: String,
        source: syn::Error,
    },
    NoCommands {
        header: String,
        prefix: String,
    },
    MissingConstant(&'static str),
    CommandNumber {
        command: String,
        value: i64,
    },
    CommandName {
        command: String,
        source: NulError,
    },
    LevelZero(LevelZeroError),
}

impl From<ArgumentError> for GenerateError {
    fn from(error: ArgumentError) -> Self {
        Self::Arguments(error)
    }
}

impl From<LevelZeroError> for GenerateError {
    fn from(error: LevelZeroError) -> Self {
        Self::LevelZero(error)
    }
}

impl fmt::Display for GenerateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Arguments(_) => write!(f, "the command line is invalid"),
            Self::NotUtf8Path(path) => write!(f, "{} is not valid UTF-8", path.display()),
            Self::CreateDirectory { path, .. } => {
                write!(f, "cannot create the directory {}", path.display())
            }
            Self::RemoveDirectory { path, .. } => {
                write!(f, "cannot remove the directory {}", path.display())
            }
            Self::WriteFile { path, .. } => write!(f, "cannot write {}", path.display()),
            Self::ReadFile { path, .. } => write!(f, "cannot read {}", path.display()),
            Self::Selection { path, .. } => write!(
                f,
                "{} does not list the functions and the enums of the Level Zero bindings",
                path.display()
            ),
            Self::LayoutSelection { path, .. } => write!(
                f,
                "{} does not select the headers, the layouts and the constants to generate",
                path.display()
            ),
            Self::HeaderNotFound {
                header,
                directories,
            } => write!(
                f,
                "none of the include directories {directories:?} has the header {header}"
            ),
            Self::Bindgen { header, .. } => write!(f, "bindgen cannot generate {header}"),
            Self::Syntax { file, .. } => {
                write!(
                    f,
                    "cannot process the Rust that bindgen generated for {file}"
                )
            }
            Self::NoCommands { header, prefix } => {
                write!(f, "{header} defines no {prefix}* command")
            }
            Self::MissingConstant(name) => {
                write!(f, "drm/drm.h does not define the u32 constant {name}")
            }
            Self::CommandNumber { command, value } => {
                write!(
                    f,
                    "the command {command:?} has value {value:#x}, outside the driver ioctl range"
                )
            }
            Self::CommandName { command, .. } => {
                write!(f, "the command {command:?} has a NUL byte in its name")
            }
            Self::LevelZero(_) => write!(
                f,
                "the declarations of level_zero/ze_api.h do not become the table of its functions"
            ),
        }
    }
}

impl Error for GenerateError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Arguments(source) => Some(source),
            Self::CreateDirectory { source, .. }
            | Self::RemoveDirectory { source, .. }
            | Self::WriteFile { source, .. }
            | Self::ReadFile { source, .. } => Some(source),
            Self::Selection { source, .. } | Self::LayoutSelection { source, .. } => Some(source),
            Self::Bindgen { source, .. } => Some(source),
            Self::Syntax { source, .. } => Some(source),
            Self::CommandName { source, .. } => Some(source),
            Self::LevelZero(source) => Some(source),
            Self::NotUtf8Path(_)
            | Self::HeaderNotFound { .. }
            | Self::NoCommands { .. }
            | Self::MissingConstant(_)
            | Self::CommandNumber { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_with_a_cause_exposes_it_as_its_source() {
        let error = GenerateError::from(ArgumentError::Missing("include directory"));
        let source = error.source().expect("the argument error is the cause");
        assert!(
            source
                .to_string()
                .starts_with("the include directory is missing")
        );

        let error = GenerateError::WriteFile {
            path: PathBuf::from("out/xe.rs"),
            source: io::Error::from(io::ErrorKind::PermissionDenied),
        };
        let source = error.source().expect("the I/O error is the cause");
        assert!(source.downcast_ref::<io::Error>().is_some());
    }

    #[test]
    fn an_error_without_a_cause_has_no_source() {
        let error = GenerateError::NoCommands {
            header: "drm/xe_drm.h".to_owned(),
            prefix: "DRM_IOCTL_XE_".to_owned(),
        };
        assert!(error.source().is_none());
        assert_eq!(
            error.to_string(),
            "drm/xe_drm.h defines no DRM_IOCTL_XE_* command"
        );
    }
}
