// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::Serialize;

pub(crate) type Rgba = [u8; 4];

const CHANNELS: usize = 4;

// A GPU writes a color, which it computes as floats, to 8 bits per channel by rounding to one of
// the two nearest values, and it has to be exact only where the value is a whole number
// (Conversion from Floating-Point to Normalized Fixed-Point,
// <https://registry.khronos.org/vulkan/specs/latest/html/vkspec.html#fundamentals-fpfixedconv>,
// checked 2026-10-27). The colors of the scene are fractions of 255, which a float represents only
// approximately. Any two colors of the scene differ by more than 1 in a channel, so a pixel of the
// wrong rectangle or texel still differs.
pub(crate) const CHANNEL_TOLERANCE: u8 = 1;

#[derive(Debug, PartialEq)]
pub(crate) struct Picture {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Picture {
    pub(crate) fn filled(width: u32, height: u32, color: Rgba) -> Picture {
        let pixels = (width as usize) * (height as usize);
        Picture {
            width,
            height,
            rgba: color
                .iter()
                .copied()
                .cycle()
                .take(pixels * CHANNELS)
                .collect(),
        }
    }

    pub(crate) fn from_bgra(width: u32, height: u32, bytes: &[u8]) -> Picture {
        let mut picture = Picture::from_rgba(width, height, bytes);
        for pixel in picture.rgba.as_chunks_mut::<CHANNELS>().0 {
            pixel.swap(0, 2);
        }
        picture
    }

    pub(crate) fn from_rgba(width: u32, height: u32, bytes: &[u8]) -> Picture {
        let length = (width as usize) * (height as usize) * CHANNELS;
        Picture {
            width,
            height,
            rgba: bytes[..length].to_vec(),
        }
    }

    pub(crate) fn set(&mut self, x: u32, y: u32, color: Rgba) {
        let start = self.offset(x, y);
        self.rgba[start..start + CHANNELS].copy_from_slice(&color);
    }

    #[cfg(test)]
    pub(crate) fn pixel(&self, x: u32, y: u32) -> Rgba {
        let start = self.offset(x, y);
        self.rgba[start..start + CHANNELS]
            .try_into()
            .expect("a pixel has four channels")
    }

    fn offset(&self, x: u32, y: u32) -> usize {
        ((y as usize) * (self.width as usize) + (x as usize)) * CHANNELS
    }

    pub(crate) fn compare(&self, expected: &Picture) -> Result<Compared, PictureError> {
        check_size((expected.width, expected.height), (self.width, self.height))?;
        let (got, _) = self.rgba.as_chunks::<CHANNELS>();
        let (wanted, _) = expected.rgba.as_chunks::<CHANNELS>();
        let mut compared = Compared {
            pixels: got.len(),
            mismatches: 0,
            max_channel_difference: 0,
            first_mismatch: None,
        };
        for ((got, wanted), index) in got.iter().zip(wanted).zip(0..) {
            let difference = (got.iter().zip(wanted))
                .map(|(got, wanted)| got.abs_diff(*wanted))
                .max()
                .unwrap_or(0);
            compared.max_channel_difference = compared.max_channel_difference.max(difference);
            if difference > CHANNEL_TOLERANCE {
                compared.mismatches += 1;
                if compared.first_mismatch.is_none() {
                    compared.first_mismatch = Some(Mismatch {
                        x: index % self.width,
                        y: index / self.width,
                        expected: *wanted,
                        got: *got,
                    });
                }
            }
        }
        Ok(compared)
    }

