// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufWriter};
use std::num::TryFromIntError;
use std::path::{Path, PathBuf};

use bevy::image::Image;
use bevy::math::{UVec2, Vec2};
use bevy::render::render_resource::TextureFormat;
use ftlproxy_causes::{NextStep, failure_line};
use serde::{Serialize, Serializer};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(into = "[u8; 3]")]
pub struct Rgb {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

impl Rgb {
    #[must_use]
    pub const fn from_channels([red, green, blue]: [u8; 3]) -> Rgb {
        Rgb { red, green, blue }
    }

    #[must_use]
    pub const fn channels(self) -> [u8; 3] {
        [self.red, self.green, self.blue]
    }

    #[must_use]
    pub fn brightest(self) -> u8 {
        self.red.max(self.green).max(self.blue)
    }

    #[must_use]
    pub fn darkest(self) -> u8 {
        self.red.min(self.green).min(self.blue)
    }
}

impl From<Rgb> for [u8; 3] {
    fn from(rgb: Rgb) -> [u8; 3] {
        rgb.channels()
    }
}

pub struct Frame {
    size: UVec2,
    rgb: Vec<u8>,
}

impl Frame {
    /// # Errors
    ///
    /// Fails for a screenshot in another format, without pixel data, or with other than four bytes
    /// for each pixel.
    pub fn of_screenshot(image: &Image) -> Result<Frame, FrameError> {
        let format = image.texture_descriptor.format;
        if format != TextureFormat::Rgba8UnormSrgb {
            return Err(FrameError::Format(format));
        }
        let rgba = image.data.as_deref().ok_or(FrameError::NoData)?;
        let size = image.size();
        let expected = (u64::from(size.x) * u64::from(size.y))
            .checked_mul(4)
            .and_then(|bytes| usize::try_from(bytes).ok());
        if expected != Some(rgba.len()) {
            return Err(FrameError::Size {
                size,
                bytes: rgba.len(),
            });
        }
        let rgb = (rgba.as_chunks().0.iter()).flat_map(|&[red, green, blue, _]| [red, green, blue]);
        Ok(Frame {
            size,
            rgb: rgb.collect(),
        })
    }

    #[must_use]
    pub fn pixel(&self, at: UVec2) -> Option<Rgb> {
        if !at.cmplt(self.size).all() {
            return None;
        }
        let index = usize::try_from(at.y * self.size.x + at.x)
            .ok()?
            .checked_mul(3)?;
        let channels = self.rgb.get(index..index + 3)?.try_into().ok()?;
        Some(Rgb::from_channels(channels))
    }

    /// # Errors
    ///
    /// Fails when the file cannot be created or written.
    pub fn write_png(&self, path: &Path) -> Result<(), FrameError> {
        let failed = |error| FrameError::Encode(path.to_owned(), error);
        let mut writer = encoder(path, self.size)?.write_header().map_err(failed)?;
        writer.write_image_data(&self.rgb).map_err(failed)?;
        writer.finish().map_err(failed)
    }
}

/// # Errors
///
/// Fails when a directory cannot be created.
pub fn create_directory(path: &Path) -> Result<(), FrameError> {
    fs::create_dir_all(path).map_err(|error| FrameError::CreateDirectory(path.to_owned(), error))
}

#[must_use]
pub fn pixel_at(viewport: Vec2) -> Option<UVec2> {
    let pixel = viewport.floor();
    pixel.cmpge(Vec2::ZERO).all().then(|| pixel.as_uvec2())
}

pub struct FrameDelay {
    pub numerator: u32,
    pub denominator: u32,
}

pub struct Recording {
    path: PathBuf,
    writer: png::Writer<BufWriter<File>>,
}

impl Recording {
    /// # Errors
    ///
    /// Fails when the file cannot be created or written, or the delay does not fit into a PNG.
    pub fn create(
        path: &Path,
        size: UVec2,
        frames: u32,
        delay: &FrameDelay,
    ) -> Result<Recording, FrameError> {
        let failed = |error| FrameError::Encode(path.to_owned(), error);
        let numerator = u16::try_from(delay.numerator).map_err(FrameError::Delay)?;
        let denominator = u16::try_from(delay.denominator).map_err(FrameError::Delay)?;
        let mut encoder = encoder(path, size)?;
        encoder.set_animated(frames, 0).map_err(failed)?;
        encoder
            .set_frame_delay(numerator, denominator)
            .map_err(failed)?;
        encoder.validate_sequence(true);
        Ok(Recording {
            path: path.to_owned(),
            writer: encoder.write_header().map_err(failed)?,
        })
    }

    /// # Errors
    ///
    /// Fails when the frame cannot be encoded into the file.
    pub fn add(&mut self, frame: &Frame) -> Result<(), FrameError> {
        (self.writer.write_image_data(&frame.rgb))
            .map_err(|error| FrameError::Encode(self.path.clone(), error))
    }

    /// # Errors
    ///
    /// Fails unless every frame was added, and when the file cannot be written.
    pub fn finish(self) -> Result<(), FrameError> {
        (self.writer.finish()).map_err(|error| FrameError::Encode(self.path, error))
    }
}

fn encoder(path: &Path, size: UVec2) -> Result<png::Encoder<'static, BufWriter<File>>, FrameError> {
    let file = File::create(path).map_err(|error| FrameError::Create(path.to_owned(), error))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), size.x, size.y);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    Ok(encoder)
}

