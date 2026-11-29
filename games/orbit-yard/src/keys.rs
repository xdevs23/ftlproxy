// SPDX-License-Identifier: GPL-3.0-only

use bevy::input::keyboard::{Key, KeyCode};
use bevy::math::Vec2;
use serde::Serialize;

pub(crate) const RESTART: KeyCode = KeyCode::Enter;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Steer {
    Up,
    Down,
    Left,
    Right,
}

impl Steer {
    const ALL: [Steer; 4] = [Steer::Up, Steer::Down, Steer::Left, Steer::Right];

    fn direction(self) -> Vec2 {
        match self {
            Steer::Up => Vec2::Y,
            Steer::Down => Vec2::NEG_Y,
            Steer::Left => Vec2::NEG_X,
            Steer::Right => Vec2::X,
        }
    }

    pub(crate) fn arrow(self) -> (KeyCode, Key) {
        match self {
            Steer::Up => (KeyCode::ArrowUp, Key::ArrowUp),
            Steer::Down => (KeyCode::ArrowDown, Key::ArrowDown),
            Steer::Left => (KeyCode::ArrowLeft, Key::ArrowLeft),
            Steer::Right => (KeyCode::ArrowRight, Key::ArrowRight),
        }
    }

    fn letter(self) -> KeyCode {
        match self {
            Steer::Up => KeyCode::KeyW,
            Steer::Down => KeyCode::KeyS,
            Steer::Left => KeyCode::KeyA,
            Steer::Right => KeyCode::KeyD,
        }
    }

    fn keys(self) -> [KeyCode; 2] {
        [self.arrow().0, self.letter()]
    }
}

pub(crate) fn steering(held: impl Fn(KeyCode) -> bool) -> Vec2 {
    (Steer::ALL.into_iter())
        .filter(|steer| steer.keys().into_iter().any(&held))
        .map(Steer::direction)
        .sum::<Vec2>()
        .normalize_or_zero()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steering_of(keys: &[KeyCode]) -> Vec2 {
        steering(|key| keys.contains(&key))
    }

    #[test]
    fn arrows_and_letters_steer_alike_and_diagonals_have_length_one() {
        assert_eq!(steering_of(&[KeyCode::ArrowRight]), Vec2::X);
        assert_eq!(steering_of(&[KeyCode::KeyD]), Vec2::X);
        assert_eq!(
            steering_of(&[KeyCode::KeyW, KeyCode::ArrowLeft]),
            Vec2::new(-1.0, 1.0).normalize()
        );
        assert_eq!(steering_of(&[KeyCode::ArrowUp, KeyCode::KeyW]), Vec2::Y);
    }

    #[test]
    fn opposite_keys_and_other_keys_do_not_steer() {
        assert_eq!(
            steering_of(&[KeyCode::ArrowLeft, KeyCode::KeyD]),
            Vec2::ZERO
        );
        assert_eq!(steering_of(&[KeyCode::Space, RESTART]), Vec2::ZERO);
    }
}
