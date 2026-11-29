// SPDX-License-Identifier: GPL-3.0-only

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Rgb(pub [u8; 3]);

impl Rgb {
    fn xrgb8888(self) -> [u8; 4] {
        let [red, green, blue] = self.0;
        [blue, green, red, 0]
    }
}

pub(crate) const BACKGROUNDS: [Rgb; 4] = [
    Rgb([0x1d, 0x3b, 0x5c]),
    Rgb([0x2f, 0x8f, 0x5b]),
    Rgb([0x8a, 0x3f, 0xa8]),
    Rgb([0xc8, 0x55, 0x2d]),
];

pub(crate) const MARKER: Rgb = Rgb([0xf2, 0xc8, 0x4b]);

const MARKER_REACH: f64 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Size {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Pixel {
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Position {
    pub x: f64,
    pub y: f64,
}

impl From<Pixel> for Position {
    fn from(pixel: Pixel) -> Position {
        Position {
            x: pixel.x.into(),
            y: pixel.y.into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct State {
    keys: usize,
    clicks: Vec<Position>,
}

impl State {
    pub(crate) fn press_key(&mut self) {
        self.keys += 1;
    }

    pub(crate) fn click(&mut self, at: Position) {
        self.clicks.push(Position {
            x: at.x.round(),
            y: at.y.round(),
        });
    }

    pub(crate) fn color_at(&self, pixel: Pixel) -> Rgb {
        let at = Position::from(pixel);
        let marked =
            (self.clicks.iter()).any(|click| covers(click.x, at.x) && covers(click.y, at.y));
        if marked { MARKER } else { self.background() }
    }

    pub(crate) fn pixels(&self, size: Size) -> Vec<u8> {
        let width = index(size.width);
        let mut pixels = self
            .background()
            .xrgb8888()
            .repeat(width * index(size.height));
        let marker = MARKER.xrgb8888();
        for click in &self.clicks {
            for y in covered(click.y, size.height) {
                for x in covered(click.x, size.width) {
                    let start = (index(y) * width + index(x)) * marker.len();
                    pixels[start..start + marker.len()].copy_from_slice(&marker);
                }
            }
        }
        pixels
    }

    fn background(&self) -> Rgb {
        BACKGROUNDS[self.keys % BACKGROUNDS.len()]
    }
}

fn covers(center: f64, at: f64) -> bool {
    (center - at).abs() <= MARKER_REACH
}

fn covered(center: f64, count: u32) -> impl Iterator<Item = u32> {
    (0..count)
        .skip_while(move |at| !covers(center, (*at).into()))
        .take_while(move |at| covers(center, (*at).into()))
}

fn index(value: u32) -> usize {
    usize::try_from(value).expect("a u32 fits in a usize")
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Action {
    Key,
    Click { at: Pixel },
}

impl Action {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Action::Key => "key",
            Action::Click { .. } => "click",
        }
    }

    pub(crate) fn apply(self, state: &mut State) {
        match self {
            Action::Key => state.press_key(),
            Action::Click { at } => state.click(at.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_cycle_the_background_and_clicks_mark_a_square() {
        let mut state = State::default();
        let corner = Pixel { x: 0, y: 0 };
        assert_eq!(state.color_at(corner), BACKGROUNDS[0]);
        for _ in 0..5 {
            state.press_key();
        }
        assert_eq!(state.color_at(corner), BACKGROUNDS[1]);
        state.click(Position { x: 30.0, y: 2.0 });
        assert_eq!(state.color_at(Pixel { x: 30, y: 2 }), MARKER);
        assert_eq!(state.color_at(Pixel { x: 54, y: 26 }), MARKER);
        assert_eq!(state.color_at(Pixel { x: 55, y: 2 }), BACKGROUNDS[1]);
        assert_eq!(state.color_at(Pixel { x: 30, y: 27 }), BACKGROUNDS[1]);
        assert_eq!(state.color_at(corner), BACKGROUNDS[1]);
    }

    #[test]
    fn a_click_counts_at_the_nearest_pixel() {
        let mut clicked = State::default();
        clicked.click(Position {
            x: 1_023.999_999,
            y: 359.5,
        });
        let mut expected = State::default();
        Action::Click {
            at: Pixel { x: 1024, y: 360 },
        }
        .apply(&mut expected);
        assert_eq!(clicked, expected);
    }

    #[test]
    fn the_pixels_have_the_color_of_the_state_everywhere() {
        let size = Size {
            width: 60,
            height: 40,
        };
        let mut state = State::default();
        state.press_key();
        let square_past_left_and_top_edge = Position { x: 3.0, y: 5.0 };
        let square_past_right_and_bottom_edge = Position { x: 59.0, y: 39.0 };
        state.click(square_past_left_and_top_edge);
        state.click(square_past_right_and_bottom_edge);
        let pixels = state.pixels(size);
        let expected = (0..size.height)
            .flat_map(|y| (0..size.width).map(move |x| Pixel { x, y }))
            .flat_map(|pixel| state.color_at(pixel).xrgb8888())
            .collect::<Vec<_>>();
        assert_eq!(pixels, expected);
        let [red, green, blue] = MARKER.0;
        assert_eq!(pixels[..4], [blue, green, red, 0]);
    }

    #[test]
    fn the_colors_of_the_scene_differ() {
        let colors = [BACKGROUNDS.as_slice(), &[MARKER]].concat();
        for (index, color) in colors.iter().enumerate() {
            assert!(!colors[index + 1..].contains(color));
        }
    }
}
