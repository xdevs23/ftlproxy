// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

use serde::{Deserialize, Serialize, Serializer};

use crate::codec::Codec;
use crate::vaapi::Encoding;

const NEVER_OVERWRITE: &str = "-n";

const START: [&str; 5] = ["-nostdin", "-hide_banner", "-v", "error", NEVER_OVERWRITE];

const H264_HEVC_QUANTIZER: u32 = 24;
const VP9_AV1_QUANTIZER_INDEX: u32 = 100;

impl Codec {
    pub(crate) fn ffmpeg_name(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Vp9 => "vp9",
            Codec::Av1 => "av1",
        }
    }

    fn software_decoder(self) -> &'static str {
        match self {
            // The FFmpeg decoder `av1` decodes only through hardware.
            Codec::Av1 => "libdav1d",
            codec => codec.ffmpeg_name(),
        }
    }

    fn vaapi_encoder(self) -> &'static str {
        match self {
            Codec::H264 => "h264_vaapi",
            Codec::Hevc => "hevc_vaapi",
            Codec::Vp9 => "vp9_vaapi",
            Codec::Av1 => "av1_vaapi",
        }
    }

    fn constant_quantizer(self) -> u32 {
        match self {
            Codec::H264 | Codec::Hevc => H264_HEVC_QUANTIZER,
            Codec::Vp9 | Codec::Av1 => VP9_AV1_QUANTIZER_INDEX,
        }
    }
}

impl Encoding {
    fn low_power(self) -> &'static str {
        match self {
            Encoding::LowPower => "1",
            Encoding::Slice => "0",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(from = "String")]
pub(crate) enum StreamCodec {
    Known(Codec),
    Other(String),
}

impl From<String> for StreamCodec {
    fn from(name: String) -> StreamCodec {
        let known = Codec::all().find(|codec| codec.ffmpeg_name() == name);
        known.map_or(StreamCodec::Other(name), StreamCodec::Known)
    }
}

impl Serialize for StreamCodec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            StreamCodec::Known(codec) => serializer.serialize_str(codec.ffmpeg_name()),
            StreamCodec::Other(name) => serializer.serialize_str(name),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(from = "String")]
pub(crate) enum PixelFormat {
    Yuv420p,
    Nv12,
    Other(String),
}

impl PixelFormat {
    fn name(&self) -> &str {
        match self {
            PixelFormat::Yuv420p => "yuv420p",
            PixelFormat::Nv12 => "nv12",
            PixelFormat::Other(name) => name,
        }
    }
}

impl From<String> for PixelFormat {
    fn from(name: String) -> PixelFormat {
        let known = [PixelFormat::Yuv420p, PixelFormat::Nv12];
        let known = known.into_iter().find(|format| format.name() == name);
        known.unwrap_or(PixelFormat::Other(name))
    }
}

impl Serialize for PixelFormat {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

pub(crate) struct FfmpegCommand<'a> {
    pub device: Option<&'a Path>,
    pub input: Input<'a>,
    pub filters: Vec<Filter>,
    pub output: Output<'a>,
}

