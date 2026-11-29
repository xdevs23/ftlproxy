// SPDX-License-Identifier: GPL-3.0-only

use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::num::ParseIntError;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{error, fmt};

use png::{BitDepth, ColorType, Decoder, DecodingError};
use rustix::process::Signal;
use serde::{Deserialize, Serialize};

use crate::process::{EndError, Process};
use crate::scene::{Pixel, Rgb, Size, State};

const GRIM: &str = "grim";

const WF_RECORDER: &str = "wf-recorder";
const OVERWRITE_OUTPUT: &str = "-y";
// wf-recorder ends only after the next frame, and the output does not change after the last input,
// so it records frames without changes too.
const RECORD_EVERY_FRAME: &str = "-D";

const FFPROBE: &str = "ffprobe";

const RECORDING: &str = "session.webm";

const RECORDER_LOG: &str = "wf-recorder.log";

const FFPROBE_LOG: &str = "ffprobe.log";

const ENCODER_GOT_FIRST_FRAME_MESSAGE: &str = "Output #0, ";

const LISTED_MISMATCHES: usize = 8;

pub(crate) struct Screenshot {
    path: PathBuf,
    size: Size,
    pixels: Vec<Rgb>,
}

impl Screenshot {
    pub(crate) fn take(
        socket: &Path,
        path: &Path,
        log: PathBuf,
    ) -> Result<Screenshot, CaptureError> {
        let mut grim = Process::spawn(
            GRIM,
            log,
            Command::new(GRIM)
                .arg(path)
                .env("WAYLAND_DISPLAY", socket)
                .stdin(Stdio::null())
                .stdout(Stdio::null()),
        )
        .map_err(|source| CaptureError::Spawn {
            program: GRIM,
            source,
        })?;
        grim.end().map_err(CaptureError::End)?;
        Screenshot::read(path)
    }

    fn read(path: &Path) -> Result<Screenshot, CaptureError> {
        let read = |source| CaptureError::Read {
            path: path.to_owned(),
            source,
        };
        let file = File::open(path).map_err(|error| read(error.into()))?;
        let mut reader = Decoder::new(BufReader::new(file))
            .read_info()
            .map_err(read)?;
        let (color, depth) = (reader.info().color_type, reader.info().bit_depth);
        if (color, depth) != (ColorType::Rgb, BitDepth::Eight) {
            return Err(CaptureError::Format {
                path: path.to_owned(),
                color,
                depth,
            });
        }
        let length = (reader.output_buffer_size())
            .ok_or(DecodingError::LimitsExceeded)
            .map_err(read)?;
        let mut samples = vec![0; length];
        let frame = reader.next_frame(&mut samples).map_err(read)?;
        let (pixels, _) = samples[..frame.buffer_size()].as_chunks::<3>();
        Ok(Screenshot {
            path: path.to_owned(),
            size: Size {
                width: frame.width,
                height: frame.height,
            },
            pixels: pixels.iter().map(|&pixel| Rgb(pixel)).collect(),
        })
    }

