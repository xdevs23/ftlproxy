// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod game;
mod input;
mod keys;
mod palette;
mod probe;
mod recorder;
mod report;
mod rules;
mod scene;
mod script;
mod verify;

use std::path::PathBuf;

use bevy::camera::RenderTarget;
use bevy::prelude::*;
use clap::Parser;
use ftlproxy_render_support::backend::{self, Backend};

use crate::game::GamePlugins;

#[derive(Parser)]
enum Command {
    /// Plays the game in a window.
    Play {
        /// The backend to render with. Without it, wgpu picks one.
        #[arg(long)]
        backend: Option<Backend>,
    },
    /// Plays the scripted round offscreen and checks the rendered frames.
    Verify {
        #[arg(long)]
        backend: Backend,
        /// The directory for the frames and the recording.
        #[arg(long)]
        out: PathBuf,
    },
}

fn main() -> AppExit {
    match Command::parse() {
        Command::Play { backend } => play(backend),
        Command::Verify { backend, out } => verify::run(backend, &out),
    }
}

fn play(backend: Option<Backend>) -> AppExit {
    let window = WindowPlugin {
        primary_window: Some(Window {
            title: "Orbit Yard".to_owned(),
            resolution: (1280, 720).into(),
            ..default()
        }),
        ..default()
    };
    App::new()
        .add_plugins((
            DefaultPlugins
                .set(window)
                .set(backend::render_plugin(backend)),
            GamePlugins,
        ))
        .add_systems(Startup, |mut commands: Commands| {
            let _camera = commands.spawn(scene::yard_camera(RenderTarget::default()));
        })
        .run()
}
