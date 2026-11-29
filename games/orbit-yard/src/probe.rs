// SPDX-License-Identifier: GPL-3.0-only

use std::f32::consts::SQRT_2;
use std::iter;

use bevy::math::Vec2;
use ftlproxy_render_support::frame::{Frame, Rgb, pixel_at};
use serde::Serialize;

use crate::palette::{self, SEPARATION};
use crate::rules::{DebrisIndex, POD_RADIUS, PodIndex, Round};
use crate::scene::{Lamp, SHIP_REACH, lamp_layout};

const GPU_COLOR_ROUNDING: u8 = 1;
const TOLERANCE: u8 = SEPARATION / 2 - 1;
const _: () = assert!(TOLERANCE > GPU_COLOR_ROUNDING);

const PIXEL_REACH: f32 = SQRT_2;

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Part {
    Ship,
    Pod(PodIndex),
    Debris(DebrisIndex),
    Lamp(Lamp),
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Expected {
    Shade(Rgb),
    NotShade(Rgb),
}

impl Expected {
    fn matches(self, found: Rgb) -> bool {
        let close = |shade: Rgb| {
            (shade.channels().into_iter().zip(found.channels()))
                .all(|(a, b)| a.abs_diff(b) <= TOLERANCE)
        };
        match self {
            Expected::Shade(shade) => close(shade),
            Expected::NotShade(shade) => !close(shade),
        }
    }
}

pub(crate) struct Probe {
    part: Part,
    point: Vec2,
    expected: Expected,
}

#[derive(Debug, Serialize)]
pub(crate) struct Mismatch {
    part: Part,
    pixel: Option<[u32; 2]>,
    expected: Expected,
    found: Option<Rgb>,
}

pub(crate) fn probes(round: &Round) -> Vec<Probe> {
    let ship = Probe {
        part: Part::Ship,
        point: round.ship(),
        expected: if round.ship_visible() {
            Expected::Shade(palette::SHIP)
        } else {
            Expected::NotShade(palette::SHIP)
        },
    };
    let pods = PodIndex::all().into_iter().map(|pod| Probe {
        part: Part::Pod(pod),
        point: pod.position(),
        expected: if round.collected(pod) {
            Expected::NotShade(palette::POD)
        } else {
            Expected::Shade(palette::POD)
        },
    });
    let debris = (DebrisIndex::all().into_iter())
        .map(|piece| (piece, round.debris_position(piece)))
        .filter(|(_, point)| !covered(round, *point))
        .map(|(piece, point)| Probe {
            part: Part::Debris(piece),
            point,
            expected: Expected::Shade(palette::DEBRIS),
        });
    let lamps = lamp_layout().map(|(lamp, point)| Probe {
        part: Part::Lamp(lamp),
        point,
        expected: Expected::Shade(lamp.shade(round)),
    });
    iter::once(ship)
        .chain(pods)
        .chain(debris)
        .chain(lamps)
        .collect()
}

fn covered(round: &Round, point: Vec2) -> bool {
    let ship = round.ship_visible() && round.ship().distance(point) <= SHIP_REACH + PIXEL_REACH;
    let pod = (PodIndex::all().into_iter()).any(|pod| {
        !round.collected(pod) && pod.position().distance(point) <= POD_RADIUS + PIXEL_REACH
    });
    ship || pod
}

pub(crate) fn mismatches(
    probes: &[Probe],
    frame: &Frame,
    viewport_of: impl Fn(Vec2) -> Option<Vec2>,
) -> Vec<Mismatch> {
    (probes.iter())
        .filter_map(|probe| {
            let pixel = viewport_of(probe.point).and_then(pixel_at);
            let found = pixel.and_then(|pixel| frame.pixel(pixel));
            let passed = found.is_some_and(|found| probe.expected.matches(found));
            (!passed).then(|| Mismatch {
                part: probe.part,
                pixel: pixel.map(|pixel| pixel.to_array()),
                expected: probe.expected,
                found,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{PODS, SHIP_START};
    use crate::scene::VIEW_PIXELS;

    #[test]
    fn a_shade_matches_within_the_tolerance_and_a_gone_part_matches_any_other_color() {
        let [red, green, blue] = palette::POD.channels();
        let near = Rgb::from_channels([red - TOLERANCE, green, blue + TOLERANCE]);
        let far = Rgb::from_channels([red, green - TOLERANCE - 1, blue]);
        assert!(Expected::Shade(palette::POD).matches(near));
        assert!(!Expected::Shade(palette::POD).matches(far));
        assert!(!Expected::NotShade(palette::POD).matches(near));
        assert!(Expected::NotShade(palette::POD).matches(palette::BACKGROUND));
    }

    #[test]
    fn the_ship_and_the_pods_not_collected_cover_the_points_they_can_reach() {
        let round = Round::new();
        assert!(covered(&round, SHIP_START + Vec2::new(SHIP_REACH, 0.0)));
        assert!(covered(&round, PODS[0] + Vec2::new(0.0, POD_RADIUS)));
        assert!(!covered(
            &round,
            SHIP_START + Vec2::new(0.0, SHIP_REACH + 2.0)
        ));
        assert!(!covered(&round, Vec2::ZERO));
    }

    #[test]
    fn every_probe_lies_inside_the_view() {
        let half_view = VIEW_PIXELS.as_vec2() / 2.0;
        let probes = probes(&Round::new());
        assert!((probes.iter()).all(|probe| probe.point.abs().cmplt(half_view).all()));
    }

    #[test]
    fn a_mismatch_is_reported_with_its_colors_as_lists_of_channels() {
        let shown = Mismatch {
            part: Part::Pod(PodIndex::all()[2]),
            pixel: Some([12, 34]),
            expected: Expected::Shade(palette::POD),
            found: Some(Rgb::from_channels([1, 2, 3])),
        };
        assert_eq!(
            serde_json::to_string(&shown).unwrap(),
            r#"{"part":{"pod":2},"pixel":[12,34],"expected":{"shade":[255,196,64]},"found":[1,2,3]}"#
        );
        let gone = Mismatch {
            part: Part::Ship,
            pixel: None,
            expected: Expected::NotShade(palette::SHIP),
            found: None,
        };
        assert_eq!(
            serde_json::to_string(&gone).unwrap(),
            r#"{"part":"ship","pixel":null,"expected":{"not_shade":[96,220,255]},"found":null}"#
        );
    }
}
