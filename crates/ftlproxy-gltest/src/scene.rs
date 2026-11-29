// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use ftlproxy_compute::{Checked, compare};
use serde::Serialize;

pub const WIDTH: u16 = 128;
pub const HEIGHT: u16 = 96;

const PIXELS: usize = WIDTH as usize * HEIGHT as usize;

pub const BACKGROUND: [u8; 4] = [16, 24, 40, 255];

pub const PALETTE_SIZE: u16 = 4;

#[derive(Clone, Copy)]
pub enum Shading {
    Flat([u8; 4]),
    Texture,
    Gradient,
}

pub struct Quad {
    pub left: u16,
    pub bottom: u16,
    pub right: u16,
    pub top: u16,
    pub depth: f32,
    pub shading: Shading,
}

pub const QUADS: [Quad; 3] = [
    Quad {
        left: 48,
        bottom: 36,
        right: 112,
        top: 84,
        depth: 0.25,
        shading: Shading::Flat([230, 80, 40, 255]),
    },
    Quad {
        left: 16,
        bottom: 12,
        right: 80,
        top: 60,
        depth: 0.5,
        shading: Shading::Texture,
    },
    Quad {
        left: 8,
        bottom: 6,
        right: 120,
        top: 90,
        depth: 0.9,
        shading: Shading::Gradient,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Pixel {
    x: u16,
    y: u16,
}

impl Pixel {
    fn all() -> impl Iterator<Item = Pixel> {
        (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| Pixel { x, y }))
    }

    fn index(self) -> usize {
        usize::from(self.y) * usize::from(WIDTH) + usize::from(self.x)
    }
}

impl Quad {
    fn pixels(&self) -> impl Iterator<Item = Pixel> {
        (self.bottom..self.top).flat_map(|y| (self.left..self.right).map(move |x| Pixel { x, y }))
    }

    fn shade(&self, pixel: Pixel) -> [u8; 4] {
        match self.shading {
            Shading::Flat(color) => color,
            Shading::Texture => palette_texel(
                (pixel.x - self.left) * PALETTE_SIZE / (self.right - self.left),
                (pixel.y - self.bottom) * PALETTE_SIZE / (self.top - self.bottom),
            ),
            Shading::Gradient => [
                u8::try_from(pixel.x * 2).expect("a gradient red below 256"),
                u8::try_from(pixel.y * 2).expect("a gradient green below 256"),
                96,
                255,
            ],
        }
    }
}

fn palette_texel(column: u16, row: u16) -> [u8; 4] {
    let channel = |value: u16| u8::try_from(value).expect("a palette channel below 256");
    [
        channel(40 + 60 * column),
        channel(40 + 60 * row),
        channel(220 - 30 * (column + row)),
        255,
    ]
}

#[must_use]
pub fn palette() -> Vec<[u8; 4]> {
    (0..PALETTE_SIZE)
        .flat_map(|row| (0..PALETTE_SIZE).map(move |column| palette_texel(column, row)))
        .collect()
}

#[derive(Clone)]
pub struct Image(Box<[[u8; 4]; PIXELS]>);

impl Image {
    /// # Panics
    ///
    /// Never: `pixels` has `PIXELS` elements.
    #[must_use]
    pub fn filled(color: [u8; 4]) -> Image {
        let pixels = vec![color; PIXELS];
        Image(pixels.try_into().expect("a vector of PIXELS pixels"))
    }

    #[must_use]
    pub fn pixel(&self, pixel: Pixel) -> [u8; 4] {
        self.0[pixel.index()]
    }

    fn set(&mut self, pixel: Pixel, color: [u8; 4]) {
        self.0[pixel.index()] = color;
    }

    fn pixels(&self) -> impl Iterator<Item = (Pixel, [u8; 4])> {
        Pixel::all().zip(self.0.iter().copied())
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        self.0.as_flattened_mut()
    }

    fn rows_top_first(&self) -> impl Iterator<Item = &[[u8; 4]]> {
        self.0.rchunks(usize::from(WIDTH))
    }

    /// # Errors
    ///
    /// Fails when the file cannot be written.
    pub fn write_png(&self, path: &Path) -> Result<(), png::EncodingError> {
        let mut encoder = png::Encoder::new(
            BufWriter::new(File::create(path)?),
            u32::from(WIDTH),
            u32::from(HEIGHT),
        );
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        let bytes: Vec<u8> = (self.rows_top_first())
            .flat_map(<[[u8; 4]]>::as_flattened)
            .copied()
            .collect();
        writer.write_image_data(&bytes)?;
        writer.finish()
    }
}

#[must_use]
pub fn reference() -> Image {
    let mut image = Image::filled(BACKGROUND);
    let mut depths = vec![1.0_f32; PIXELS];
    for quad in &QUADS {
        for pixel in quad.pixels() {
            let depth = &mut depths[pixel.index()];
            if quad.depth < *depth {
                *depth = quad.depth;
                image.set(pixel, quad.shade(pixel));
            }
        }
    }
    image
}

#[must_use]
pub fn check(image: &Image, expected: &Image) -> Checked<Pixel, [u8; 4]> {
    compare(image.pixels(), |pixel| expected.pixel(pixel))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::io::BufReader;

    use ftlproxy_compute::{Comparison, Mismatch};

    use super::*;

    fn covers(quad: &Quad, pixel: Pixel) -> bool {
        (quad.left..quad.right).contains(&pixel.x) && (quad.bottom..quad.top).contains(&pixel.y)
    }

    #[test]
    fn each_pixel_shows_the_nearest_rectangle_that_covers_it() {
        let image = reference();
        let quads = &QUADS;
        let mut shown = [false; QUADS.len()];
        for pixel in Pixel::all() {
            let nearest = (quads.iter().enumerate())
                .filter(|(_, quad)| covers(quad, pixel))
                .min_by(|(_, a), (_, b)| a.depth.total_cmp(&b.depth));
            let expected = match nearest {
                Some((index, quad)) => {
                    shown[index] = true;
                    quad.shade(pixel)
                }
                None => BACKGROUND,
            };
            assert_eq!(image.pixel(pixel), expected, "{pixel:?}");
        }
        assert_eq!(shown, [true; QUADS.len()]);
    }

    #[test]
    fn drawing_in_order_without_a_depth_test_gives_another_image() {
        let mut painted = Image::filled(BACKGROUND);
        for quad in &QUADS {
            for pixel in quad.pixels() {
                painted.set(pixel, quad.shade(pixel));
            }
        }
        assert!(!check(&painted, &reference()).matched());
    }

    #[test]
    fn the_palette_has_a_distinct_texel_for_every_block() {
        let palette = palette();
        let blocks = usize::from(PALETTE_SIZE * PALETTE_SIZE);
        assert_eq!(palette.len(), blocks);
        assert_eq!(palette.iter().collect::<BTreeSet<_>>().len(), blocks);
    }

    #[test]
    fn the_palette_covers_whole_pixels_of_a_textured_rectangle() {
        for quad in QUADS
            .iter()
            .filter(|quad| matches!(quad.shading, Shading::Texture))
        {
            assert_eq!((quad.right - quad.left) % PALETTE_SIZE, 0);
            assert_eq!((quad.top - quad.bottom) % PALETTE_SIZE, 0);
        }
    }

    #[test]
    fn the_check_finds_the_first_pixel_that_differs() {
        let expected = reference();
        assert!(check(&expected, &expected).matched());
        let mut image = expected.clone();
        let (later, earlier) = (Pixel { x: 5, y: 7 }, Pixel { x: 9, y: 3 });
        for pixel in [later, earlier] {
            let [red, green, blue, alpha] = image.pixel(pixel);
            image.set(pixel, [red ^ 0x80, green, blue, alpha]);
        }
        let checked = check(&image, &expected);
        assert_eq!((checked.items, checked.mismatches), (PIXELS, 2));
        assert_eq!(
            checked.first_mismatch,
            Some(Mismatch {
                position: earlier,
                expected: expected.pixel(earlier),
                got: image.pixel(earlier),
            })
        );
    }

    #[test]
    fn the_png_has_the_top_row_first() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("image.png");
        let image = reference();
        image.write_png(&path).unwrap();

        let decoder = png::Decoder::new(BufReader::new(File::open(&path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut bytes = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut bytes).unwrap();
        assert_eq!(
            (info.width, info.height, info.color_type),
            (u32::from(WIDTH), u32::from(HEIGHT), png::ColorType::Rgba)
        );
        let (texels, _) = bytes.as_chunks::<4>();
        for (row, y) in texels.chunks(usize::from(WIDTH)).zip((0..HEIGHT).rev()) {
            for (&got, x) in row.iter().zip(0..WIDTH) {
                assert_eq!(got, image.pixel(Pixel { x, y }), "{x}, {y}");
            }
        }
    }
}
