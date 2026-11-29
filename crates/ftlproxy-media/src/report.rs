// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;

use ftlproxy_report::Outcome;
use serde::Serialize;

use crate::codec::Codec;
use crate::compare::Comparisons;
use crate::error::Error;
use crate::ffmpeg::StreamCodec;
use crate::mpv::HardwareDecoder;
use crate::probe::{Metadata, Shape};
use crate::vaapi::{Capabilities, Encoding, Missing};

#[derive(Default, Serialize)]
pub(crate) struct Report {
    pub device: Option<Gpu>,
    pub capabilities: Option<Capabilities>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub decoded: Vec<Exercise<Decoded>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub encoded: Vec<Exercise<Encoded>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub transcoded: Vec<Exercise<Transcoded>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub played: Vec<Exercise<Played>>,
    pub failed: Option<Error>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunOutcome {
    Passed,
    Failed,
    NothingRan,
}

impl Report {
    fn outcome(&self) -> RunOutcome {
        let verdicts = (self.decoded.iter().map(|exercise| &exercise.verdict))
            .chain(self.encoded.iter().map(|exercise| &exercise.verdict))
            .chain(self.transcoded.iter().map(|exercise| &exercise.verdict))
            .chain(self.played.iter().map(|exercise| &exercise.verdict));
        let verdicts: Vec<&Verdict> = verdicts.collect();
        let failed = |verdict: &&Verdict| matches!(verdict, Verdict::Failed(_));
        if self.failed.is_some() || verdicts.iter().any(failed) {
            RunOutcome::Failed
        } else if verdicts
            .iter()
            .any(|verdict| matches!(verdict, Verdict::Passed))
        {
            RunOutcome::Passed
        } else {
            RunOutcome::NothingRan
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Judged<'a> {
    pub outcome: RunOutcome,
    #[serde(flatten)]
    pub report: &'a Report,
}

impl Judged<'_> {
    pub(crate) fn of(report: &Report) -> Judged<'_> {
        Judged {
            outcome: report.outcome(),
            report,
        }
    }
}

impl Outcome for Judged<'_> {
    fn passed(&self) -> bool {
        self.outcome == RunOutcome::Passed
    }
}

#[derive(Serialize)]
pub(crate) struct Gpu {
    pub node: PathBuf,
    pub vendor_id: u16,
    pub device_id: u16,
}

#[derive(Serialize)]
pub(crate) struct Exercise<T> {
    pub codec: Codec,
    #[serde(flatten)]
    pub verdict: Verdict,
    pub found: Option<T>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum Verdict {
    Passed,
    Failed(Failure),
    NotAdvertised(Missing),
}

#[derive(Debug, Serialize)]
#[serde(tag = "failure", content = "detail", rename_all = "snake_case")]
pub(crate) enum Failure {
    Shortfall(Shortfall),
    Error(Error),
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "cause", rename_all = "snake_case")]
pub(crate) enum Shortfall {
    FramesHashed {
        hashed: u32,
        expected: u32,
    },
    FramesDiffer,
    ControlDecoded {
        status: Option<i32>,
        wrote_hashes: bool,
    },
    WrongCodec {
        found: StreamCodec,
    },
    WrongShape {
        found: Shape,
        expected: Shape,
    },
    FramesCompared {
        compared: u32,
        expected: u32,
    },
    SoftwareFramesCompared {
        compared: u32,
        expected: u32,
    },
    CloserToNeighbour {
        frame: u32,
    },
    NotOnGpu {
        decoder: HardwareDecoder,
    },
    PlaybackDiffers,
}

