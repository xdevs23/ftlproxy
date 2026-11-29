// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::io::{self, Read};
use std::num::TryFromIntError;

use serde::Serialize;

use crate::error::as_text;
use crate::probe::Shape;

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Comparisons {
    pub output: Comparison,
    pub software: Comparison,
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Comparison {
    pub frames: u32,
    pub lowest_psnr_db: Option<f64>,
    pub closer_to_neighbour: Option<u32>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Sequence {
    Reference,
    Video,
}

impl fmt::Display for Sequence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Sequence::Reference => f.write_str("reference"),
            Sequence::Video => f.write_str("video"),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum CompareError {
    FrameSize,
    Read {
        sequence: Sequence,
        #[serde(serialize_with = "as_text")]
        source: io::Error,
    },
    PartialFrame {
        sequence: Sequence,
        bytes: usize,
        frame_size: u32,
    },
    TooManyBytes {
        sequence: Sequence,
    },
    TooManyFrames {
        #[serde(serialize_with = "as_text")]
        source: TryFromIntError,
    },
}

impl fmt::Display for CompareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompareError::FrameSize => f.write_str("a frame has more bytes than 32 bits count"),
            CompareError::Read { sequence, source } => {
                write!(f, "reading the {sequence} failed: {source}")
            }
            CompareError::PartialFrame {
                sequence,
                bytes,
                frame_size,
            } => write!(
                f,
                "the {sequence} has {bytes} bytes, not a whole number of frames of {frame_size} \
                 bytes"
            ),
            CompareError::TooManyBytes { sequence } => {
                write!(f, "the {sequence} has more bytes than this platform counts")
            }
            CompareError::TooManyFrames { source } => write!(f, "too many frames: {source}"),
        }
    }
}

impl std::error::Error for CompareError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CompareError::Read { source, .. } => Some(source),
            CompareError::TooManyFrames { source } => Some(source),
            CompareError::FrameSize
            | CompareError::PartialFrame { .. }
            | CompareError::TooManyBytes { .. } => None,
        }
    }
}

impl Comparison {
    pub(crate) fn of(
        reference: impl Read,
        video: impl Read,
        shape: Shape,
    ) -> Result<Comparison, CompareError> {
        let frame_size = frame_size(shape).ok_or(CompareError::FrameSize)?;
        let size = usize::try_from(frame_size).map_err(|_| CompareError::FrameSize)?;
        let mut reference = Frames::new(reference, Sequence::Reference, frame_size, size);
        let mut video = Frames::new(video, Sequence::Video, frame_size, size);
        let mut previous = None;
        let mut own = reference.next_frame()?;
        let mut next = reference.next_frame()?;
        let mut compared = 0_u64;
        let mut lowest_psnr_db: Option<f64> = None;
        let mut closer_to_neighbour = None;
        while let Some(frame) = video.next_frame()? {
            if let Some(own_frame) = own.as_deref() {
                let index = u32::try_from(compared)
                    .map_err(|source| CompareError::TooManyFrames { source })?;
                let error = squared_error(&frame, own_frame);
                if error > 0.0 {
                    let psnr =
                        10.0 * (f64::from(u8::MAX).powi(2) * f64::from(frame_size) / error).log10();
                    lowest_psnr_db = Some(lowest_psnr_db.map_or(psnr, |lowest| lowest.min(psnr)));
                }
                let mut neighbours = [previous.as_deref(), next.as_deref()].into_iter().flatten();
                if closer_to_neighbour.is_none()
                    && neighbours.any(|neighbour| squared_error(&frame, neighbour) <= error)
                {
                    closer_to_neighbour = Some(index);
                }
                compared += 1;
            }
            previous = own;
            own = next;
            next = reference.next_frame()?;
        }
        while reference.next_frame()?.is_some() {}
        Ok(Comparison {
            frames: u32::try_from(compared)
                .map_err(|source| CompareError::TooManyFrames { source })?,
            lowest_psnr_db,
            closer_to_neighbour,
        })
    }
}

struct Frames<R> {
    input: R,
    sequence: Sequence,
    frame_size: u32,
    size: usize,
    bytes: usize,
}

impl<R: Read> Frames<R> {
    fn new(input: R, sequence: Sequence, frame_size: u32, size: usize) -> Frames<R> {
        Frames {
            input,
            sequence,
            frame_size,
            size,
            bytes: 0,
        }
    }

