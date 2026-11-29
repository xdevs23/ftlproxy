// SPDX-License-Identifier: GPL-3.0-only

use bevy::color::Srgba;
use bevy::math::{Vec2, Vec3};
use ftlproxy_render_support::frame::{Frame, Rgb, pixel_at};
use serde::Serialize;

use crate::scene::{self, Probe, Sunlight};

#[derive(Serialize)]
pub struct Measured {
    sunlight: Sunlight,
    point: [f32; 3],
    pixel: Option<[u32; 2]>,
    color: Option<Rgb>,
}

pub(crate) fn measure(
    probes: &[Probe],
    frame: &Frame,
    viewport_of: impl Fn(Vec3) -> Option<Vec2>,
) -> Vec<Measured> {
    (probes.iter())
        .map(|probe| {
            let pixel = viewport_of(probe.point).and_then(pixel_at);
            Measured {
                sunlight: probe.sunlight,
                point: probe.point.to_array(),
                pixel: pixel.map(|pixel| pixel.to_array()),
                color: pixel.and_then(|pixel| frame.pixel(pixel)),
            }
        })
        .collect()
}

pub(crate) fn traced(measured: &[Measured]) -> bool {
    let colors: Option<Vec<(Sunlight, Rgb)>> = (measured.iter())
        .map(|probe| Some((probe.sunlight, probe.color?)))
        .collect();
    let Some(colors) = colors else {
        return false;
    };
    let colors_of = |sunlight| {
        (colors.iter())
            .filter(move |(of, _)| *of == sunlight)
            .map(|(_, color)| *color)
    };
    let brightest_umbra = colors_of(Sunlight::Umbra).map(Rgb::brightest).max();
    let darkest_lit = colors_of(Sunlight::Lit).map(Rgb::darkest).min();
    (brightest_umbra.zip(darkest_lit))
        .is_some_and(|(umbra, lit)| linear(umbra) < scene::umbra_share() * linear(lit))
}

fn linear(channel: u8) -> f32 {
    Srgba::gamma_function(f32::from(channel) / f32::from(u8::MAX))
}

#[cfg(test)]
pub(crate) mod tests {
    use bevy::asset::RenderAssetUsages;
    use bevy::image::Image;
    use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

    use super::*;

    fn probe(sunlight: Sunlight, color: Option<[u8; 3]>) -> Measured {
        Measured {
            sunlight,
            point: [0.0; 3],
            pixel: color.map(|_| [0, 0]),
            color: color.map(Rgb::from_channels),
        }
    }

    pub(crate) fn shown(umbra: [u8; 3], lit: [u8; 3]) -> Vec<Measured> {
        vec![
            probe(Sunlight::Umbra, Some(umbra)),
            probe(Sunlight::Lit, Some(lit)),
        ]
    }

    #[test]
    fn a_frame_shows_the_shadow_when_the_umbra_is_darker_in_every_channel() {
        let measured = [
            probe(Sunlight::Umbra, Some([60, 20, 5])),
            probe(Sunlight::Umbra, Some([40, 30, 10])),
            probe(Sunlight::Lit, Some([197, 197, 196])),
            probe(Sunlight::Lit, Some([200, 191, 199])),
        ];
        assert!(traced(&measured));
        assert!(traced(&shown([0, 0, 0], [197, 197, 197])));
    }

    #[test]
    fn a_frame_does_not_show_the_shadow_when_the_umbra_is_brighter_than_the_scene_allows() {
        assert!(!traced(&shown([196, 196, 196], [197, 197, 197])));
        assert!(!traced(&shown([2, 2, 2], [3, 3, 3])));
        let measured = [
            probe(Sunlight::Umbra, Some([60, 20, 5])),
            probe(Sunlight::Lit, Some([197, 60, 197])),
        ];
        assert!(!traced(&measured));
    }

    #[test]
    fn a_frame_without_a_probe_or_without_either_sunlight_does_not_show_the_shadow() {
        let unseen = [
            probe(Sunlight::Umbra, None),
            probe(Sunlight::Lit, Some([197, 197, 197])),
        ];
        assert!(!traced(&unseen));
        assert!(!traced(&[probe(Sunlight::Lit, Some([197, 197, 197]))]));
    }

    #[test]
    fn a_probe_shows_the_color_of_the_pixel_at_its_point_of_the_viewport() {
        let size = Extent3d {
            width: 2,
            height: 1,
            depth_or_array_layers: 1,
        };
        let image = Image::new(
            size,
            TextureDimension::D2,
            vec![1, 2, 3, 255, 4, 5, 6, 255],
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::MAIN_WORLD,
        );
        let frame = Frame::of_screenshot(&image).unwrap();
        let probes = [
            Probe {
                point: Vec3::X,
                sunlight: Sunlight::Lit,
            },
            Probe {
                point: Vec3::Y,
                sunlight: Sunlight::Umbra,
            },
        ];
        let viewport_of = |point: Vec3| (point == Vec3::X).then_some(Vec2::new(1.5, 0.5));
        let measured = measure(&probes, &frame, viewport_of);
        assert_eq!(measured[0].pixel, Some([1, 0]));
        assert_eq!(measured[0].color, Some(Rgb::from_channels([4, 5, 6])));
        assert_eq!((measured[1].pixel, measured[1].color), (None, None));
    }
}
