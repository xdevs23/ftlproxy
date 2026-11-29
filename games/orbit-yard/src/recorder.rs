// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bevy::math::UVec2;
use bevy::prelude::Resource;
use ftlproxy_render_support::frame::{self, Frame, FrameDelay, FrameError, Recording};

use crate::rules::TICKS_PER_SECOND;
use crate::script::SCRIPT_TICKS;

pub(crate) const CAPTURE_EVERY: u32 = 4;
pub(crate) const FRAMES: u32 = SCRIPT_TICKS / CAPTURE_EVERY + 1;
const _: () = assert!(SCRIPT_TICKS.is_multiple_of(CAPTURE_EVERY));
const FRAMES_DIRECTORY: &str = "frames";
const RECORDING: &str = "recording.png";

#[derive(Resource)]
pub(crate) struct Recorder {
    out: PathBuf,
    recording: Option<Recording>,
    early: BTreeMap<u32, Frame>,
    next_tick: u32,
    failure: Option<FrameError>,
}

impl Recorder {
    pub(crate) fn create(out: &Path, size: UVec2, frames: u32) -> Result<Recorder, FrameError> {
        frame::create_directory(&out.join(FRAMES_DIRECTORY))?;
        let delay = FrameDelay {
            numerator: CAPTURE_EVERY,
            denominator: TICKS_PER_SECOND,
        };
        let recording = Recording::create(&out.join(RECORDING), size, frames, &delay)?;
        Ok(Recorder {
            out: out.to_owned(),
            recording: Some(recording),
            early: BTreeMap::new(),
            next_tick: 0,
            failure: None,
        })
    }

    pub(crate) fn frame_file(&self, tick: u32) -> Option<PathBuf> {
        (tick.is_multiple_of(TICKS_PER_SECOND))
            .then(|| (self.out.join(FRAMES_DIRECTORY)).join(format!("tick-{tick:04}.png")))
    }

    pub(crate) fn recording_file(&self) -> PathBuf {
        self.out.join(RECORDING)
    }

    pub(crate) fn add(&mut self, tick: u32, frame: Frame) {
        let _replaced = self.early.insert(tick, frame);
        while let Some(frame) = self.early.remove(&self.next_tick) {
            if let Err(error) = self.write(self.next_tick, &frame) {
                self.fail(error);
            }
            self.next_tick += CAPTURE_EVERY;
        }
    }

    fn write(&mut self, tick: u32, frame: &Frame) -> Result<(), FrameError> {
        if let Some(file) = self.frame_file(tick) {
            frame.write_png(&file)?;
        }
        match &mut self.recording {
            Some(recording) => recording.add(frame),
            None => Ok(()),
        }
    }

    pub(crate) fn finish(&mut self) {
        if let Some(Err(error)) = self.recording.take().map(Recording::finish) {
            self.fail(error);
        }
    }

    pub(crate) fn fail(&mut self, error: FrameError) {
        if self.failure.is_none() {
            self.failure = Some(error);
        }
    }

    pub(crate) fn failure(&self) -> Option<&FrameError> {
        self.failure.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::BufReader;

    use bevy::asset::RenderAssetUsages;
    use bevy::image::Image;
    use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

    use super::*;

    fn frame(red: u8) -> Frame {
        let size = Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        };
        let image = Image::new(
            size,
            TextureDimension::D2,
            vec![red, 0, 0, 255],
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::MAIN_WORLD,
        );
        Frame::of_screenshot(&image).unwrap()
    }

    #[test]
    fn frames_arriving_out_of_order_are_written_in_the_order_of_their_ticks() {
        let out = std::env::temp_dir().join("ftlproxy-orbit-yard-recorder");
        if out.exists() {
            fs::remove_dir_all(&out).unwrap();
        }
        let mut recorder = Recorder::create(&out, UVec2::ONE, 3).unwrap();
        for (tick, red) in [(4, 40), (0, 0), (8, 80)] {
            recorder.add(tick, frame(red));
        }
        recorder.finish();
        assert!(recorder.failure().is_none());
        assert!(recorder.frame_file(0).is_some_and(|file| file.exists()));

        let file = BufReader::new(File::open(recorder.recording_file()).unwrap());
        let mut reader = png::Decoder::new(file).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let reds: Vec<u8> = (0..3)
            .map(|_| {
                let _info = reader.next_frame(&mut pixels).unwrap();
                pixels[0]
            })
            .collect();
        assert_eq!(reds, [0, 40, 80]);
    }
}
