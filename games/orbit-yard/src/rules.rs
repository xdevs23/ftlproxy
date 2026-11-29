// SPDX-License-Identifier: GPL-3.0-only

use std::f32::consts::{PI, TAU};

use bevy::math::Vec2;

const TICK_RATE: u16 = 60;
pub(crate) const TICKS_PER_SECOND: u32 = TICK_RATE as u32;

pub(crate) const YARD: Vec2 = Vec2::new(300.0, 150.0);

pub(crate) const SHIP_START: Vec2 = Vec2::new(-260.0, -110.0);
pub(crate) const SHIP_RADIUS: f32 = 10.0;
const SHIP_SPEED: f32 = 220.0;
const SHIP_RESPONSE: f32 = 8.0;
const KNOCKBACK: f32 = 160.0;
const RECOVERY_TICKS: u32 = 90;
const BLINK_TICKS: u32 = 4;

pub(crate) const POD_RADIUS: f32 = 7.0;
pub(crate) const PODS: [Vec2; 6] = [
    Vec2::new(-180.0, -110.0),
    Vec2::new(-40.0, -112.0),
    Vec2::new(120.0, -116.0),
    Vec2::new(216.0, 0.0),
    Vec2::new(150.0, 100.0),
    Vec2::new(-60.0, 100.0),
];
const POD_POINTS: u32 = 100;

pub(crate) const SHIELDS: u8 = 3;
const SHIELD_POINTS: u32 = 250;

pub(crate) const DEBRIS_RADIUS: f32 = 12.0;

pub(crate) struct Orbit {
    pub radius: f32,
    start: f32,
    turn: f32,
}

