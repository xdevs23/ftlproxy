// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;

use serde::Serialize;

use crate::layout::MalformedPixel;
use crate::scene::Hit;

pub(crate) const COLOR_TOLERANCE: f64 = 1.0 / 1024.0;

#[derive(Clone, Copy, Debug, Serialize)]
pub(crate) struct Sample {
    pub outcome: Outcome,
    pub color: [f64; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Miss,
    Hit { triangle: Hit, shadowed: bool },
}

impl Sample {
    pub(crate) fn hit(&self) -> Option<Hit> {
        match self.outcome {
            Outcome::Miss => None,
            Outcome::Hit { triangle, .. } => Some(triangle),
        }
    }

    pub(crate) fn shadowed(&self) -> Option<bool> {
        match self.outcome {
            Outcome::Miss => None,
            Outcome::Hit { shadowed, .. } => Some(shadowed),
        }
    }
}

pub(crate) type Traced = Result<Sample, MalformedPixel>;

pub(crate) trait ImagePixel {
    fn sample(&self) -> Option<&Sample>;
    fn color(&self) -> [f64; 3];
}

impl ImagePixel for Sample {
    fn sample(&self) -> Option<&Sample> {
        Some(self)
    }

    fn color(&self) -> [f64; 3] {
        self.color
    }
}

impl ImagePixel for Traced {
    fn sample(&self) -> Option<&Sample> {
        self.as_ref().ok()
    }

    fn color(&self) -> [f64; 3] {
        match self {
            Ok(sample) => sample.color,
            Err(malformed) => malformed.color.map(f64::from),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Image<T> {
    width: u16,
    height: u16,
    pixels: Vec<T>,
}

impl<T> Image<T> {
    pub(crate) fn new(
        width: u16,
        height: u16,
        pixels: Vec<T>,
    ) -> Result<Image<T>, WrongPixelCount> {
        let expected = usize::from(width) * usize::from(height);
        if pixels.len() != expected {
            return Err(WrongPixelCount {
                expected,
                got: pixels.len(),
            });
        }
        Ok(Image {
            width,
            height,
            pixels,
        })
    }

    pub(crate) fn from_fn(width: u16, height: u16, pixel: impl FnMut((u16, u16)) -> T) -> Image<T> {
        Image {
            width,
            height,
            pixels: coordinates(width, height).map(pixel).collect(),
        }
    }

    pub(crate) fn width(&self) -> u16 {
        self.width
    }

    pub(crate) fn height(&self) -> u16 {
        self.height
    }

    fn size(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    pub(crate) fn pixels(&self) -> impl Iterator<Item = (u16, u16, &T)> {
        coordinates(self.width, self.height)
            .zip(&self.pixels)
            .map(|((x, y), pixel)| (x, y, pixel))
    }
}

pub(crate) fn coordinates(width: u16, height: u16) -> impl Iterator<Item = (u16, u16)> {
    (0..height).flat_map(move |y| (0..width).map(move |x| (x, y)))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WrongPixelCount {
    pub expected: usize,
    pub got: usize,
}

impl fmt::Display for WrongPixelCount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let WrongPixelCount { expected, got } = self;
        write!(f, "an image of {expected} pixels got {got}")
    }
}

impl Error for WrongPixelCount {}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DifferentSizes {
    pub expected: (u16, u16),
    pub got: (u16, u16),
}

impl fmt::Display for DifferentSizes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let DifferentSizes {
            expected: (width, height),
            got: (got_width, got_height),
        } = self;
        write!(
            f,
            "the reference has {width} by {height} pixels and the GPU path {got_width} by \
             {got_height}"
        )
    }
}

impl Error for DifferentSizes {}

#[derive(Debug, Serialize)]
pub(crate) struct Comparison {
    pub pixels: usize,
    pub hits: usize,
    pub shadowed: usize,
    pub malformed: usize,
    pub hit_mismatches: usize,
    pub shadow_mismatches: usize,
    pub color_mismatches: usize,
    pub max_color_error: f64,
    pub color_tolerance: f64,
    pub first_mismatch: Option<Mismatch>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Mismatch {
    pub x: u16,
    pub y: u16,
    pub expected: Sample,
    pub got: Traced,
}

pub(crate) fn compare(
    expected: &Image<Sample>,
    got: &Image<Traced>,
) -> Result<Comparison, DifferentSizes> {
    let sizes = [expected.size(), got.size()];
    if sizes[0] != sizes[1] {
        let [expected, got] = sizes;
        return Err(DifferentSizes { expected, got });
    }
    let mut comparison = Comparison {
        pixels: 0,
        hits: 0,
        shadowed: 0,
        malformed: 0,
        hit_mismatches: 0,
        shadow_mismatches: 0,
        color_mismatches: 0,
        max_color_error: 0.0,
        color_tolerance: COLOR_TOLERANCE,
        first_mismatch: None,
    };
    for ((x, y, &expected), got) in expected.pixels().zip(&got.pixels) {
        comparison.pixels += 1;
        let differs = if let Ok(sample) = got {
            comparison.count(&expected, sample)
        } else {
            comparison.malformed += 1;
            true
        };
        if differs && comparison.first_mismatch.is_none() {
            comparison.first_mismatch = Some(Mismatch {
                x,
                y,
                expected,
                got: *got,
            });
        }
    }
    Ok(comparison)
}

impl Comparison {
    pub(crate) fn matched(&self) -> bool {
        self.malformed == 0
            && self.hit_mismatches == 0
            && self.shadow_mismatches == 0
            && self.color_mismatches == 0
    }