    pub(crate) fn compare(&self, state: &State, window: Size) -> Result<Comparison, CaptureError> {
        if self.size != window {
            return Err(CaptureError::Size {
                path: self.path.clone(),
                shown: self.size,
                window,
            });
        }
        let places =
            (0..window.height).flat_map(|y| (0..window.width).map(move |x| Pixel { x, y }));
        let mut comparison = Comparison::default();
        for (at, &captured) in places.zip(&self.pixels) {
            let expected = state.color_at(at);
            let arrived_unchanged = captured == expected;
            if !arrived_unchanged {
                comparison.mismatched += 1;
                if comparison.first_mismatches.len() < LISTED_MISMATCHES {
                    comparison.first_mismatches.push(Sample {
                        at,
                        expected,
                        captured,
                    });
                }
            }
        }
        Ok(comparison)
    }
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct Comparison {
    pub mismatched: usize,
    pub first_mismatches: Vec<Sample>,
}

impl Comparison {
    pub(crate) fn matched(&self) -> bool {
        self.mismatched == 0
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Sample {
    pub at: Pixel,
    pub expected: Rgb,
    pub captured: Rgb,
}

pub(crate) struct Recorder {
    process: Process,
    path: PathBuf,
}

impl Recorder {
    pub(crate) fn start(socket: &Path, out: &Path) -> Result<Recorder, CaptureError> {
        let path = out.join(RECORDING);
        let log = out.join(RECORDER_LOG);
        let records = |line: &str| {
            line.starts_with(ENCODER_GOT_FIRST_FRAME_MESSAGE)
                .then_some(())
        };
        let (mut process, recording) = Process::spawn_watched(
            WF_RECORDER,
            log,
            Command::new(WF_RECORDER)
                .args([
                    OVERWRITE_OUTPUT,
                    RECORD_EVERY_FRAME,
                    "-c",
                    "libvpx-vp9",
                    "-x",
                    "yuv420p",
                    "-f",
                ])
                .arg(&path)
                .env("WAYLAND_DISPLAY", socket)
                .stdin(Stdio::null())
                .stdout(Stdio::null()),
            records,
        )
        .map_err(|source| CaptureError::Spawn {
            program: WF_RECORDER,
            source,
        })?;
        let () = (process.wait_for_start(&recording)).map_err(CaptureError::RecorderUnstarted)?;
        Ok(Recorder { process, path })
    }

    pub(crate) fn stop(mut self, out: &Path, states: usize) -> Result<Recording, CaptureError> {
        self.process.stop(Signal::INT).map_err(CaptureError::End)?;
        let bytes = fs::metadata(&self.path)
            .map(|metadata| metadata.len())
            .map_err(|source| CaptureError::Metadata {
                path: self.path.clone(),
                source,
            })?;
        let frames = count_frames(&self.path, out.join(FFPROBE_LOG))?;
        if frames < states {
            return Err(CaptureError::Frames {
                path: self.path,
                frames,
                states,
            });
        }
        Ok(Recording {
            path: self.path,
            bytes,
            frames,
        })
    }
}

#[derive(Serialize)]
pub(crate) struct Recording {
    pub path: PathBuf,
    pub bytes: u64,
    pub frames: usize,
}

fn count_frames(path: &Path, log: PathBuf) -> Result<usize, CaptureError> {
    let mut ffprobe = Process::spawn(
        FFPROBE,
        log,
        Command::new(FFPROBE)
            .args(["-v", "error", "-select_streams", "v:0", "-count_packets"])
            .args(["-show_entries", "stream=nb_read_packets", "-of", "json"])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped()),
    )
    .map_err(|source| CaptureError::Spawn {
        program: FFPROBE,
        source,
    })?;
    ffprobe.end().map_err(CaptureError::End)?;
    // The JSON of one count fits the pipe, so the pipe still has it after ffprobe ended.
    let output = (ffprobe.child().stdout.take()).expect("the standard output of ffprobe is a pipe");
    read_frame_count(output)
}

fn read_frame_count(output: impl Read) -> Result<usize, CaptureError> {
    let probed: Probed = serde_json::from_reader(output).map_err(CaptureError::Probe)?;
    probed.streams.first().map_or(Ok(0), |stream| {
        (stream.nb_read_packets.parse()).map_err(|source| CaptureError::FrameCount {
            text: stream.nb_read_packets.clone(),
            source,
        })
    })
}

#[derive(Deserialize)]
struct Probed {
    streams: Vec<ProbedStream>,
}

#[derive(Deserialize)]
struct ProbedStream {
    nb_read_packets: String,
}

#[derive(Debug)]
pub(crate) enum CaptureError {
    Spawn {
        program: &'static str,
        source: io::Error,
    },
    RecorderUnstarted(EndError),
    End(EndError),
    Read {
        path: PathBuf,
        source: DecodingError,
    },
    Format {
        path: PathBuf,
        color: ColorType,
        depth: BitDepth,
    },
    Size {
        path: PathBuf,
        shown: Size,
        window: Size,
    },
    Metadata {
        path: PathBuf,
        source: io::Error,
    },
    Probe(serde_json::Error),
    FrameCount {
        text: String,
        source: ParseIntError,
    },
    Frames {
        path: PathBuf,
        frames: usize,
        states: usize,
    },
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaptureError::Spawn { program, source } => write!(f, "start {program}: {source}"),
            CaptureError::RecorderUnstarted(error) => {
                write!(f, "{WF_RECORDER} did not start: {error}")
            }
            CaptureError::End(error) => error.fmt(f),
            CaptureError::Read { path, source } => write!(f, "read {}: {source}", path.display()),
            CaptureError::Format { path, color, depth } => write!(
                f,
                "{} is a PNG of {color:?} with {depth:?} bits per sample, and {GRIM} writes Rgb \
                 with Eight",
                path.display()
            ),
            CaptureError::Size {
                path,
                shown,
                window,
            } => write!(
                f,
                "{} is {}x{}, and the window {}x{}",
                path.display(),
                shown.width,
                shown.height,
                window.width,
                window.height
            ),
            CaptureError::Metadata { path, source } => {
                write!(f, "read the size of {}: {source}", path.display())
            }
            CaptureError::Probe(error) => write!(f, "read the output of {FFPROBE}: {error}"),
            CaptureError::FrameCount { text, source } => {
                write!(f, "read the count {text:?} of {FFPROBE}: {source}")
            }
            CaptureError::Frames {
                path,
                frames,
                states,
            } => write!(
                f,
                "{} has {frames} frames, fewer than the {states} states captured",
                path.display()
            ),
        }
    }
}