#[derive(Debug)]
pub enum FrameError {
    Format(TextureFormat),
    NoData,
    Size { size: UVec2, bytes: usize },
    CreateDirectory(PathBuf, io::Error),
    Create(PathBuf, io::Error),
    Encode(PathBuf, png::EncodingError),
    Delay(TryFromIntError),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::Format(format) => {
                write!(
                    f,
                    "a screenshot is in {format:?}, not in 8-bit RGBA in sRGB"
                )
            }
            FrameError::NoData => write!(f, "a screenshot does not contain pixel data"),
            FrameError::Size { size, bytes } => write!(
                f,
                "a screenshot of {} by {} pixels has {bytes} bytes",
                size.x, size.y
            ),
            FrameError::CreateDirectory(path, _) => {
                write!(f, "cannot create the directory {}", path.display())
            }
            FrameError::Create(path, _) => write!(f, "cannot create {}", path.display()),
            FrameError::Encode(path, _) => write!(f, "cannot encode {}", path.display()),
            FrameError::Delay(_) => write!(f, "the delay of a frame does not fit into a PNG"),
        }
    }
}

impl Error for FrameError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            FrameError::Format(_) | FrameError::NoData | FrameError::Size { .. } => None,
            FrameError::CreateDirectory(_, error) | FrameError::Create(_, error) => Some(error),
            FrameError::Encode(_, error) => Some(error),
            FrameError::Delay(error) => Some(error),
        }
    }
}

impl NextStep for FrameError {
    fn next_step(&self) -> &'static str {
        match self {
            FrameError::Format(_) | FrameError::NoData | FrameError::Size { .. } => {
                "check that the renderer reads back the target image of the camera"
            }
            FrameError::CreateDirectory(..) | FrameError::Create(..) | FrameError::Encode(..) => {
                "check that the out directory is writable and has free space"
            }
            FrameError::Delay(_) => "keep the ticks per second and per frame below 65536",
        }
    }
}

impl Serialize for FrameError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&failure_line(self))
    }
}

#[cfg(test)]
mod tests {
    use bevy::asset::RenderAssetUsages;
    use bevy::render::render_resource::{Extent3d, TextureDimension};

    use super::*;

    fn screenshot(format: TextureFormat, data: Vec<u8>) -> Image {
        let size = Extent3d {
            width: 2,
            height: 1,
            depth_or_array_layers: 1,
        };
        Image::new(
            size,
            TextureDimension::D2,
            data,
            format,
            RenderAssetUsages::MAIN_WORLD,
        )
    }

    #[test]
    fn a_screenshot_becomes_rgb_pixels_without_alpha() {
        let image = screenshot(
            TextureFormat::Rgba8UnormSrgb,
            vec![1, 2, 3, 255, 4, 5, 6, 255],
        );
        let frame = Frame::of_screenshot(&image).unwrap();
        assert_eq!(
            frame.pixel(UVec2::new(0, 0)),
            Some(Rgb::from_channels([1, 2, 3]))
        );
        assert_eq!(
            frame.pixel(UVec2::new(1, 0)),
            Some(Rgb::from_channels([4, 5, 6]))
        );
        assert_eq!(frame.pixel(UVec2::new(2, 0)), None);
        assert_eq!(frame.pixel(UVec2::new(0, 1)), None);
    }

    #[test]
    fn a_point_of_the_viewport_lies_in_the_pixel_below_and_right_of_it() {
        assert_eq!(pixel_at(Vec2::new(0.5, 179.9)), Some(UVec2::new(0, 179)));
        assert_eq!(pixel_at(Vec2::new(-0.1, 3.0)), None);
    }

    #[test]
    fn a_screenshot_in_another_format_without_pixels_or_short_of_bytes_is_no_frame() {
        let pixels = vec![1, 2, 3, 255, 4, 5, 6, 255];
        let other = screenshot(TextureFormat::Bgra8UnormSrgb, pixels.clone());
        assert!(matches!(
            Frame::of_screenshot(&other),
            Err(FrameError::Format(TextureFormat::Bgra8UnormSrgb))
        ));
        let mut image = screenshot(TextureFormat::Rgba8UnormSrgb, pixels);
        image.data = None;
        assert!(matches!(
            Frame::of_screenshot(&image),
            Err(FrameError::NoData)
        ));
        image.data = Some(vec![1, 2, 3, 255]);
        assert!(matches!(
            Frame::of_screenshot(&image),
            Err(FrameError::Size { bytes: 4, .. })
        ));
    }

    #[test]
    fn a_recording_short_of_frames_does_not_complete() {
        let directory = std::env::temp_dir().join("ftlproxy-render-support-short-recording");
        std::fs::create_dir_all(&directory).unwrap();
        let size = UVec2::new(1, 1);
        let delay = FrameDelay {
            numerator: 1,
            denominator: 1,
        };
        let path = directory.join("recording.png");
        let mut recording = Recording::create(&path, size, 3, &delay).unwrap();
        let frame = Frame {
            size,
            rgb: vec![1, 2, 3],
        };
        recording.add(&frame).unwrap();
        recording.add(&frame).unwrap();
        assert!(matches!(recording.finish(), Err(FrameError::Encode(..))));
    }

    #[test]
    fn a_failure_shows_in_a_report_with_each_cause_once_and_the_next_step() {
        let error = FrameError::Create(PathBuf::from("/out/a.png"), io::Error::other("disk full"));
        assert_eq!(
            serde_json::to_value(&error).unwrap(),
            format!("cannot create /out/a.png: disk full. {}", error.next_step())
        );
    }
}
