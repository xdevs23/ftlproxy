// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::path::Path;
use std::{fmt, io};

use super::check::{DocumentError, Stream};
use super::device::DeviceFailure;
use super::drm::DrmFailure;
use super::kmsg::KmsgError;
use crate::{Field, FillError, IdentityField, Pattern};

#[derive(Debug)]
pub(super) enum StepFailure<'r> {
    Fill(FillError),
    HoldOpen { path: &'r Path, error: io::Error },
    EmptyCommand,
    JsonFileBeforeCommand(&'r Path),
    CommandStart { program: &'r str, error: io::Error },
    Drm(DrmFailure),
    Device(DeviceFailure),
    Check(CheckFailure<'r>),
}

impl fmt::Display for StepFailure<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StepFailure::Fill(error) => error.fmt(f),
            StepFailure::HoldOpen { path, .. } => write!(f, "{} does not open", path.display()),
            StepFailure::EmptyCommand => f.write_str("the command is empty"),
            StepFailure::JsonFileBeforeCommand(path) => {
                write!(f, "{} exists before the command runs", path.display())
            }
            StepFailure::CommandStart { program, .. } => write!(f, "{program} does not start"),
            StepFailure::Drm(failure) => failure.fmt(f),
            StepFailure::Device(failure) => failure.fmt(f),
            StepFailure::Check(failure) => failure.fmt(f),
        }
    }
}

impl Error for StepFailure<'_> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            StepFailure::HoldOpen { error, .. } | StepFailure::CommandStart { error, .. } => {
                Some(error)
            }
            StepFailure::Fill(error) => error.source(),
            StepFailure::Drm(failure) => failure.source(),
            StepFailure::Device(failure) => failure.source(),
            StepFailure::Check(failure) => failure.source(),
            StepFailure::EmptyCommand | StepFailure::JsonFileBeforeCommand(_) => None,
        }
    }
}

impl From<DrmFailure> for StepFailure<'_> {
    fn from(failure: DrmFailure) -> Self {
        StepFailure::Drm(failure)
    }
}

impl From<DeviceFailure> for StepFailure<'_> {
    fn from(failure: DeviceFailure) -> Self {
        StepFailure::Device(failure)
    }
}

#[derive(Debug)]
pub enum CheckFailure<'r> {
    Status {
        status: Option<i32>,
        expected: i32,
    },
    NoMatch {
        stream: Stream,
        pattern: &'r Pattern,
    },
    Shown {
        shown_in: ShownIn<'r>,
        field: IdentityField,
        shown: String,
        expected: Field<'r>,
    },
    NoIdentity {
        field: IdentityField,
    },
    Document(DocumentError),
    Pointer {
        pointer: &'r str,
        actual: Option<serde_json::Value>,
        expected: Expected<'r>,
    },
    NoFile {
        path: String,
        pointer: &'r str,
    },
    KernelLog(KmsgError),
    Absent(&'r Path),
    Present(&'r Path),
}

#[derive(Clone, Copy, Debug)]
pub enum ShownIn<'r> {
    Stream(Stream),
    Pointer(&'r str),
    KernelLog,
}

#[derive(Debug)]
pub enum Expected<'r> {
    Value(&'r serde_json::Value),
    Match(&'r Pattern),
    Field {
        field: IdentityField,
        value: Field<'r>,
    },
    Path,
}

impl fmt::Display for CheckFailure<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckFailure::Status { status, expected } => {
                write!(f, "exit status {status:?}, expected {expected}")
            }
            CheckFailure::NoMatch { stream, pattern } => {
                write!(f, "the {stream} does not match {pattern}")
            }
            CheckFailure::Shown {
                shown_in,
                field,
                shown,
                expected,
            } => write!(
                f,
                "the {shown_in} shows {field} {shown:?}, expected {expected}"
            ),
            CheckFailure::NoIdentity { field } => write!(
                f,
                "the plan does not contain an identity to check {field} against. Run the plan in \
                 the harness with an executor, which adds the identity of the device of the \
                 executor to the plan"
            ),
            CheckFailure::Document(error) => error.fmt(f),
            CheckFailure::Pointer {
                pointer,
                actual: Some(actual),
                expected,
            } => write!(f, "{pointer} is {actual}, expected {expected}"),
            CheckFailure::Pointer {
                pointer,
                actual: None,
                expected,
            } => write!(f, "{pointer} is absent, expected {expected}"),
            CheckFailure::NoFile { path, pointer } => {
                write!(f, "{path} at {pointer} does not exist")
            }
            CheckFailure::KernelLog(error) => error.fmt(f),
            CheckFailure::Absent(path) => write!(f, "{} does not exist", path.display()),
            CheckFailure::Present(path) => write!(f, "{} exists", path.display()),
        }
    }
}

impl Error for CheckFailure<'_> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            CheckFailure::Document(error) => error.source(),
            CheckFailure::KernelLog(error) => error.source(),
            CheckFailure::Status { .. }
            | CheckFailure::NoMatch { .. }
            | CheckFailure::Shown { .. }
            | CheckFailure::NoIdentity { .. }
            | CheckFailure::Pointer { .. }
            | CheckFailure::NoFile { .. }
            | CheckFailure::Absent(_)
            | CheckFailure::Present(_) => None,
        }
    }
}

impl fmt::Display for ShownIn<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ShownIn::Stream(stream) => stream.fmt(f),
            ShownIn::Pointer(pointer) => f.write_str(pointer),
            ShownIn::KernelLog => f.write_str("kernel log"),
        }
    }
}

impl fmt::Display for Expected<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Expected::Value(value) => value.fmt(f),
            Expected::Match(pattern) => write!(f, "a string that matches {pattern}"),
            Expected::Field { field, value } => write!(f, "{field} {value}"),
            Expected::Path => f.write_str("a path"),
        }
    }
}
