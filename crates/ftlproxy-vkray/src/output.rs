// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::compare::{Image, ImagePixel, Sample};
use crate::report::{Failed, Step};

#[derive(Serialize)]
pub(crate) struct Hits {
    pub width: u16,
    pub height: u16,
    pub reference: HitMap,
    pub ray_query: HitMap,
    pub pipeline: HitMap,
}

#[derive(Serialize)]
pub(crate) struct HitMap {
    pub instance: Vec<Option<u32>>,
    pub primitive: Vec<Option<u32>>,
    pub shadowed: Vec<Option<bool>>,
}

impl<T: ImagePixel> From<&Image<T>> for HitMap {
    fn from(image: &Image<T>) -> HitMap {
        let samples = || image.pixels().map(|(_, _, pixel)| pixel.sample());
        let hits = || samples().map(|sample| sample.and_then(Sample::hit));
        HitMap {
            instance: hits().map(|hit| hit.map(|hit| hit.instance)).collect(),
            primitive: hits().map(|hit| hit.map(|hit| hit.primitive)).collect(),
            shadowed: samples()
                .map(|sample| sample.and_then(Sample::shadowed))
                .collect(),
        }
    }
}

pub(crate) fn write_image(path: &Path, image: &Image<impl ImagePixel>) -> Result<(), Failed> {
    let pixels: Vec<u8> = (image.pixels())
        .flat_map(|(_, _, pixel)| pixel.color().map(quantize_to_eight_bits))
        .collect();
    let mut png_bytes = Vec::new();
    let (width, height) = (u32::from(image.width()), u32::from(image.height()));
    let mut encoder = png::Encoder::new(&mut png_bytes, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let written = encoder.write_header().and_then(|mut writer| {
        writer.write_image_data(&pixels)?;
        writer.finish()
    });
    written.map_err(|error| failed(path, &error))?;
    fs::write(path, png_bytes).map_err(|error| failed(path, &error))
}

pub(crate) fn write_hits(path: &Path, hits: &Hits) -> Result<(), Failed> {
    let json = serde_json::to_vec(hits).map_err(|error| failed(path, &error))?;
    fs::write(path, json).map_err(|error| failed(path, &error))
}

fn failed(path: &Path, error: &dyn std::fmt::Display) -> Failed {
    Failed::found(Step::Output, &format!("{}: {error}", path.display()))
}

static THRESHOLDS: [f64; 255] = {
    let mut thresholds = [0.0; 255];
    let (mut index, mut threshold) = (0, 0.5);
    while index < thresholds.len() {
        thresholds[index] = threshold;
        (index, threshold) = (index + 1, threshold + 1.0);
    }
    thresholds
};

fn quantize_to_eight_bits(channel: f64) -> u8 {
    let scaled = channel * 255.0;
    let levels = THRESHOLDS.partition_point(|&threshold| scaled >= threshold);
    u8::try_from(levels).unwrap_or(u8::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_channel_takes_the_nearest_level_within_the_eight_bits() {
        let cases = [
            (0.0, 0),
            (0.4 / 255.0, 0),
            (0.6 / 255.0, 1),
            (0.6, 153),
            (1.0, 255),
            (-1.0, 0),
            (2.0, 255),
            (f64::NAN, 0),
        ];
        for (channel, level) in cases {
            assert_eq!(quantize_to_eight_bits(channel), level, "{channel}");
        }
    }
}
