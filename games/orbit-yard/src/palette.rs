// SPDX-License-Identifier: GPL-3.0-only

use bevy::color::Color;
use ftlproxy_render_support::frame::Rgb;

pub(crate) const BACKGROUND: Rgb = Rgb::from_channels([10, 14, 28]);
pub(crate) const STAR: Rgb = Rgb::from_channels([120, 132, 168]);
pub(crate) const ORBIT: Rgb = Rgb::from_channels([30, 42, 70]);
pub(crate) const STATION: Rgb = Rgb::from_channels([44, 62, 96]);
pub(crate) const STATION_CORE: Rgb = Rgb::from_channels([88, 120, 170]);
pub(crate) const DEBRIS: Rgb = Rgb::from_channels([178, 92, 84]);
pub(crate) const FLAME: Rgb = Rgb::from_channels([255, 128, 48]);
pub(crate) const SHIP: Rgb = Rgb::from_channels([96, 220, 255]);
pub(crate) const POD: Rgb = Rgb::from_channels([255, 196, 64]);
pub(crate) const POD_DIM: Rgb = Rgb::from_channels([80, 62, 28]);
pub(crate) const SHIELD: Rgb = Rgb::from_channels([120, 240, 200]);
pub(crate) const SHIELD_DIM: Rgb = Rgb::from_channels([28, 60, 56]);
pub(crate) const BORDER: Rgb = Rgb::from_channels([58, 84, 124]);
pub(crate) const BORDER_WON: Rgb = Rgb::from_channels([72, 224, 140]);
pub(crate) const BORDER_LOST: Rgb = Rgb::from_channels([255, 84, 96]);

const CHECKED: [Rgb; 15] = [
    BACKGROUND,
    STAR,
    ORBIT,
    STATION,
    STATION_CORE,
    DEBRIS,
    FLAME,
    SHIP,
    POD,
    POD_DIM,
    SHIELD,
    SHIELD_DIM,
    BORDER,
    BORDER_WON,
    BORDER_LOST,
];

pub(crate) const SEPARATION: u8 = separation(&CHECKED);

const fn separation(shades: &[Rgb]) -> u8 {
    let mut smallest = u8::MAX;
    let mut first = 0;
    while first < shades.len() {
        let mut second = first + 1;
        while second < shades.len() {
            let (one, other) = (shades[first].channels(), shades[second].channels());
            let mut largest = 0;
            let mut channel = 0;
            while channel < 3 {
                let difference = one[channel].abs_diff(other[channel]);
                if difference > largest {
                    largest = difference;
                }
                channel += 1;
            }
            if largest < smallest {
                smallest = largest;
            }
            second += 1;
        }
        first += 1;
    }
    smallest
}

pub(crate) fn color(rgb: Rgb) -> Color {
    Color::srgb_u8(rgb.red, rgb.green, rgb.blue)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_separation_is_the_largest_channel_difference_of_the_closest_pair() {
        let shades = [[0, 0, 0], [5, 30, 2], [9, 9, 9]].map(Rgb::from_channels);
        assert_eq!(separation(&shades), 9);
        assert_eq!(separation(&[BACKGROUND, BACKGROUND]), 0);
    }
}