pub(crate) enum Input<'a> {
    File { path: &'a Path, decode: Decode },
    Images(&'a Path),
}

#[derive(Clone, Copy)]
pub(crate) enum Decode {
    Automatic,
    Software(Codec),
    Hardware(Codec),
}

pub(crate) enum Filter {
    Format(PixelFormat),
    Download,
    Upload,
    Scale { width: u32, height: u32 },
    ScaleVaapi { width: u32, height: u32 },
}

pub(crate) enum Output<'a> {
    FrameHashes(&'a Path),
    RawFrames(&'a Path),
    Encoded {
        codec: Codec,
        encoding: Encoding,
        path: &'a Path,
    },
}

impl FfmpegCommand<'_> {
    pub(crate) fn args(&self) -> Vec<OsString> {
        let mut args = texts(&START);
        if let Some(device) = self.device {
            let mut va = OsString::from("vaapi=va:");
            va.push(device);
            args.extend([OsString::from("-init_hw_device"), va]);
            args.extend(texts(&["-filter_hw_device", "va"]));
        }
        match &self.input {
            Input::File { path, decode } => {
                args.extend(match decode {
                    Decode::Automatic => Vec::new(),
                    Decode::Software(codec) => texts(&["-c:v", codec.software_decoder()]),
                    Decode::Hardware(codec) => texts(&[
                        "-hwaccel",
                        "vaapi",
                        "-hwaccel_device",
                        "va",
                        "-hwaccel_output_format",
                        "vaapi",
                        "-c:v",
                        codec.ffmpeg_name(),
                    ]),
                });
                args.extend([OsString::from("-i"), path.into()]);
            }
            Input::Images(dir) => {
                args.extend(texts(&["-f", "image2", "-pattern_type", "sequence"]));
                args.extend(texts(&["-start_number", "1", "-i"]));
                args.push(image_pattern(dir));
            }
        }
        if !self.filters.is_empty() {
            args.extend([OsString::from("-vf"), graph(&self.filters).into()]);
        }
        match &self.output {
            Output::FrameHashes(path) => {
                args.extend(texts(&["-fps_mode", "passthrough", "-f", "framemd5"]));
                args.push(path.into());
            }
            Output::RawFrames(path) => {
                args.extend(texts(&[
                    "-fps_mode",
                    "passthrough",
                    "-pix_fmt",
                    PixelFormat::Yuv420p.name(),
                    "-f",
                    "rawvideo",
                ]));
                args.push(path.into());
            }
            Output::Encoded {
                codec,
                encoding,
                path,
            } => {
                let quantizer = codec.constant_quantizer().to_string();
                args.extend(texts(&["-c:v", codec.vaapi_encoder()]));
                args.extend(texts(&["-low_power", encoding.low_power()]));
                args.extend(texts(&["-rc_mode", "CQP", "-global_quality", &quantizer]));
                args.push(path.into());
            }
        }
        args
    }
}

fn texts(texts: &[&str]) -> Vec<OsString> {
    texts.iter().copied().map(OsString::from).collect()
}

fn image_pattern(dir: &Path) -> OsString {
    let parts: Vec<&[u8]> = dir
        .as_os_str()
        .as_bytes()
        .split(|byte| *byte == b'%')
        .collect();
    let mut pattern = OsString::from_vec(parts.join(&b"%%"[..]));
    pattern.push("/%08d.png");
    pattern
}

impl Filter {
    fn options(&self) -> (&'static str, Vec<(&'static str, String)>) {
        match self {
            Filter::Format(format) => ("format", vec![("pix_fmts", format.name().to_owned())]),
            Filter::Download => ("hwdownload", Vec::new()),
            Filter::Upload => ("hwupload", Vec::new()),
            Filter::Scale { width, height } => ("scale", size(*width, *height)),
            Filter::ScaleVaapi { width, height } => ("scale_vaapi", size(*width, *height)),
        }
    }
}

fn size(width: u32, height: u32) -> Vec<(&'static str, String)> {
    vec![("w", width.to_string()), ("h", height.to_string())]
}

fn graph(filters: &[Filter]) -> String {
    let filter = |filter: &Filter| {
        let (name, options) = filter.options();
        let options: Vec<String> = options
            .iter()
            .map(|(option, value)| format!("{option}={}", escape(value)))
            .collect();
        match options.as_slice() {
            [] => name.to_owned(),
            options => format!("{name}={}", options.join(":")),
        }
    };
    filters.iter().map(filter).collect::<Vec<_>>().join(",")
}

