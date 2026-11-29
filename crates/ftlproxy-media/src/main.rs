// SPDX-License-Identifier: GPL-3.0-only

mod codec;
mod compare;
mod error;
mod ffmpeg;
mod fixtures;
mod mpv;
mod probe;
mod program;
mod report;
mod vaapi;

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use ftlproxy_compute::pci;
use ftlproxy_report::exit;

use codec::Codec;
use compare::{Comparison, Comparisons};
use error::Error;
use ffmpeg::{Decode, FfmpegCommand, Filter, Input, Output, PixelFormat, StreamCodec};
use fixtures::Fixtures;
use mpv::Decoding;
use probe::{Metadata, Shape};
use program::{Program, Ran};
use report::{
    Captured, Decoded, Encoded, Exercise, Gpu, Judged, NegativeControl, Played, Report, Timed,
    Transcoded,
};
use vaapi::{Capabilities, Encoding};

const FIXTURES: &str = env!("FTLPROXY_MEDIA_FIXTURES");

const ABSENT_DRIVER: &str = "ftlproxy-absent";

#[derive(Parser)]
struct Cli {
    /// The render node of the GPU.
    #[arg(long)]
    device: PathBuf,
    /// The directory for the files of the run, which the tool creates.
    #[arg(long)]
    out: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Decodes each fixture on the GPU and in software, and compares the frames.
    Decode,
    /// Encodes the source on the GPU with each codec, and compares the frames with the source.
    Encode {
        #[arg(long = "codec", required = true)]
        codecs: Vec<Codec>,
    },
    /// Decodes the fixture of a codec, scales it and encodes it with another codec on the GPU,
    /// and compares the frames with the source scaled in software.
    Transcode {
        #[arg(long)]
        from: Codec,
        #[arg(long)]
        to: Codec,
    },
    /// Plays the fixture of a codec with mpv, decoding on the GPU and in software, and compares
    /// the frames.
    Playback {
        #[arg(long)]
        codec: Codec,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut report = Report::default();
    if let Err(error) = run(&cli, &mut report) {
        report.failed = Some(error);
    }
    exit(&Judged::of(&report))
}

fn run(cli: &Cli, report: &mut Report) -> Result<(), Error> {
    let device = &report.device.insert(device(&cli.device)?).node;
    let capabilities = Capabilities::of(device).map_err(|cause| Error::ListCapabilities { cause });
    let capabilities = report.capabilities.insert(capabilities?);
    fs::create_dir_all(&cli.out).map_err(|source| Error::CreateOutput {
        path: cli.out.clone(),
        source,
    })?;
    let fixtures = Fixtures::read(Path::new(FIXTURES))?;
    let log = log_file(&cli.out, "source", Program::Ffprobe);
    let run = Run {
        device,
        out: &cli.out,
        source: Metadata::of(fixtures.source(), &log)?.shape,
        fixtures: &fixtures,
    };
    let shape = run.source;
    match &cli.command {
        Command::Decode => {
            report.decoded = Codec::all()
                .map(|codec| {
                    let advertised = capabilities.decodes(codec);
                    let decode = |()| run.decode(codec);
                    Exercise::of(codec, advertised, decode, Decoded::shortfall)
                })
                .collect();
        }
        Command::Encode { codecs } => {
            report.encoded = codecs
                .iter()
                .map(|&codec| {
                    let advertised = capabilities.encodes(codec);
                    let shortfall = |encoded: &Encoded| encoded.shortfall(codec, shape);
                    let encode = |encoding| run.encode(codec, encoding);
                    Exercise::of(codec, advertised, encode, shortfall)
                })
                .collect();
        }
        &Command::Transcode { from, to } => {
            let advertised = (capabilities.decodes(from))
                .and_then(|()| capabilities.processes())
                .and_then(|()| capabilities.encodes(to));
            let half = half_size(shape);
            let shortfall = |found: &Transcoded| found.encoded.shortfall(to, half);
            let transcode = |encoding| run.transcode(from, to, encoding);
            report.transcoded = vec![Exercise::of(to, advertised, transcode, shortfall)];
        }
        &Command::Playback { codec } => {
            let advertised = capabilities.decodes(codec);
            let shortfall = |played: &Played| played.shortfall(shape.frames);
            report.played = vec![Exercise::of(
                codec,
                advertised,
                |()| run.play(codec),
                shortfall,
            )];
        }
    }
    Ok(())
}

fn device(node: &Path) -> Result<Gpu, Error> {
    let read_error = |path: &Path| {
        let path = path.to_owned();
        move |source| Error::ReadDevice { path, source }
    };
    // FFmpeg ends the node of `-init_hw_device` at a comma, so the links of the node are resolved.
    let node = fs::canonicalize(node).map_err(read_error(node))?;
    let Some(name) = node.file_name() else {
        return Err(Error::NotRenderNode { path: node });
    };
    let pci = Path::new("/sys/class/drm").join(name).join("device");
    let read = |file: &str| {
        let path = pci.join(file);
        pci::read_id(&path).map_err(read_error(&path))
    };
    Ok(Gpu {
        vendor_id: read("vendor")?,
        device_id: read("device")?,
        node,
    })
}

fn log_file(out: &Path, name: &str, program: Program) -> PathBuf {
    out.join(format!("{name}-{}.log", program.name()))
}

fn half_size(source: Shape) -> Shape {
    let half = |side: u32| (side / 2) & !1;
    Shape {
        width: half(source.width),
        height: half(source.height),
        frames: source.frames,
    }
}

struct Run<'a> {
    device: &'a Path,
    out: &'a Path,
    fixtures: &'a Fixtures,
    source: Shape,
}