impl error::Error for CaptureError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            CaptureError::Spawn { source, .. } | CaptureError::Metadata { source, .. } => {
                Some(source)
            }
            CaptureError::RecorderUnstarted(error) | CaptureError::End(error) => Some(error),
            CaptureError::Read { source, .. } => Some(source),
            CaptureError::Probe(error) => Some(error),
            CaptureError::FrameCount { source, .. } => Some(source),
            CaptureError::Format { .. }
            | CaptureError::Size { .. }
            | CaptureError::Frames { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use png::Encoder;

    use super::*;
    use crate::scene::{BACKGROUNDS, Position};

    const SIZE: Size = Size {
        width: 2,
        height: 2,
    };

    fn read_back(color: ColorType, pixels: &[u8]) -> Result<Screenshot, CaptureError> {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut encoder = Encoder::new(file.reopen().unwrap(), SIZE.width, SIZE.height);
        encoder.set_color(color);
        encoder.set_depth(BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(pixels).unwrap();
        writer.finish().unwrap();
        Screenshot::read(file.path())
    }

    #[test]
    fn a_screenshot_of_grim_is_compared_in_every_pixel() {
        let Rgb([red, green, blue]) = BACKGROUNDS[0];
        let background = [red, green, blue];
        let pixels = [background, background, background, [1, 2, 3]].concat();
        let screenshot = read_back(ColorType::Rgb, &pixels).unwrap();
        let comparison = screenshot.compare(&State::default(), SIZE).unwrap();
        assert_eq!(comparison.mismatched, 1);
        assert_eq!(
            comparison.first_mismatches,
            [Sample {
                at: Pixel { x: 1, y: 1 },
                expected: BACKGROUNDS[0],
                captured: Rgb([1, 2, 3]),
            }]
        );
        let mut clicked = State::default();
        clicked.click(Position { x: 1.0, y: 1.0 });
        assert_eq!(screenshot.compare(&clicked, SIZE).unwrap().mismatched, 4);
        let window = Size {
            width: 2,
            height: 3,
        };
        assert!(matches!(
            screenshot.compare(&State::default(), window),
            Err(CaptureError::Size { .. })
        ));
    }

    #[test]
    fn a_screenshot_in_another_form_than_that_of_grim_fails() {
        assert!(matches!(
            read_back(ColorType::Rgba, &[0; 16]),
            Err(CaptureError::Format {
                color: ColorType::Rgba,
                ..
            })
        ));
    }

    #[test]
    fn the_count_of_ffprobe_is_read_from_its_json() {
        let count = |output: &str| read_frame_count(output.as_bytes());
        let counted =
            r#"{"programs": [], "stream_groups": [], "streams": [{"nb_read_packets": "184"}]}"#;
        assert_eq!(count(counted).unwrap(), 184);
        assert_eq!(count(r#"{"streams": []}"#).unwrap(), 0);
        assert!(matches!(
            count(r#"{"streams": [{"nb_read_packets": "N/A"}]}"#),
            Err(CaptureError::FrameCount { .. })
        ));
        assert!(matches!(count("{}"), Err(CaptureError::Probe(_))));
    }
}
