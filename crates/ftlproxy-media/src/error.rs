// SPDX-License-Identifier: GPL-3.0-only

use std::fmt::{self, Display};
use std::io;
use std::num::TryFromIntError;
use std::path::PathBuf;

use serde::{Serialize, Serializer};

use crate::codec::Codec;
use crate::compare::CompareError;
use crate::probe::ProbeError;
use crate::program::{Program, RunError};
use crate::vaapi::VaError;

#[derive(Debug, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub(crate) enum Error {
    ReadDevice {
        path: PathBuf,
        #[serde(serialize_with = "as_text")]
        source: io::Error,
    },
    NotRenderNode {
        path: PathBuf,
    },
    ListCapabilities {
        cause: VaError,
    },
    ReadFixtures {
        path: PathBuf,
        #[serde(serialize_with = "as_text")]
        source: io::Error,
    },
    ParseFixtures {
        path: PathBuf,
        #[serde(serialize_with = "as_text")]
        source: serde_json::Error,
    },
    MissingFixture {
        codec: Codec,
    },
    CreateOutput {
        path: PathBuf,
        #[serde(serialize_with = "as_text")]
        source: io::Error,
    },
    RunProgram {
        program: Program,
        cause: RunError,
    },
    ProbeStream {
        path: PathBuf,
        cause: ProbeError,
    },
    ReadFrames {
        path: PathBuf,
        #[serde(serialize_with = "as_text")]
        source: io::Error,
    },
    CompareFrames {
        video: PathBuf,
        cause: CompareError,
    },
    ReadHashes {
        path: PathBuf,
        #[serde(serialize_with = "as_text")]
        source: io::Error,
    },
    ReadDecoder,
    CountFrames {
        #[serde(serialize_with = "as_text")]
        source: TryFromIntError,
    },
}

pub(crate) fn as_text<S: Serializer>(
    value: &impl Display,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

impl Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::ReadDevice { path, source }
            | Error::ReadFixtures { path, source }
            | Error::ReadFrames { path, source }
            | Error::ReadHashes { path, source } => {
                write!(f, "reading {} failed: {source}", path.display())
            }
            Error::NotRenderNode { path } => {
                write!(f, "{} is not the path of a render node", path.display())
            }
            Error::ListCapabilities { cause } => {
                write!(f, "asking libva what the driver advertises failed: {cause}")
            }
            Error::ParseFixtures { path, source } => {
                write!(
                    f,
                    "{} is not a manifest of fixtures: {source}",
                    path.display()
                )
            }
            Error::MissingFixture { codec } => {
                write!(f, "the manifest of the fixtures does not list {codec:?}")
            }
            Error::CreateOutput { path, source } => {
                write!(f, "creating {} failed: {source}", path.display())
            }
            Error::RunProgram { program, cause } => {
                write!(f, "running {} failed: {cause}", program.name())
            }
            Error::ProbeStream { path, cause } => {
                write!(f, "probing {} failed: {cause}", path.display())
            }
            Error::CompareFrames { video, cause } => {
                write!(
                    f,
                    "comparing the frames of {} failed: {cause}",
                    video.display()
                )
            }
            Error::ReadDecoder => f.write_str("mpv did not write the decoder that it used"),
            Error::CountFrames { source } => write!(f, "counting frames failed: {source}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::ReadDevice { source, .. }
            | Error::ReadFixtures { source, .. }
            | Error::CreateOutput { source, .. }
            | Error::ReadFrames { source, .. }
            | Error::ReadHashes { source, .. } => Some(source),
            Error::ParseFixtures { source, .. } => Some(source),
            Error::ListCapabilities { cause } => Some(cause),
            Error::RunProgram { cause, .. } => Some(cause),
            Error::ProbeStream { cause, .. } => Some(cause),
            Error::CompareFrames { cause, .. } => Some(cause),
            Error::CountFrames { source } => Some(source),
            Error::NotRenderNode { .. } | Error::MissingFixture { .. } | Error::ReadDecoder => None,
        }
    }
}