pub(crate) const DEBRIS: [Orbit; 4] = [
    Orbit {
        radius: 70.0,
        start: 0.0,
        turn: 0.02,
    },
    Orbit {
        radius: 70.0,
        start: PI,
        turn: 0.02,
    },
    Orbit {
        radius: 125.0,
        start: 0.5,
        turn: -0.012,
    },
    Orbit {
        radius: 125.0,
        start: 0.5 + PI,
        turn: -0.012,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PodIndex(usize);

impl PodIndex {
    pub fn all() -> [PodIndex; PODS.len()] {
        std::array::from_fn(PodIndex)
    }

    pub fn position(self) -> Vec2 {
        PODS[self.0]
    }
}

impl From<PodIndex> for usize {
    fn from(pod: PodIndex) -> usize {
        pod.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShieldIndex(usize);

impl ShieldIndex {
    pub fn all() -> [ShieldIndex; SHIELDS as usize] {
        std::array::from_fn(ShieldIndex)
    }
}

impl From<ShieldIndex> for usize {
    fn from(shield: ShieldIndex) -> usize {
        shield.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DebrisIndex(usize);

impl DebrisIndex {
    pub fn all() -> [DebrisIndex; DEBRIS.len()] {
        std::array::from_fn(DebrisIndex)
    }
}

impl From<DebrisIndex> for usize {
    fn from(piece: DebrisIndex) -> usize {
        piece.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Controls {
    pub steer: Vec2,
    pub restart: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Playing,
    Won,
    Lost,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Round {
    tick: u32,
    ship: Vec2,
    velocity: Vec2,
    heading: f32,
    steering: bool,
    collected: [bool; PODS.len()],
    shields: u8,
    recovering_until: u32,
    debris: [f32; DEBRIS.len()],
}

impl Round {
    pub(crate) fn new() -> Round {
        Round {
            tick: 0,
            ship: SHIP_START,
            velocity: Vec2::ZERO,
            heading: 0.0,
            steering: false,
            collected: [false; PODS.len()],
            shields: SHIELDS,
            recovering_until: 0,
            debris: DEBRIS.map(|orbit| orbit.start),
        }
    }

    pub(crate) fn step(&mut self, controls: Controls) {
        if controls.restart && self.outcome() != Outcome::Playing {
            *self = Round::new();
            return;
        }
        self.tick += 1;
        for (angle, orbit) in self.debris.iter_mut().zip(&DEBRIS) {
            *angle = (*angle + orbit.turn).rem_euclid(TAU);
        }
        self.steering = false;
        if self.outcome() != Outcome::Playing {
            return;
        }
        self.steering = controls.steer.length_squared() > 0.0;
        self.fly(controls.steer);
        self.collect_pods();
        self.meet_debris();
    }

    pub(crate) fn tick(&self) -> u32 {
        self.tick
    }

    pub(crate) fn ship(&self) -> Vec2 {
        self.ship
    }

    pub(crate) fn velocity(&self) -> Vec2 {
        self.velocity
    }

    pub(crate) fn heading(&self) -> f32 {
        self.heading
    }

    pub(crate) fn steering(&self) -> bool {
        self.steering
    }

    pub(crate) fn collected(&self, pod: PodIndex) -> bool {
        self.collected[pod.0]
    }

    pub(crate) fn shields(&self) -> u8 {
        self.shields
    }

    pub(crate) fn shield_left(&self, shield: ShieldIndex) -> bool {
        shield.0 < usize::from(self.shields)
    }

    pub(crate) fn debris_angle(&self, piece: DebrisIndex) -> f32 {
        self.debris[piece.0]
    }

    pub(crate) fn debris_position(&self, piece: DebrisIndex) -> Vec2 {
        Vec2::from_angle(self.debris[piece.0]) * DEBRIS[piece.0].radius
    }

    pub(crate) fn outcome(&self) -> Outcome {
        if self.collected.iter().all(|collected| *collected) {
            Outcome::Won
        } else if self.shields == 0 {
            Outcome::Lost
        } else {
            Outcome::Playing
        }
    }

    pub(crate) fn score(&self) -> u32 {
        let pods: u32 = self
            .collected
            .iter()
            .map(|&collected| u32::from(collected))
            .sum();
        let shields = match self.outcome() {
            Outcome::Won => u32::from(self.shields),
            Outcome::Playing | Outcome::Lost => 0,
        };
        pods * POD_POINTS + shields * SHIELD_POINTS
    }

    pub(crate) fn ship_visible(&self) -> bool {
        (self.recovering_until.checked_sub(self.tick))
            .is_none_or(|left| (left / BLINK_TICKS).is_multiple_of(2))
    }

    fn fly(&mut self, steer: Vec2) {
        let seconds = f32::from(TICK_RATE).recip();
        self.velocity += (steer * SHIP_SPEED - self.velocity) * (SHIP_RESPONSE * seconds);
        self.ship += self.velocity * seconds;
        let limit = YARD - Vec2::splat(SHIP_RADIUS);
        self.velocity = Vec2::select(self.ship.abs().cmpgt(limit), Vec2::ZERO, self.velocity);
        self.ship = self.ship.clamp(-limit, limit);
        if self.velocity.length_squared() > 1.0 {
            self.heading = self.velocity.to_angle();
        }
    }

    fn collect_pods(&mut self) {
        for (collected, pod) in self.collected.iter_mut().zip(PODS) {
            if self.ship.distance(pod) < SHIP_RADIUS + POD_RADIUS {
                *collected = true;
            }
        }
    }

    fn meet_debris(&mut self) {
        if self.tick < self.recovering_until {
            return;
        }
        let hit = (DebrisIndex::all().into_iter())
            .map(|piece| self.debris_position(piece))
            .find(|debris| self.ship.distance(*debris) < SHIP_RADIUS + DEBRIS_RADIUS);
        if let Some(debris) = hit {
            self.shields -= 1;
            self.recovering_until = self.tick + RECOVERY_TICKS;
            let away = (self.ship - debris).normalize_or(debris.normalize());
            self.velocity = away * KNOCKBACK;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steer(x: f32, y: f32) -> Controls {
        Controls {
            steer: Vec2::new(x, y),
            restart: false,
        }
    }

    #[test]
    fn steering_moves_the_ship_and_the_border_stops_it() {
        let mut round = Round::new();
        for _ in 0..30 {
            round.step(steer(1.0, 0.0));
        }
        assert!(round.ship.x > SHIP_START.x + 50.0);
        assert!(round.steering);
        for _ in 0..200 {
            round.step(steer(0.0, -1.0));
        }
        let border = Vec2::new(0.0, SHIP_RADIUS - YARD.y);
        assert_eq!(round.ship * Vec2::Y, border);
        assert_eq!(round.velocity * Vec2::Y, Vec2::ZERO);
    }

    #[test]
    fn touching_a_pod_collects_it_once() {
        let mut round = Round::new();
        round.ship = PODS[0] - Vec2::new(SHIP_RADIUS + POD_RADIUS - 1.0, 0.0);
        round.step(Controls::default());
        round.step(Controls::default());
        assert_eq!(round.collected, [true, false, false, false, false, false]);
        assert_eq!(round.score(), POD_POINTS);
    }

    #[test]
    fn debris_breaks_one_shield_and_then_passes_through_while_the_ship_recovers() {
        let mut round = Round::new();
        let next_debris = Vec2::from_angle(DEBRIS[0].start + DEBRIS[0].turn) * DEBRIS[0].radius;
        round.ship = next_debris;
        round.step(Controls::default());
        assert_eq!(round.shields, SHIELDS - 1);
        assert!(round.velocity.length() > 0.0);
        round.ship = round.debris_position(DebrisIndex(0));
        round.step(Controls::default());
        assert_eq!(round.shields, SHIELDS - 1);
        assert!(!(0..BLINK_TICKS * 2).all(|_| {
            round.step(Controls::default());
            round.ship_visible()
        }));
    }

    #[test]
    fn the_round_is_lost_without_shields_and_ignores_the_pilot_until_a_restart() {
        let mut round = Round::new();
        round.shields = 1;
        round.ship = Vec2::from_angle(DEBRIS[0].start + DEBRIS[0].turn) * DEBRIS[0].radius;
        round.step(Controls::default());
        assert_eq!(round.outcome(), Outcome::Lost);
        let ended = round.clone();
        round.step(steer(1.0, 0.0));
        assert_eq!(
            (round.ship, round.score(), round.tick),
            (ended.ship, ended.score(), ended.tick + 1)
        );
        assert!(!round.steering);
        round.step(Controls {
            restart: true,
            ..Controls::default()
        });
        assert_eq!(round, Round::new());
    }

    #[test]
    fn collecting_every_pod_wins_with_points_for_the_shields_left() {
        let mut round = Round::new();
        round.collected = [true, true, true, true, true, false];
        round.ship = PODS[5];
        round.step(Controls::default());
        assert_eq!(round.outcome(), Outcome::Won);
        let pods = u32::try_from(PODS.len()).unwrap();
        assert_eq!(
            round.score(),
            pods * POD_POINTS + u32::from(SHIELDS) * SHIELD_POINTS
        );
    }

    #[test]
    fn a_restart_while_playing_changes_nothing() {
        let mut round = Round::new();
        round.step(Controls {
            restart: true,
            ..Controls::default()
        });
        assert_eq!(round.tick, 1);
    }
}