    fn next_frame(&mut self) -> Result<Option<Vec<u8>>, CompareError> {
        let mut frame = vec![0; self.size];
        let mut filled = 0;
        while filled < self.size {
            let read =
                self.input
                    .read(&mut frame[filled..])
                    .map_err(|source| CompareError::Read {
                        sequence: self.sequence,
                        source,
                    })?;
            if read == 0 {
                return if filled == 0 {
                    Ok(None)
                } else {
                    Err(CompareError::PartialFrame {
                        sequence: self.sequence,
                        bytes: self.bytes,
                        frame_size: self.frame_size,
                    })
                };
            }
            filled += read;
            self.bytes = self
                .bytes
                .checked_add(read)
                .ok_or(CompareError::TooManyBytes {
                    sequence: self.sequence,
                })?;
        }
        Ok(Some(frame))
    }
}

fn frame_size(shape: Shape) -> Option<u32> {
    let luma = shape.width.checked_mul(shape.height)?;
    let chroma = (shape.width.div_ceil(2)).checked_mul(shape.height.div_ceil(2))?;
    luma.checked_add(chroma.checked_mul(2)?)
}

fn squared_error(a: &[u8], b: &[u8]) -> f64 {
    let squares = a
        .iter()
        .zip(b)
        .map(|(a, b)| f64::from(a.abs_diff(*b)).powi(2));
    squares.sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHAPE: Shape = Shape {
        width: 2,
        height: 2,
        frames: 3,
    };

    fn frames(values: &[u8]) -> Vec<u8> {
        values.iter().flat_map(|value| [*value; 6]).collect()
    }

    #[test]
    fn a_comparison_has_the_lowest_psnr_and_skips_identical_frames() {
        let reference = frames(&[0, 100, 200]);
        let video = frames(&[0, 101, 198]);
        let comparison = Comparison::of(reference.as_slice(), video.as_slice(), SHAPE).unwrap();
        let lowest = 10.0 * (255.0_f64.powi(2) / 4.0).log10();
        assert_eq!(comparison.frames, 3);
        assert_eq!(comparison.lowest_psnr_db, Some(lowest));
        assert_eq!(comparison.closer_to_neighbour, None);
        let identical = Comparison::of(reference.as_slice(), reference.as_slice(), SHAPE).unwrap();
        assert_eq!(identical.lowest_psnr_db, None);
    }

    #[test]
    fn a_frame_closer_to_a_neighbour_of_its_reference_is_found() {
        let reference = frames(&[0, 100, 200]);
        let shifted = frames(&[0, 0, 100]);
        let comparison = Comparison::of(reference.as_slice(), shifted.as_slice(), SHAPE).unwrap();
        assert_eq!(comparison.closer_to_neighbour, Some(1));
        let shorter =
            Comparison::of(reference.as_slice(), frames(&[0, 100]).as_slice(), SHAPE).unwrap();
        assert_eq!((shorter.frames, shorter.closer_to_neighbour), (2, None));
    }

    #[test]
    fn a_frame_with_odd_sides_has_a_chroma_block_for_the_pixels_left_over() {
        let odd = Shape {
            width: 3,
            height: 3,
            frames: 1,
        };
        assert_eq!(frame_size(odd), Some(9 + 2 * 4));
        assert_eq!(frame_size(SHAPE), Some(6));
    }

    #[test]
    fn raw_frames_are_whole_frames() {
        let reference = frames(&[0]);
        let partial = Comparison::of(reference.as_slice(), [0; 7].as_slice(), SHAPE);
        assert!(matches!(
            partial,
            Err(CompareError::PartialFrame {
                sequence: Sequence::Video,
                bytes: 7,
                frame_size: 6
            })
        ));
        let huge = Shape {
            width: u32::MAX,
            ..SHAPE
        };
        assert!(matches!(
            Comparison::of([].as_slice(), [].as_slice(), huge),
            Err(CompareError::FrameSize)
        ));
    }

    struct OneByte<'a>(&'a [u8]);

    impl Read for OneByte<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if buffer.is_empty() {
                return Ok(0);
            }
            let Some((&first, rest)) = self.0.split_first() else {
                return Ok(0);
            };
            buffer[0] = first;
            self.0 = rest;
            Ok(1)
        }
    }

    #[test]
    fn frames_can_arrive_in_reads_smaller_than_a_frame() {
        let reference = frames(&[0, 100, 200]);
        let video = frames(&[0, 101, 198]);
        let comparison = Comparison::of(OneByte(&reference), OneByte(&video), SHAPE).unwrap();
        assert_eq!(comparison.frames, 3);
        assert_eq!(comparison.closer_to_neighbour, None);
        assert_eq!(
            comparison.lowest_psnr_db,
            Some(10.0 * (255.0_f64.powi(2) / 4.0).log10())
        );
    }
}