impl Run<'_> {
    fn log(&self, name: &str, program: Program) -> PathBuf {
        log_file(self.out, name, program)
    }

    fn ffmpeg(&self, command: &FfmpegCommand<'_>, name: &str) -> Result<Ran, Error> {
        Program::Ffmpeg.run(command.args(), &self.log(name, Program::Ffmpeg))
    }

    fn encoded_path(&self, name: &str) -> PathBuf {
        self.out.join(format!("{name}.mkv"))
    }

    fn metadata(&self, path: &Path, name: &str) -> Result<Metadata, Error> {
        Metadata::of(path, &self.log(name, Program::Ffprobe))
    }

    fn hardware_frame_hashes<'a>(&'a self, codec: Codec, hashes: &'a Path) -> FfmpegCommand<'a> {
        FfmpegCommand {
            device: Some(self.device),
            input: Input::File {
                path: self.fixtures.encoded(codec),
                decode: Decode::Hardware(codec),
            },
            filters: vec![Filter::Download, Filter::Format(PixelFormat::Nv12)],
            output: Output::FrameHashes(hashes),
        }
    }

    fn decode(&self, codec: Codec) -> Result<Decoded, Error> {
        let name = codec.ffmpeg_name();
        let fixture = self.fixtures.encoded(codec);
        let probed = self.metadata(fixture, name)?;
        let hardware_hashes = self.out.join(format!("{name}-hardware.framemd5"));
        let hardware = self.hardware_frame_hashes(codec, &hardware_hashes);
        let hardware_run = self.ffmpeg(&hardware, &format!("{name}-hardware"))?;

        let software_hashes = self.out.join(format!("{name}-software.framemd5"));
        let software = FfmpegCommand {
            device: None,
            input: Input::File {
                path: fixture,
                decode: Decode::Software(codec),
            },
            filters: vec![Filter::Format(PixelFormat::Nv12)],
            output: Output::FrameHashes(&software_hashes),
        };
        let software_run = self.ffmpeg(&software, &format!("{name}-software"))?;

        let hardware_bytes = read_hashes(&hardware_hashes)?;
        let software_bytes = read_hashes(&software_hashes)?;
        Ok(Decoded {
            hardware: Timed::of(hardware_run.seconds, probed.shape.frames),
            software: Timed::of(software_run.seconds, probed.shape.frames),
            frames: hashed_frames(&software_bytes)?,
            identical: hardware_bytes == software_bytes,
            control: self.negative_control(codec)?,
            fixture: probed,
            hardware_hashes,
            software_hashes,
        })
    }

    fn negative_control(&self, codec: Codec) -> Result<NegativeControl, Error> {
        let name = format!("{}-without-driver", codec.ffmpeg_name());
        let hashes = self.out.join(format!("{name}.framemd5"));
        let decode = self.hardware_frame_hashes(codec, &hashes);
        let log = self.log(&name, Program::Ffmpeg);
        let env = [("LIBVA_DRIVER_NAME", ABSENT_DRIVER)];
        let ran = Program::Ffmpeg.run_to_end(decode.args(), &env, &log)?;
        let wrote_hashes = hashes.try_exists().map_err(|source| Error::ReadHashes {
            path: hashes.clone(),
            source,
        })?;
        Ok(NegativeControl {
            driver: ABSENT_DRIVER,
            status: ran.status.code(),
            wrote_hashes,
            log,
        })
    }

    fn encode(&self, codec: Codec, encoding: Encoding) -> Result<Encoded, Error> {
        let name = format!("{}-encoded", codec.ffmpeg_name());
        let output = self.encoded_path(&name);
        let encode = FfmpegCommand {
            device: Some(self.device),
            input: Input::File {
                path: self.fixtures.source(),
                decode: Decode::Automatic,
            },
            filters: vec![Filter::Format(PixelFormat::Nv12), Filter::Upload],
            output: Output::Encoded {
                codec,
                encoding,
                path: &output,
            },
        };
        let ran = self.ffmpeg(&encode, &name)?;
        self.encoded(
            codec,
            encoding,
            &name,
            &ran,
            self.source,
            self.fixtures.encoded(codec),
        )
    }

    fn transcode(&self, from: Codec, to: Codec, encoding: Encoding) -> Result<Transcoded, Error> {
        let name = format!("{}-to-{}", from.ffmpeg_name(), to.ffmpeg_name());
        let output = self.encoded_path(&name);
        let half = half_size(self.source);
        let transcode = FfmpegCommand {
            device: Some(self.device),
            input: Input::File {
                path: self.fixtures.encoded(from),
                decode: Decode::Hardware(from),
            },
            filters: vec![Filter::ScaleVaapi {
                width: half.width,
                height: half.height,
            }],
            output: Output::Encoded {
                codec: to,
                encoding,
                path: &output,
            },
        };
        let ran = self.ffmpeg(&transcode, &name)?;
        Ok(Transcoded {
            from,
            encoded: self.encoded(
                to,
                encoding,
                &name,
                &ran,
                half,
                self.fixtures.encoded_half(to),
            )?,
        })
    }

    fn encoded(
        &self,
        codec: Codec,
        encoding: Encoding,
        name: &str,
        ran: &Ran,
        expected: Shape,
        software: &Path,
    ) -> Result<Encoded, Error> {
        let output = self.encoded_path(name);
        let metadata = self.metadata(&output, name)?;
        let found = metadata.shape;
        let same_size = (found.width, found.height) == (expected.width, expected.height);
        let comparisons = if same_size {
            Some(self.compare(codec, name, &output, software, &metadata.codec, expected)?)
        } else {
            None
        };
        Ok(Encoded {
            encode: Timed::of(ran.seconds, self.source.frames),
            output,
            encoding,
            metadata,
            comparisons,
        })
    }

    fn compare(
        &self,
        codec: Codec,
        name: &str,
        video: &Path,
        software: &Path,
        stream_codec: &StreamCodec,
        expected: Shape,
    ) -> Result<Comparisons, Error> {
        let scaled = (expected.width, expected.height) != (self.source.width, self.source.height);
        let scale = Filter::Scale {
            width: expected.width,
            height: expected.height,
        };
        let reference_path = self.out.join(format!("{name}-reference.yuv"));
        self.raw_frames(
            &format!("{name}-reference"),
            Input::File {
                path: self.fixtures.source(),
                decode: Decode::Automatic,
            },
            if scaled { vec![scale] } else { Vec::new() },
            &reference_path,
        )?;

        let frames_path = self.out.join(format!("{name}-frames.yuv"));
        let decode = match stream_codec {
            StreamCodec::Known(codec) => Decode::Software(*codec),
            StreamCodec::Other(_) => Decode::Automatic,
        };
        self.raw_frames(
            &format!("{name}-frames"),
            Input::File {
                path: video,
                decode,
            },
            Vec::new(),
            &frames_path,
        )?;

        let software_path = self.out.join(format!("{name}-software-frames.yuv"));
        self.raw_frames(
            &format!("{name}-software-frames"),
            Input::File {
                path: software,
                decode: Decode::Software(codec),
            },
            Vec::new(),
            &software_path,
        )?;

        let open = |path: &Path| {
            File::open(path).map_err(|source| Error::ReadFrames {
                path: path.to_owned(),
                source,
            })
        };
        let compare = |video: &Path, frames: &Path| {
            let reference = open(&reference_path)?;
            let frames = open(frames)?;
            Comparison::of(reference, frames, expected).map_err(|cause| Error::CompareFrames {
                video: video.to_owned(),
                cause,
            })
        };
        Ok(Comparisons {
            output: compare(video, &frames_path)?,
            software: compare(software, &software_path)?,
        })
    }

    fn raw_frames(
        &self,
        name: &str,
        input: Input<'_>,
        filters: Vec<Filter>,
        output: &Path,
    ) -> Result<(), Error> {
        let command = FfmpegCommand {
            device: None,
            input,
            filters,
            output: Output::RawFrames(output),
        };
        self.ffmpeg(&command, name).map(|_| ())
    }

    fn play(&self, codec: Codec) -> Result<Played, Error> {
        let (hardware, stdout) = self.capture(codec, "hardware", Decoding::VaapiCopy)?;
        let (software, _) = self.capture(codec, "software", Decoding::Software)?;
        Ok(Played {
            hardware_decoder: mpv::decoder(&stdout).ok_or(Error::ReadDecoder)?,
            identical: read_hashes(&hardware.hashes)? == read_hashes(&software.hashes)?,
            hardware,
            software,
        })
    }

    fn capture(
        &self,
        codec: Codec,
        decoder: &str,
        decoding: Decoding,
    ) -> Result<(Captured, Vec<u8>), Error> {
        let name = format!("{}-playback-{decoder}", codec.ffmpeg_name());
        let frames_dir = self.out.join(&name);
        fs::create_dir(&frames_dir).map_err(|source| Error::CreateOutput {
            path: frames_dir.clone(),
            source,
        })?;
        let video = self.fixtures.encoded(codec);
        let play = mpv::playback_args(video, self.device, decoding, &frames_dir);
        let ran = Program::Mpv.run(play, &self.log(&name, Program::Mpv))?;
        let hashes = self.out.join(format!("{name}.framemd5"));
        let hash = FfmpegCommand {
            device: None,
            input: Input::Images(&frames_dir),
            filters: Vec::new(),
            output: Output::FrameHashes(&hashes),
        };
        let _hashed = self.ffmpeg(&hash, &format!("{name}-hashes"))?;
        let frames = hashed_frames(&read_hashes(&hashes)?)?;
        let captured = Captured {
            playback: Timed::of(ran.seconds, frames),
            frames_dir,
            hashes,
            frames,
        };
        Ok((captured, ran.stdout))
    }
}