fn escape(value: &str) -> String {
    let escaped = |text: &str, special: &str| {
        let mut escaped = String::with_capacity(text.len());
        for character in text.chars() {
            if special.contains(character) {
                escaped.push('\\');
            }
            escaped.push(character);
        }
        escaped
    };
    escaped(&escaped(value, "\\':"), "\\'[],;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(command: &FfmpegCommand<'_>) -> String {
        let args = command.args().into_iter().skip(START.len());
        let args: Vec<String> = args.map(|arg| arg.into_string().unwrap()).collect();
        args.join(" ")
    }

    #[test]
    fn a_command_has_the_arguments_of_its_input_filters_and_output() {
        let decode = FfmpegCommand {
            device: Some(Path::new("/dev/dri/renderD128")),
            input: Input::File {
                path: Path::new("/fixtures/hevc.mkv"),
                decode: Decode::Hardware(Codec::Hevc),
            },
            filters: vec![Filter::Download, Filter::Format(PixelFormat::Nv12)],
            output: Output::FrameHashes(Path::new("/out/hevc-hardware.framemd5")),
        };
        assert_eq!(
            args(&decode),
            "-init_hw_device vaapi=va:/dev/dri/renderD128 -filter_hw_device va -hwaccel vaapi \
             -hwaccel_device va -hwaccel_output_format vaapi -c:v hevc -i /fixtures/hevc.mkv \
             -vf hwdownload,format=pix_fmts=nv12 -fps_mode passthrough -f framemd5 \
             /out/hevc-hardware.framemd5"
        );
        let encode = FfmpegCommand {
            device: None,
            input: Input::Images(Path::new("/out/100%/frames")),
            filters: vec![Filter::ScaleVaapi {
                width: 320,
                height: 180,
            }],
            output: Output::Encoded {
                codec: Codec::Av1,
                encoding: Encoding::LowPower,
                path: Path::new("/out/av1.mkv"),
            },
        };
        assert_eq!(
            args(&encode),
            "-f image2 -pattern_type sequence -start_number 1 -i /out/100%%/frames/%08d.png \
             -vf scale_vaapi=w=320:h=180 -c:v av1_vaapi -low_power 1 -rc_mode CQP \
             -global_quality 100 /out/av1.mkv"
        );
        let raw = FfmpegCommand {
            device: None,
            input: Input::File {
                path: Path::new("/fixtures/source.mkv"),
                decode: Decode::Automatic,
            },
            filters: Vec::new(),
            output: Output::RawFrames(Path::new("/out/reference.yuv")),
        };
        assert_eq!(
            args(&raw),
            "-i /fixtures/source.mkv -fps_mode passthrough -pix_fmt yuv420p -f rawvideo \
             /out/reference.yuv"
        );
    }

    #[test]
    fn an_encode_sets_low_power_for_the_low_power_encoding_only() {
        let encode = |encoding| FfmpegCommand {
            device: None,
            input: Input::File {
                path: Path::new("/fixtures/source.mkv"),
                decode: Decode::Automatic,
            },
            filters: Vec::new(),
            output: Output::Encoded {
                codec: Codec::H264,
                encoding,
                path: Path::new("/out/h264.mkv"),
            },
        };
        assert_eq!(
            args(&encode(Encoding::LowPower)),
            "-i /fixtures/source.mkv -c:v h264_vaapi -low_power 1 -rc_mode CQP \
             -global_quality 24 /out/h264.mkv"
        );
        assert_eq!(
            args(&encode(Encoding::Slice)),
            "-i /fixtures/source.mkv -c:v h264_vaapi -low_power 0 -rc_mode CQP \
             -global_quality 24 /out/h264.mkv"
        );
    }

    #[test]
    fn a_value_in_a_filter_graph_is_escaped_twice() {
        assert_eq!(escape("yuv420p"), "yuv420p");
        assert_eq!(escape("a:b,c"), "a\\\\:b\\,c");
        assert_eq!(escape("it's"), "it\\\\\\'s");
    }

    #[test]
    fn a_name_of_ffmpeg_is_a_known_codec_or_pixel_format_or_another() {
        assert_eq!(
            StreamCodec::from("hevc".to_owned()),
            StreamCodec::Known(Codec::Hevc)
        );
        assert_eq!(
            StreamCodec::from("ffv1".to_owned()),
            StreamCodec::Other("ffv1".to_owned())
        );
        assert_eq!(PixelFormat::from("nv12".to_owned()), PixelFormat::Nv12);
        assert_eq!(
            PixelFormat::from("gray".to_owned()),
            PixelFormat::Other("gray".to_owned())
        );
    }
}
