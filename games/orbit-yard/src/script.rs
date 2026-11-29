// SPDX-License-Identifier: GPL-3.0-only

use bevy::input::ButtonState;
use bevy::input::keyboard::KeyCode;
use serde::Serialize;

use crate::keys::{self, Steer};
use crate::rules::{Controls, Round};

pub(crate) struct Hold {
    key: Steer,
    from: u32,
    until: u32,
}

pub(crate) const SCRIPT: [Hold; 3] = [
    Hold {
        key: Steer::Right,
        from: 20,
        until: 160,
    },
    Hold {
        key: Steer::Up,
        from: 160,
        until: 220,
    },
    Hold {
        key: Steer::Left,
        from: 220,
        until: 320,
    },
];

pub(crate) const SCRIPT_TICKS: u32 = 360;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyAction {
    Press,
    Release,
}

impl From<KeyAction> for ButtonState {
    fn from(action: KeyAction) -> ButtonState {
        match action {
            KeyAction::Press => ButtonState::Pressed,
            KeyAction::Release => ButtonState::Released,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct KeyEvent {
    pub tick: u32,
    pub key: Steer,
    pub action: KeyAction,
}

pub(crate) fn key_events(holds: &[Hold]) -> Vec<KeyEvent> {
    let mut events: Vec<KeyEvent> = (holds.iter())
        .flat_map(|hold| {
            [
                (hold.from, KeyAction::Press),
                (hold.until, KeyAction::Release),
            ]
            .map(|(tick, action)| KeyEvent {
                tick,
                key: hold.key,
                action,
            })
        })
        .collect();
    events.sort_by_key(|event| event.tick);
    events
}

pub(crate) fn simulate(holds: &[Hold], ticks: u32) -> Round {
    let mut round = Round::new();
    for tick in 0..ticks {
        let held = |key: KeyCode| {
            (holds.iter())
                .any(|hold| hold.key.arrow().0 == key && (hold.from..hold.until).contains(&tick))
        };
        round.step(Controls {
            steer: keys::steering(held),
            restart: false,
        });
    }
    round
}

#[cfg(test)]
mod tests {
    use bevy::math::Vec2;

    use super::*;
    use crate::rules::{Outcome, PodIndex, SHIELDS, SHIP_START};

    #[test]
    fn the_script_wins_the_round_after_one_hit() {
        let round = simulate(&SCRIPT, SCRIPT_TICKS);
        assert_eq!(round.outcome(), Outcome::Won);
        assert!(PodIndex::all().into_iter().all(|pod| round.collected(pod)));
        assert_eq!(round.shields(), SHIELDS - 1);
        assert_eq!(round.tick(), SCRIPT_TICKS);
    }

    #[test]
    fn the_same_script_plays_the_same_round() {
        assert_eq!(
            simulate(&SCRIPT, SCRIPT_TICKS),
            simulate(&SCRIPT, SCRIPT_TICKS)
        );
    }

    #[test]
    fn without_keys_the_ship_waits_at_its_start() {
        let round = simulate(&[], SCRIPT_TICKS);
        assert_eq!(
            (round.ship(), round.score(), round.outcome()),
            (SHIP_START, 0, Outcome::Playing)
        );
        assert_eq!(round.velocity(), Vec2::ZERO);
    }

    #[test]
    fn each_hold_is_one_press_and_one_release_in_the_order_of_their_ticks() {
        let events = key_events(&SCRIPT);
        assert_eq!(events.len(), 2 * SCRIPT.len());
        assert!(events.is_sorted_by_key(|event| event.tick));
        assert!(events.iter().all(|event| event.tick < SCRIPT_TICKS));
    }
}
