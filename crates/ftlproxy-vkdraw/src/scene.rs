// SPDX-License-Identifier: GPL-3.0-only

use std::ops::Range;

use crate::picture::{Picture, Rgba};

pub(crate) const SIZE: u16 = 256;

pub(crate) const TEXTURE_SIZE: u16 = 8;

const TEXEL_PIXELS: u16 = 16;

pub(crate) const CLEAR: Rgba = [16, 24, 48, 255];

pub(crate) const QUADS: usize = 4;

pub(crate) const QUAD_VERTICES: usize = 6;

const FRAMES: u32 = 8;

pub(crate) fn texel(x: u16, y: u16) -> Rgba {
    let channel = |texel: u16| u8::try_from(16 + 32 * texel).expect("a texel index is below 8");
    let checker = u8::try_from((x + y) % 2).expect("a remainder of 2 is a byte");
    [channel(x), channel(y), 64 + 128 * checker, u8::MAX]
}

pub(crate) fn texture() -> Vec<u8> {
    (0..TEXTURE_SIZE)
        .flat_map(|y| (0..TEXTURE_SIZE).flat_map(move |x| texel(x, y)))
        .collect()
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Fill {
    Flat(Rgba),
    Texture,
}

#[derive(Clone, Debug)]
pub(crate) struct Quad {
    pub columns: Range<u16>,
    pub rows: Range<u16>,
    pub depth: [f32; 2],
    pub fill: Fill,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Vertex {
    pub position: [f32; 3],
    pub uv: [f32; 2],
}

impl Quad {
    pub(crate) fn vertices(&self) -> [Vertex; QUAD_VERTICES] {
        let (left, right) = (self.columns.start, self.columns.end);
        let (top, bottom) = (self.rows.start, self.rows.end);
        let device = |pixel: u16| f32::from(pixel) / f32::from(SIZE / 2) - 1.0;
        let corner = |column: u16, row: u16| {
            let at_left = column == left;
            Vertex {
                position: [
                    device(column),
                    device(row),
                    self.depth[usize::from(!at_left)],
                ],
                uv: [
                    f32::from(u8::from(!at_left)),
                    f32::from(u8::from(row != top)),
                ],
            }
        };
        [
            corner(left, top),
            corner(right, top),
            corner(left, bottom),
            corner(left, bottom),
            corner(right, top),
            corner(right, bottom),
        ]
    }

    fn depth_at(&self, column: u16) -> f32 {
        let width = f32::from(self.columns.end - self.columns.start);
        let along = (f32::from(column) + 0.5 - f32::from(self.columns.start)) / width;
        self.depth[0] + (self.depth[1] - self.depth[0]) * along
    }

    fn color_at(&self, column: u16, row: u16) -> Rgba {
        match self.fill {
            Fill::Flat(color) => color,
            Fill::Texture => texel(
                (column - self.columns.start) / TEXEL_PIXELS,
                (row - self.rows.start) / TEXEL_PIXELS,
            ),
        }
    }
}

pub(crate) fn quads(frame: u32) -> [Quad; QUADS] {
    let shift = u16::try_from(frame % FRAMES).expect("a remainder of 8 is a u16") * 8;
    [
        Quad {
            columns: 96 + shift..192 + shift,
            rows: 96..192,
            depth: [0.25; 2],
            fill: Fill::Flat([240, 160, 32, u8::MAX]),
        },
        Quad {
            columns: 32..160,
            rows: 32..160,
            depth: [0.75; 2],
            fill: Fill::Texture,
        },
        Quad {
            columns: 16..240,
            rows: 192..240,
            depth: [0.5; 2],
            fill: Fill::Flat([48, 192, 96, u8::MAX]),
        },
        Quad {
            columns: 16..240,
            rows: 192..240,
            depth: [0.1, 0.9],
            fill: Fill::Flat([224, 64, 160, u8::MAX]),
        },
    ]
}

pub(crate) fn reference(frame: u32) -> Picture {
    draw_on_cpu(&quads(frame))
}

fn draw_on_cpu(quads: &[Quad]) -> Picture {
    let size = u32::from(SIZE);
    let mut picture = Picture::filled(size, size, CLEAR);
    let mut depths = vec![1.0_f32; usize::from(SIZE) * usize::from(SIZE)];
    for quad in quads {
        for row in quad.rows.clone() {
            for column in quad.columns.clone() {
                let depth = quad.depth_at(column);
                let nearest =
                    &mut depths[usize::from(row) * usize::from(SIZE) + usize::from(column)];
                if depth < *nearest {
                    *nearest = depth;
                    picture.set(column.into(), row.into(), quad.color_at(column, row));
                }
            }
        }
    }
    picture
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    const RED: Rgba = [200, 0, 0, u8::MAX];
    const BLUE: Rgba = [0, 0, 200, u8::MAX];

    fn flat(columns: Range<u16>, depth: [f32; 2], color: Rgba) -> Quad {
        Quad {
            columns,
            rows: 10..20,
            depth,
            fill: Fill::Flat(color),
        }
    }

    #[test]
    fn the_nearer_rectangle_shows_in_whichever_order_they_are_drawn() {
        let near = flat(10..30, [0.25; 2], RED);
        let far = flat(20..40, [0.75; 2], BLUE);
        for picture in [
            draw_on_cpu(&[near.clone(), far.clone()]),
            draw_on_cpu(&[far, near]),
        ] {
            assert_eq!(picture.pixel(15, 15), RED);
            assert_eq!(picture.pixel(25, 15), RED);
            assert_eq!(picture.pixel(35, 15), BLUE);
            assert_eq!(picture.pixel(45, 15), CLEAR);
            assert_eq!(picture.pixel(15, 20), CLEAR);
        }
    }

    #[test]
    fn a_rectangle_at_the_same_depth_does_not_cover_the_one_drawn_before() {
        let picture = draw_on_cpu(&[flat(10..20, [0.5; 2], RED), flat(10..20, [0.5; 2], BLUE)]);
        assert_eq!(picture.pixel(15, 15), RED);
    }

    #[test]
    fn a_tilted_rectangle_shows_only_where_it_is_nearer() {
        let picture = draw_on_cpu(&[flat(10..30, [0.5; 2], RED), flat(10..30, [0.1, 0.9], BLUE)]);
        assert_eq!(picture.pixel(10, 15), BLUE);
        assert_eq!(picture.pixel(19, 15), BLUE);
        assert_eq!(picture.pixel(20, 15), RED);
        assert_eq!(picture.pixel(29, 15), RED);
    }

    #[test]
    fn a_textured_rectangle_shows_each_texel_on_its_square_of_pixels() {
        let textured = Quad {
            columns: 32..160,
            rows: 64..192,
            depth: [0.5; 2],
            fill: Fill::Texture,
        };
        let picture = draw_on_cpu(&[textured]);
        assert_eq!(picture.pixel(32, 64), texel(0, 0));
        assert_eq!(picture.pixel(47, 79), texel(0, 0));
        assert_eq!(picture.pixel(48, 64), texel(1, 0));
        assert_eq!(picture.pixel(159, 191), texel(7, 7));
    }

    #[test]
    fn the_scene_changes_with_each_frame_and_repeats() {
        assert_ne!(reference(0), reference(1));
        assert_eq!(reference(0), reference(FRAMES));
    }

    #[test]
    fn the_rectangles_of_every_frame_lie_inside_the_target() {
        for frame in 0..FRAMES {
            for quad in quads(frame) {
                assert!(quad.columns.start < quad.columns.end && quad.columns.end <= SIZE);
                assert!(quad.rows.start < quad.rows.end && quad.rows.end <= SIZE);
            }
        }
    }

    #[test]
    fn the_corners_of_a_rectangle_sit_on_its_pixel_edges_with_the_depth_of_their_side() {
        let quad = Quad {
            columns: 64..192,
            rows: 0..256,
            depth: [0.2, 0.6],
            fill: Fill::Texture,
        };
        let vertices = quad.vertices();
        assert_eq!(vertices[0].position, [-0.5, -1.0, 0.2]);
        assert_eq!(vertices[0].uv, [0.0, 0.0]);
        assert_eq!(vertices[5].position, [0.5, 1.0, 0.6]);
        assert_eq!(vertices[5].uv, [1.0, 1.0]);
    }

    #[test]
    fn every_texel_has_a_color_of_its_own() {
        let colors: HashSet<Rgba> = (0..TEXTURE_SIZE)
            .flat_map(|y| (0..TEXTURE_SIZE).map(move |x| texel(x, y)))
            .collect();
        assert_eq!(colors.len(), usize::from(TEXTURE_SIZE).pow(2));
        let bytes = texture();
        assert_eq!(bytes.len(), usize::from(TEXTURE_SIZE).pow(2) * 4);
        let start = (2 * usize::from(TEXTURE_SIZE) + 1) * 4;
        assert_eq!(bytes[start..start + 4], texel(1, 2));
    }
}
