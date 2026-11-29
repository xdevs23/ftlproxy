// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::num::ParseIntError;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Error, as_text};
use crate::ffmpeg::{PixelFormat, StreamCodec};
use crate::program::Program;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Shape {
    pub width: u32,
    pub height: u32,
    pub frames: u32,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Metadata {
    pub codec: StreamCodec,
    pub profile: Option<String>,
    pub pixel_format: PixelFormat,
    #[serde(flatten)]
    pub shape: Shape,
}

#[derive(Deserialize)]
struct Streams {
    streams: Vec<Stream>,
}

#[derive(Deserialize)]
struct Stream {
    codec_name: StreamCodec,
    profile: Option<String>,
    width: u32,
    height: u32,
    pix_fmt: PixelFormat,
    nb_read_frames: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ProbeError {
    Output {
        #[serde(serialize_with = "as_text")]
        source: serde_json::Error,
    },
    NoVideo,
    FrameCount {
        #[serde(serialize_with = "as_text")]
        source: ParseIntError,
    },
}

impl Metadata {
    pub(crate) fn of(path: &Path, log: &Path) -> Result<Metadata, Error> {
        let entries = "stream=codec_name,profile,width,height,pix_fmt,nb_read_frames";
        let args = ["-v", "error", "-count_frames", "-select_streams", "v:0"];
        let args = args
            .into_iter()
            .chain(["-show_entries", entries, "-of", "json"]);
        let args = args.map(Path::new).chain([path]);
        let ran = Program::Ffprobe.run(args, log)?;
        Metadata::read(&ran.stdout).map_err(|cause| Error::ProbeStream {
            path: path.to_owned(),
            cause,
        })
    }

    fn read(json: &[u8]) -> Result<Metadata, ProbeError> {
        let streams = serde_json::from_slice(json).map_err(|source| ProbeError::Output { source });
        let Streams { streams } = streams?;
        let stream = streams.into_iter().next().ok_or(ProbeError::NoVideo)?;
        let frames = stream.nb_read_frames.parse();
        Ok(Metadata {
            codec: stream.codec_name,
            profile: stream.profile,
            pixel_format: stream.pix_fmt,
            shape: Shape {
                width: stream.width,
                height: stream.height,
                frames: frames.map_err(|source| ProbeError::FrameCount { source })?,
            },
        })
    }
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProbeError::Output { source } => {
                write!(f, "the output of ffprobe is not as expected: {source}")
            }
            ProbeError::NoVideo => f.write_str("ffprobe did not find a video stream"),
            ProbeError::FrameCount { source } => {
                write!(f, "a frame count is not a number: {source}")
            }
        }
    }
}

impl std::error::Error for ProbeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ProbeError::Output { source } => Some(source),
            ProbeError::FrameCount { source } => Some(source),
            ProbeError::NoVideo => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Codec;

    #[test]
    fn metadata_has_the_frames_that_ffprobe_counted() {
        let json = br#"{"programs": [], "streams": [{"codec_name": "hevc", "profile": "Main",
            "width": 640, "height": 360, "pix_fmt": "yuv420p", "nb_read_frames": "30"}]}"#;
        let metadata = Metadata::read(json).unwrap();
        assert_eq!(metadata.codec, StreamCodec::Known(Codec::Hevc));
        assert_eq!(metadata.pixel_format, PixelFormat::Yuv420p);
        let shape = Shape {
            width: 640,
            height: 360,
            frames: 30,
        };
        assert_eq!(metadata.shape, shape);
        let none = Metadata::read(br#"{"streams": []}"#);
        assert!(matches!(none, Err(ProbeError::NoVideo)));
    }
}