    fn count(&mut self, expected: &Sample, got: &Sample) -> bool {
        let errors = (expected.color.iter())
            .zip(got.color)
            .map(|(want, have)| (want - have).abs());
        let hit_differs = expected.hit() != got.hit();
        let shadow_differs = expected.shadowed() != got.shadowed();
        let color_differs = (errors.clone()).any(|error| error.is_nan() || error > COLOR_TOLERANCE);
        self.max_color_error = errors.fold(self.max_color_error, f64::max);
        self.hits += usize::from(got.hit().is_some());
        self.shadowed += usize::from(got.shadowed() == Some(true));
        self.hit_mismatches += usize::from(hit_differs);
        self.shadow_mismatches += usize::from(shadow_differs);
        self.color_mismatches += usize::from(color_differs);
        hit_differs || shadow_differs || color_differs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRIANGLE: Hit = Hit {
        instance: 1,
        primitive: 4,
    };

    fn miss(color: [f64; 3]) -> Sample {
        Sample {
            outcome: Outcome::Miss,
            color,
        }
    }

    fn hit(triangle: Hit, shadowed: bool, color: [f64; 3]) -> Sample {
        Sample {
            outcome: Outcome::Hit { triangle, shadowed },
            color,
        }
    }

    fn mismatches(got: [Traced; 3]) -> ([usize; 4], Option<u16>) {
        let expected = [
            miss([0.4, 0.5, 0.6]),
            hit(TRIANGLE, false, [0.5, 0.1, 0.1]),
            hit(TRIANGLE, true, [0.1, 0.0, 0.0]),
        ];
        let expected = Image::new(3, 1, expected.into()).expect("three pixels");
        let got = Image::new(3, 1, got.into()).expect("three pixels");
        let comparison = compare(&expected, &got).expect("one size");
        assert_eq!(comparison.pixels, 3);
        let counts = [
            comparison.hit_mismatches,
            comparison.shadow_mismatches,
            comparison.color_mismatches,
            comparison.malformed,
        ];
        assert_eq!(comparison.matched(), counts == [0; 4]);
        (counts, comparison.first_mismatch.map(|mismatch| mismatch.x))
    }

    #[test]
    fn pixels_within_the_tolerance_match() {
        let close = 0.5 / 1024.0;
        let got = [
            Ok(miss([0.4, 0.5, 0.6 + close])),
            Ok(hit(TRIANGLE, false, [0.5 - close, 0.1, 0.1])),
            Ok(hit(TRIANGLE, true, [0.1, 0.0, 0.0])),
        ];
        assert_eq!(mismatches(got), ([0; 4], None));
    }

    #[test]
    fn a_miss_for_a_hit_or_another_triangle_is_a_hit_mismatch() {
        let other = Hit {
            instance: 1,
            primitive: 5,
        };
        let got = [
            Ok(hit(TRIANGLE, false, [0.4, 0.5, 0.6])),
            Ok(hit(other, false, [0.5, 0.1, 0.1])),
            Ok(miss([0.1, 0.0, 0.0])),
        ];
        assert_eq!(mismatches(got), ([3, 2, 0, 0], Some(0)));
    }

    #[test]
    fn another_shadow_is_a_shadow_mismatch() {
        let got = [
            Ok(miss([0.4, 0.5, 0.6])),
            Ok(hit(TRIANGLE, false, [0.5, 0.1, 0.1])),
            Ok(hit(TRIANGLE, false, [0.1, 0.0, 0.0])),
        ];
        assert_eq!(mismatches(got), ([0, 1, 0, 0], Some(2)));
    }

    #[test]
    fn a_color_beyond_the_tolerance_or_not_a_number_is_a_color_mismatch() {
        let got = [
            Ok(miss([0.4, 0.5, 0.6])),
            Ok(hit(TRIANGLE, false, [0.5, 0.1 + 2.0 / 1024.0, 0.1])),
            Ok(hit(TRIANGLE, true, [f64::NAN, 0.0, 0.0])),
        ];
        assert_eq!(mismatches(got), ([0, 0, 2, 0], Some(1)));
    }

    #[test]
    fn a_malformed_pixel_is_a_mismatch_of_its_own() {
        let malformed = MalformedPixel {
            color: [0.4, 0.5, 0.6],
            instance: 1,
            primitive: 4,
            shadowed: 2,
        };
        let got = [
            Ok(miss([0.4, 0.5, 0.6])),
            Err(malformed),
            Ok(hit(TRIANGLE, true, [0.1, 0.0, 0.0])),
        ];
        assert_eq!(mismatches(got), ([0, 0, 0, 1], Some(1)));
    }

    #[test]
    fn an_image_holds_exactly_its_pixels_and_compares_only_with_its_size() {
        assert_eq!(
            Image::new(2, 2, vec![miss([0.0; 3]); 3]).map(|image| image.pixels.len()),
            Err(WrongPixelCount {
                expected: 4,
                got: 3
            })
        );
        let image = Image::from_fn(3, 2, |(x, y)| (x, y));
        let pixels: Vec<_> = image.pixels().map(|(x, y, &pixel)| (x, y, pixel)).collect();
        assert_eq!(
            pixels,
            [(0, 0), (1, 0), (2, 0), (0, 1), (1, 1), (2, 1)].map(|(x, y)| (x, y, (x, y)))
        );
        let expected = Image::from_fn(3, 2, |_| miss([0.0; 3]));
        let got = Image::from_fn(2, 3, |_| Ok(miss([0.0; 3])));
        assert_eq!(
            compare(&expected, &got).map(|comparison| comparison.pixels),
            Err(DifferentSizes {
                expected: (3, 2),
                got: (2, 3)
            })
        );
    }
}