    pub(crate) fn write_png(&self, path: &Path) -> Result<(), PictureError> {
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let encode = |source| PictureError::Encode {
            path: path.to_owned(),
            source,
        };
        let mut writer = encoder.write_header().map_err(encode)?;
        writer.write_image_data(&self.rgba).map_err(encode)?;
        writer.finish().map_err(encode)?;
        let write = |source| PictureError::Write {
            path: path.to_owned(),
            source,
        };
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory).map_err(write)?;
        }
        fs::write(path, file).map_err(write)
    }

    pub(crate) fn read_png(path: &Path, width: u32, height: u32) -> Result<Picture, PictureError> {
        let read = |source| PictureError::Read {
            path: path.to_owned(),
            source,
        };
        let decode = |source| PictureError::Decode {
            path: path.to_owned(),
            source,
        };
        let encoded = fs::read(path).map_err(read)?;
        let mut reader = png::Decoder::new(Cursor::new(encoded))
            .read_info()
            .map_err(decode)?;
        let info = reader.info();
        check_size((width, height), (info.width, info.height))?;
        let length = reader
            .output_buffer_size()
            .ok_or_else(|| PictureError::TooLarge {
                path: path.to_owned(),
            })?;
        let mut bytes = vec![0; length];
        let info = reader.next_frame(&mut bytes).map_err(decode)?;
        let bytes = &bytes[..info.buffer_size()];
        match (info.color_type, info.bit_depth) {
            (png::ColorType::Rgba, png::BitDepth::Eight) => {
                Ok(Picture::from_rgba(info.width, info.height, bytes))
            }
            (png::ColorType::Rgb, png::BitDepth::Eight) => {
                let opaque: Vec<u8> = (bytes.as_chunks::<3>().0.iter())
                    .flat_map(|&[red, green, blue]| [red, green, blue, u8::MAX])
                    .collect();
                Ok(Picture::from_rgba(info.width, info.height, &opaque))
            }
            (color, depth) => Err(PictureError::Format {
                path: path.to_owned(),
                color,
                depth,
            }),
        }
    }
}

