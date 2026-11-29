// SPDX-License-Identifier: GPL-3.0-only

use bevy::input::InputSystems;
use bevy::prelude::*;

use crate::keys;
use crate::rules::Controls;

#[derive(Resource, Default)]
pub(crate) struct Pilot(pub Controls);

pub(crate) struct ControlsPlugin;

impl Plugin for ControlsPlugin {
    fn build(&self, app: &mut App) {
        let _configured = app
            .init_resource::<Pilot>()
            .add_systems(PreUpdate, read_controls.after(InputSystems));
    }
}

fn read_controls(keyboard: Res<ButtonInput<KeyCode>>, mut pilot: ResMut<Pilot>) {
    let keyboard = keyboard.into_inner();
    pilot.0.steer = keys::steering(|key| keyboard.pressed(key));
    pilot.0.restart |= keyboard.just_pressed(keys::RESTART);
}
