// SPDX-License-Identifier: GPL-3.0-only

use bevy::app::PluginGroupBuilder;
use bevy::prelude::*;

use crate::input::{ControlsPlugin, Pilot};
use crate::rules::{Round, TICKS_PER_SECOND};
use crate::scene::ScenePlugin;

#[derive(Resource, Deref)]
pub(crate) struct Game(Round);

pub(crate) struct StepPlugin;

impl Plugin for StepPlugin {
    fn build(&self, app: &mut App) {
        let _configured = app
            .insert_resource(Game(Round::new()))
            .insert_resource(Time::<Fixed>::from_hz(f64::from(TICKS_PER_SECOND)))
            .add_systems(FixedUpdate, advance);
    }
}

fn advance(mut game: ResMut<Game>, mut pilot: ResMut<Pilot>) {
    game.0.step(pilot.0);
    pilot.0.restart = false;
}

pub(crate) struct GamePlugins;

impl PluginGroup for GamePlugins {
    fn build(self) -> PluginGroupBuilder {
        PluginGroupBuilder::start::<GamePlugins>()
            .add(ControlsPlugin)
            .add(StepPlugin)
            .add(ScenePlugin)
    }
}