fn check_size(expected: (u32, u32), got: (u32, u32)) -> Result<(), PictureError> {
    if got == expected {
        Ok(())
    } else {
        Err(PictureError::Size { expected, got })
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Compared {
    pub pixels: usize,
    pub mismatches: usize,
    pub max_channel_difference: u8,
    pub first_mismatch: Option<Mismatch>,
}

impl Compared {
    pub(crate) fn matched(&self) -> bool {
        self.mismatches == 0
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Mismatch {
    pub x: u32,
    pub y: u32,
    pub expected: Rgba,
    pub got: Rgba,
}

#[derive(Debug)]
pub(crate) enum PictureError {
    Size {
        expected: (u32, u32),
        got: (u32, u32),
    },
    Encode {
        path: PathBuf,
        source: png::EncodingError,
    },
    Write {
        path: PathBuf,
        source: io::Error,
    },
    Read {
        path: PathBuf,
        source: io::Error,
    },
    Decode {
        path: PathBuf,
        source: png::DecodingError,
    },
    TooLarge {
        path: PathBuf,
    },
    Format {
        path: PathBuf,
        color: png::ColorType,
        depth: png::BitDepth,
    },
}

impl fmt::Display for PictureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PictureError::Size { expected, got } => write!(
                f,
                "the picture is {}x{} pixels, expected {}x{}",
                got.0, got.1, expected.0, expected.1
            ),
            PictureError::Encode { path, .. } => write!(f, "encoding {}", path.display()),
            PictureError::Write { path, .. } => write!(f, "writing {}", path.display()),
            PictureError::Read { path, .. } => write!(f, "reading {}", path.display()),
            PictureError::Decode { path, .. } => write!(f, "decoding {}", path.display()),
            PictureError::TooLarge { path } => {
                write!(f, "the pixels of {} do not fit in memory", path.display())
            }
            PictureError::Format { path, color, depth } => write!(
                f,
                "{} is a {color:?} PNG of {depth:?} bits, expected RGB or RGBA of 8 bits",
                path.display()
            ),
        }
    }
}

impl std::error::Error for PictureError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PictureError::Encode { source, .. } => Some(source),
            PictureError::Write { source, .. } | PictureError::Read { source, .. } => Some(source),
            PictureError::Decode { source, .. } => Some(source),
            PictureError::Size { .. }
            | PictureError::TooLarge { .. }
            | PictureError::Format { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Rgba = [255, 0, 0, 255];
    const BLUE: Rgba = [0, 0, 255, 255];

    fn png_file(color: png::ColorType, width: u32, pixels: &[u8]) -> Vec<u8> {
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, width, 1);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(pixels).unwrap();
        writer.finish().unwrap();
        file
    }

    #[test]
    fn a_comparison_counts_every_pixel_that_differs() {
        let expected = Picture::filled(4, 3, RED);
        let mut got = Picture::filled(4, 3, RED);
        assert_eq!(
            got.compare(&expected).unwrap(),
            Compared {
                pixels: 12,
                mismatches: 0,
                max_channel_difference: 0,
                first_mismatch: None
            }
        );
        got.set(3, 1, BLUE);
        got.set(1, 2, BLUE);
        let compared = got.compare(&expected).unwrap();
        assert_eq!(compared.mismatches, 2);
        assert_eq!(compared.max_channel_difference, 255);
        assert_eq!(
            compared.first_mismatch,
            Some(Mismatch {
                x: 3,
                y: 1,
                expected: RED,
                got: BLUE
            })
        );
        assert!(!compared.matched());
    }

    #[test]
    fn a_channel_that_differs_by_the_tolerance_still_matches() {
        let expected = Picture::filled(2, 1, RED);
        let mut got = Picture::filled(2, 1, RED);
        got.set(0, 0, [254, 1, 0, 255]);
        let compared = got.compare(&expected).unwrap();
        assert!(compared.matched());
        assert_eq!(compared.max_channel_difference, 1);
        got.set(1, 0, [255, 0, 2, 255]);
        let compared = got.compare(&expected).unwrap();
        assert_eq!(compared.mismatches, 1);
        assert_eq!(compared.max_channel_difference, 2);
        assert_eq!(compared.first_mismatch.map(|mismatch| mismatch.x), Some(1));
    }

    #[test]
    fn a_comparison_refuses_pictures_of_different_sizes() {
        let error = Picture::filled(4, 3, RED).compare(&Picture::filled(3, 4, RED));
        assert!(matches!(
            error,
            Err(PictureError::Size {
                expected: (3, 4),
                got: (4, 3)
            })
        ));
    }

    #[test]
    fn bytes_of_blue_green_red_and_alpha_become_red_green_blue_and_alpha() {
        let picture = Picture::from_bgra(2, 1, &[1, 2, 3, 255, 4, 5, 6, 255]);
        assert_eq!(picture.rgba, [3, 2, 1, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn a_png_file_keeps_every_pixel() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested").join("picture.png");
        let mut picture = Picture::filled(5, 4, RED);
        picture.set(4, 3, [1, 2, 3, 4]);
        picture.write_png(&path).unwrap();
        assert_eq!(Picture::read_png(&path, 5, 4).unwrap(), picture);
        assert!(matches!(
            Picture::read_png(&path, 4, 5),
            Err(PictureError::Size {
                expected: (4, 5),
                got: (5, 4)
            })
        ));
    }

    #[test]
    fn a_png_file_without_alpha_reads_as_opaque() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("rgb.png");
        let pixels = [255, 0, 0, 0, 0, 255];
        fs::write(&path, png_file(png::ColorType::Rgb, 2, &pixels)).unwrap();
        let picture = Picture::read_png(&path, 2, 1).unwrap();
        assert_eq!(picture.rgba, [255, 0, 0, 255, 0, 0, 255, 255]);
    }

    #[test]
    fn a_file_that_is_no_png_file_of_8_bits_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("gray.png");
        fs::write(&path, png_file(png::ColorType::Grayscale, 1, &[7])).unwrap();
        assert!(matches!(
            Picture::read_png(&path, 1, 1),
            Err(PictureError::Format { .. })
        ));
        fs::write(&path, b"not a png").unwrap();
        assert!(matches!(
            Picture::read_png(&path, 1, 1),
            Err(PictureError::Decode { .. })
        ));
        assert!(matches!(
            Picture::read_png(&directory.path().join("missing.png"), 1, 1),
            Err(PictureError::Read { .. })
        ));
    }
}