fn read_hashes(path: &Path) -> Result<Vec<u8>, Error> {
    fs::read(path).map_err(|source| Error::ReadHashes {
        path: path.to_owned(),
        source,
    })
}

fn hashed_frames(hashes: &[u8]) -> Result<u32, Error> {
    let lines = hashes.split(|byte| *byte == b'\n');
    let frames = lines.filter(|line| !line.is_empty() && !line.starts_with(b"#"));
    u32::try_from(frames.count()).map_err(|source| Error::CountFrames { source })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_of_hashes_has_a_frame_on_each_line_that_is_not_a_comment() {
        let hashes = b"#format: frame checksums\n#version: 2\n#tb 0: 1/30\n\
            0,          0,          0,        1,   345600, 0f343b0931126a20f133d67c2b018a3b\n\
            0,          1,          1,        1,   345600, 8bad2c6f0f4c4dd0d0b2e8f6b0ec1d51\n";
        assert_eq!(hashed_frames(hashes).unwrap(), 2);
        assert_eq!(hashed_frames(b"#format: frame checksums\n").unwrap(), 0);
    }

    #[test]
    fn half_the_source_has_even_sides_and_every_frame() {
        let source = Shape {
            width: 642,
            height: 360,
            frames: 30,
        };
        let half = Shape {
            width: 320,
            height: 180,
            frames: 30,
        };
        assert_eq!(half_size(source), half);
    }
}