impl<T> Exercise<T> {
    pub(crate) fn of<A>(
        codec: Codec,
        advertised: Result<A, Missing>,
        run: impl FnOnce(A) -> Result<T, Error>,
        shortfall: impl FnOnce(&T) -> Option<Shortfall>,
    ) -> Exercise<T> {
        let (verdict, found) = match advertised.map(run) {
            Err(missing) => (Verdict::NotAdvertised(missing), None),
            Ok(Err(error)) => (Verdict::Failed(Failure::Error(error)), None),
            Ok(Ok(found)) => match shortfall(&found) {
                Some(shortfall) => (Verdict::Failed(Failure::Shortfall(shortfall)), Some(found)),
                None => (Verdict::Passed, Some(found)),
            },
        };
        Exercise {
            codec,
            verdict,
            found,
        }
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Timed {
    pub seconds: f64,
    pub frames_per_second: f64,
}

impl Timed {
    pub(crate) fn of(seconds: f64, frames: u32) -> Timed {
        Timed {
            seconds,
            frames_per_second: f64::from(frames) / seconds,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Decoded {
    pub fixture: Metadata,
    pub hardware: Timed,
    pub software: Timed,
    pub hardware_hashes: PathBuf,
    pub software_hashes: PathBuf,
    pub frames: u32,
    pub identical: bool,
    pub control: NegativeControl,
}

impl Decoded {
    pub(crate) fn shortfall(&self) -> Option<Shortfall> {
        let expected = self.fixture.shape.frames;
        if self.frames != expected {
            return Some(Shortfall::FramesHashed {
                hashed: self.frames,
                expected,
            });
        }
        if !self.identical {
            return Some(Shortfall::FramesDiffer);
        }
        let control = &self.control;
        (!control.failed()).then_some(Shortfall::ControlDecoded {
            status: control.status,
            wrote_hashes: control.wrote_hashes,
        })
    }
}

#[derive(Serialize)]
pub(crate) struct NegativeControl {
    pub driver: &'static str,
    pub status: Option<i32>,
    pub wrote_hashes: bool,
    pub log: PathBuf,
}

impl NegativeControl {
    pub(crate) fn failed(&self) -> bool {
        self.status != Some(0) && !self.wrote_hashes
    }
}

#[derive(Serialize)]
pub(crate) struct Encoded {
    pub output: PathBuf,
    pub encoding: Encoding,
    pub metadata: Metadata,
    pub encode: Timed,
    pub comparisons: Option<Comparisons>,
}

impl Encoded {
    pub(crate) fn shortfall(&self, codec: Codec, expected: Shape) -> Option<Shortfall> {
        let found = &self.metadata;
        if found.codec != StreamCodec::Known(codec) {
            return Some(Shortfall::WrongCodec {
                found: found.codec.clone(),
            });
        }
        if found.shape != expected {
            return Some(Shortfall::WrongShape {
                found: found.shape,
                expected,
            });
        }
        let comparisons = self.comparisons.as_ref()?;
        let output = &comparisons.output;
        if output.frames != expected.frames {
            return Some(Shortfall::FramesCompared {
                compared: output.frames,
                expected: expected.frames,
            });
        }
        let software = &comparisons.software;
        if software.frames != expected.frames {
            return Some(Shortfall::SoftwareFramesCompared {
                compared: software.frames,
                expected: expected.frames,
            });
        }
        output
            .closer_to_neighbour
            .map(|frame| Shortfall::CloserToNeighbour { frame })
    }
}

#[derive(Serialize)]
pub(crate) struct Transcoded {
    pub from: Codec,
    #[serde(flatten)]
    pub encoded: Encoded,
}

#[derive(Serialize)]
pub(crate) struct Played {
    pub hardware_decoder: HardwareDecoder,
    pub hardware: Captured,
    pub software: Captured,
    pub identical: bool,
}

impl Played {
    pub(crate) fn shortfall(&self, frames: u32) -> Option<Shortfall> {
        if self.hardware_decoder != HardwareDecoder::VaapiCopy {
            return Some(Shortfall::NotOnGpu {
                decoder: self.hardware_decoder.clone(),
            });
        }
        if self.software.frames != frames {
            return Some(Shortfall::FramesHashed {
                hashed: self.software.frames,
                expected: frames,
            });
        }
        (!self.identical).then_some(Shortfall::PlaybackDiffers)
    }
}

#[derive(Serialize)]
pub(crate) struct Captured {
    pub frames_dir: PathBuf,
    pub hashes: PathBuf,
    pub frames: u32,
    pub playback: Timed,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::Comparison;
    use crate::ffmpeg::PixelFormat;
    use crate::vaapi::{Entrypoint, Profile};
    use serde_json::{Value, json};

    const SHAPE: Shape = Shape {
        width: 640,
        height: 360,
        frames: 30,
    };

    fn metadata(codec: Codec, shape: Shape) -> Metadata {
        Metadata {
            codec: StreamCodec::Known(codec),
            profile: None,
            pixel_format: PixelFormat::Yuv420p,
            shape,
        }
    }

    fn missing() -> Missing {
        Missing {
            profile: Profile::Av1Profile0,
            entrypoints: vec![Entrypoint::EncodeSliceLowPower, Entrypoint::EncodeSlice],
        }
    }

    fn with(verdicts: Vec<Verdict>) -> Report {
        let exercise = |verdict| Exercise {
            codec: Codec::H264,
            verdict,
            found: None,
        };
        Report {
            transcoded: verdicts.into_iter().map(exercise).collect(),
            ..Report::default()
        }
    }

    #[test]
    fn a_run_passes_when_an_exercise_passed_and_none_failed() {
        let passed = with(vec![Verdict::Passed, Verdict::NotAdvertised(missing())]);
        assert_eq!(passed.outcome(), RunOutcome::Passed);
        let none = with(vec![Verdict::NotAdvertised(missing())]);
        assert_eq!(none.outcome(), RunOutcome::NothingRan);
        assert_eq!(Report::default().outcome(), RunOutcome::NothingRan);
        let failed = with(vec![
            Verdict::Passed,
            Verdict::Failed(Failure::Shortfall(Shortfall::FramesDiffer)),
        ]);
        assert_eq!(failed.outcome(), RunOutcome::Failed);
        let stopped = Report {
            failed: Some(Error::ReadDecoder),
            ..with(vec![Verdict::Passed])
        };
        assert_eq!(stopped.outcome(), RunOutcome::Failed);
        assert!(Judged::of(&passed).passed());
        assert!(!Judged::of(&none).passed() && !Judged::of(&stopped).passed());
    }

    #[test]
    fn an_exercise_runs_only_where_the_driver_advertises_it() {
        let ran = Exercise::of(Codec::H264, Ok(()), |()| Ok(1), |_| None);
        assert!(matches!(ran.verdict, Verdict::Passed) && ran.found == Some(1));
        let short = Exercise::of(
            Codec::H264,
            Ok(()),
            |()| Ok(1),
            |_| Some(Shortfall::FramesDiffer),
        );
        assert!(matches!(
            short.verdict,
            Verdict::Failed(Failure::Shortfall(Shortfall::FramesDiffer))
        ));
        assert_eq!(short.found, Some(1));
        let error = Exercise::of(
            Codec::H264,
            Ok(()),
            |()| Err::<u8, _>(Error::ReadDecoder),
            |_| None,
        );
        assert!(matches!(error.verdict, Verdict::Failed(Failure::Error(_))));
        assert_eq!(error.found, None);
        let skipped = Exercise::of(
            Codec::Av1,
            Err::<Encoding, _>(missing()),
            |_| -> Result<u8, Error> { unreachable!("the path is not advertised") },
            |_| None,
        );
        assert!(matches!(skipped.verdict, Verdict::NotAdvertised(_)));
    }

    #[test]
    fn an_exercise_runs_with_what_the_driver_advertises_for_its_path() {
        let ran = Exercise::of(Codec::H264, Ok(Encoding::Slice), Ok, |_| None);
        assert!(matches!(ran.verdict, Verdict::Passed));
        assert_eq!(ran.found, Some(Encoding::Slice));
    }

    #[test]
    fn a_decode_falls_short_by_its_frames_its_hashes_or_its_control() {
        let decoded = |frames, identical, status, wrote_hashes| Decoded {
            fixture: metadata(Codec::H264, SHAPE),
            hardware: Timed::of(1.0, 30),
            software: Timed::of(1.0, 30),
            hardware_hashes: PathBuf::from("/out/h264-hardware.framemd5"),
            software_hashes: PathBuf::from("/out/h264-software.framemd5"),
            frames,
            identical,
            control: NegativeControl {
                driver: "absent",
                status,
                wrote_hashes,
                log: PathBuf::from("/out/h264-without-driver-ffmpeg.log"),
            },
        };
        assert_eq!(decoded(30, true, Some(1), false).shortfall(), None);
        assert_eq!(decoded(30, true, None, false).shortfall(), None);
        assert_eq!(
            decoded(0, true, Some(1), false).shortfall(),
            Some(Shortfall::FramesHashed {
                hashed: 0,
                expected: 30
            })
        );
        assert_eq!(
            decoded(30, false, Some(1), false).shortfall(),
            Some(Shortfall::FramesDiffer)
        );
        assert_eq!(
            decoded(30, true, Some(0), false).shortfall(),
            Some(Shortfall::ControlDecoded {
                status: Some(0),
                wrote_hashes: false
            })
        );
        assert!(decoded(30, true, Some(1), true).shortfall().is_some());
    }

    #[test]
    fn an_encode_falls_short_by_its_codec_its_shape_or_its_frames() {
        let half = Shape {
            width: 320,
            height: 180,
            ..SHAPE
        };
        let comparison = |frames, closer_to_neighbour| Comparison {
            frames,
            lowest_psnr_db: Some(40.0),
            closer_to_neighbour,
        };
        let encoded = |metadata, output, software| Encoded {
            output: PathBuf::from("/out/hevc-to-h264.mkv"),
            encoding: Encoding::LowPower,
            metadata,
            encode: Timed::of(1.0, 30),
            comparisons: Some(Comparisons { output, software }),
        };
        let scaled = encoded(
            metadata(Codec::H264, half),
            comparison(30, None),
            comparison(30, None),
        );
        assert_eq!(scaled.shortfall(Codec::H264, half), None);
        assert_eq!(
            scaled.shortfall(Codec::Hevc, half),
            Some(Shortfall::WrongCodec {
                found: StreamCodec::Known(Codec::H264)
            })
        );
        assert_eq!(
            scaled.shortfall(Codec::H264, SHAPE),
            Some(Shortfall::WrongShape {
                found: half,
                expected: SHAPE
            })
        );
        let short = encoded(
            metadata(Codec::H264, half),
            comparison(29, None),
            comparison(30, None),
        );
        assert_eq!(
            short.shortfall(Codec::H264, half),
            Some(Shortfall::FramesCompared {
                compared: 29,
                expected: 30
            })
        );
        let shifted = encoded(
            metadata(Codec::H264, half),
            comparison(30, Some(4)),
            comparison(30, None),
        );
        assert_eq!(
            shifted.shortfall(Codec::H264, half),
            Some(Shortfall::CloserToNeighbour { frame: 4 })
        );
        let short_software = encoded(
            metadata(Codec::H264, half),
            comparison(30, None),
            comparison(29, None),
        );
        assert_eq!(
            short_software.shortfall(Codec::H264, half),
            Some(Shortfall::SoftwareFramesCompared {
                compared: 29,
                expected: 30
            })
        );
    }

    fn encoded_with_psnr(output: Option<f64>, software: Option<f64>) -> Encoded {
        let comparison = |lowest_psnr_db| Comparison {
            frames: SHAPE.frames,
            lowest_psnr_db,
            closer_to_neighbour: None,
        };
        Encoded {
            output: PathBuf::from("/out/h264-encoded.mkv"),
            encoding: Encoding::LowPower,
            metadata: metadata(Codec::H264, SHAPE),
            encode: Timed::of(1.0, SHAPE.frames),
            comparisons: Some(Comparisons {
                output: comparison(output),
                software: comparison(software),
            }),
        }
    }

    #[test]
    fn an_encode_passes_whatever_its_psnr_against_that_of_the_software_encode() {
        let equal = encoded_with_psnr(Some(40.0), Some(40.0));
        assert_eq!(equal.shortfall(Codec::H264, SHAPE), None);
        let identical = encoded_with_psnr(None, Some(40.0));
        assert_eq!(identical.shortfall(Codec::H264, SHAPE), None);
        let lower = encoded_with_psnr(Some(30.0), Some(40.0));
        assert_eq!(lower.shortfall(Codec::H264, SHAPE), None);
        let lossy_against_identical = encoded_with_psnr(Some(40.0), None);
        assert_eq!(lossy_against_identical.shortfall(Codec::H264, SHAPE), None);
    }

    fn reparsed<T: Serialize>(value: &T) -> Value {
        let text = serde_json::to_string(value).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn the_report_of_an_encode_keeps_the_psnr_of_both_encodes() {
        let exercise = |found: Encoded| {
            Exercise::of(
                Codec::H264,
                Ok(Encoding::LowPower),
                |_| Ok(found),
                |encoded| encoded.shortfall(Codec::H264, SHAPE),
            )
        };
        let report = reparsed(&exercise(encoded_with_psnr(Some(30.0), Some(40.0))));
        assert_eq!(report["outcome"], "passed");
        assert_eq!(
            report.pointer("/found/comparisons/output/lowest_psnr_db"),
            Some(&json!(30.0))
        );
        assert_eq!(
            report.pointer("/found/comparisons/software/lowest_psnr_db"),
            Some(&json!(40.0))
        );
        let identical = reparsed(&exercise(encoded_with_psnr(None, Some(40.0))));
        assert_eq!(
            identical.pointer("/found/comparisons/output/lowest_psnr_db"),
            Some(&Value::Null)
        );
    }

    #[test]
    fn the_report_of_an_encode_that_falls_short_keeps_what_it_found() {
        let encoded = || Encoded {
            output: PathBuf::from("/out/h264-encoded.mkv"),
            encoding: Encoding::LowPower,
            metadata: metadata(Codec::Hevc, SHAPE),
            encode: Timed::of(1.0, SHAPE.frames),
            comparisons: None,
        };
        let found = serde_json::to_value(encoded()).unwrap();
        let exercise = |shortfall| Exercise {
            codec: Codec::H264,
            verdict: Verdict::Failed(Failure::Shortfall(shortfall)),
            found: Some(encoded()),
        };
        let wrong_codec = exercise(Shortfall::WrongCodec {
            found: StreamCodec::Known(Codec::Hevc),
        });
        assert_eq!(
            reparsed(&wrong_codec),
            json!({
                "codec": "h264",
                "outcome": "failed",
                "failure": "shortfall",
                "detail": {"cause": "wrong_codec", "found": "hevc"},
                "found": found,
            })
        );
        let half = Shape {
            width: 320,
            height: 180,
            ..SHAPE
        };
        let wrong_shape = exercise(Shortfall::WrongShape {
            found: SHAPE,
            expected: half,
        });
        assert_eq!(
            reparsed(&wrong_shape),
            json!({
                "codec": "h264",
                "outcome": "failed",
                "failure": "shortfall",
                "detail": {
                    "cause": "wrong_shape",
                    "found": {"width": 640, "height": 360, "frames": 30},
                    "expected": {"width": 320, "height": 180, "frames": 30},
                },
                "found": found,
            })
        );
    }

    #[test]
    fn the_report_of_a_run_that_stopped_keeps_the_fixture_error() {
        let report = Report {
            failed: Some(Error::MissingFixture { codec: Codec::Av1 }),
            ..Report::default()
        };
        assert_eq!(
            reparsed(&Judged::of(&report)),
            json!({
                "outcome": "failed",
                "device": null,
                "capabilities": null,
                "failed": {"operation": "missing_fixture", "codec": "av1"},
            })
        );
    }

    #[test]
    fn the_report_of_an_encode_names_how_the_driver_encoded() {
        let encoded = |encoding| Encoded {
            output: PathBuf::from("/out/h264-encoded.mkv"),
            encoding,
            metadata: metadata(Codec::H264, SHAPE),
            encode: Timed::of(1.0, SHAPE.frames),
            comparisons: None,
        };
        let report = |encoded: Encoded| serde_json::to_value(encoded).unwrap();
        assert_eq!(report(encoded(Encoding::LowPower))["encoding"], "low_power");
        assert_eq!(report(encoded(Encoding::Slice))["encoding"], "slice");
    }

    #[test]
    fn a_playback_falls_short_off_the_gpu_or_by_its_frames() {
        let captured = |frames| Captured {
            frames_dir: PathBuf::from("/out/h264-playback-hardware"),
            hashes: PathBuf::from("/out/h264-playback-hardware.framemd5"),
            frames,
            playback: Timed::of(1.0, frames),
        };
        let played = |hardware_decoder, frames, identical| Played {
            hardware_decoder,
            hardware: captured(frames),
            software: captured(frames),
            identical,
        };
        assert_eq!(
            played(HardwareDecoder::VaapiCopy, 30, true).shortfall(30),
            None
        );
        assert_eq!(
            played(HardwareDecoder::No, 30, true).shortfall(30),
            Some(Shortfall::NotOnGpu {
                decoder: HardwareDecoder::No
            })
        );
        assert!(
            played(HardwareDecoder::VaapiCopy, 29, true)
                .shortfall(30)
                .is_some()
        );
        assert_eq!(
            played(HardwareDecoder::VaapiCopy, 30, false).shortfall(30),
            Some(Shortfall::PlaybackDiffers)
        );
    }
}
