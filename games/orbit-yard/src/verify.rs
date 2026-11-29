// SPDX-License-Identifier: GPL-3.0-only

use std::mem;
use std::path::Path;

use bevy::ecs::system::SystemParam;
use bevy::input::InputSystems;
use bevy::input::keyboard::KeyboardInput;
use bevy::prelude::*;
use bevy::render::renderer::RenderAdapterInfo;
use bevy::render::view::screenshot::ScreenshotCaptured;
use bevy::render::{ExtractSchedule, RenderApp};
use bevy::sprite_render::PreparedMaterial2d;
use bevy::time::TimeUpdateStrategy;
use bevy::winit::WinitPlugin;
use ftlproxy_causes::print_failure;
use ftlproxy_render_support::adapter::Adapter;
use ftlproxy_render_support::backend::Backend;
use ftlproxy_render_support::check::CheckResult;
use ftlproxy_render_support::frame::Frame;
use ftlproxy_render_support::offscreen::{self, Preparation, Target};
use ftlproxy_render_support::report::end_run;

use crate::game::{Game, GamePlugins};
use crate::probe;
use crate::recorder::{CAPTURE_EVERY, FRAMES, Recorder};
use crate::report::{self, ExpectedRounds, FrameReport, Observed, Report, RoundReport, RunEnd};
use crate::rules::{Round, TICKS_PER_SECOND};
use crate::scene::{self, VIEW_PIXELS};
use crate::script::{self, KeyEvent, SCRIPT, SCRIPT_TICKS};

const PROGRAM: &str = env!("CARGO_BIN_NAME");

pub(crate) fn run(backend: Backend, out: &Path) -> AppExit {
    let recorder = match Recorder::create(out, VIEW_PIXELS, FRAMES) {
        Ok(recorder) => recorder,
        Err(error) => {
            print_failure(PROGRAM, &error);
            return AppExit::error();
        }
    };
    let mut app = App::new();
    let _configured = app
        .add_plugins((
            offscreen::plugins(backend).disable::<WinitPlugin>(),
            GamePlugins,
        ))
        .add_message::<SceneReady>()
        .insert_resource(TimeUpdateStrategy::FixedTimesteps(1))
        .insert_resource(RequestedBackend(backend))
        .insert_resource(recorder)
        .insert_resource(ExpectedRounds::simulate())
        .insert_resource(Script {
            events: script::key_events(&SCRIPT),
            pressed: 0,
        })
        .init_resource::<Captures>()
        .add_systems(Startup, spawn_target)
        .add_systems(PreUpdate, press_scripted_keys.before(InputSystems))
        .add_systems(Update, (capture, pace, finish).chain());
    let _render = (app.sub_app_mut(RenderApp)).add_systems(ExtractSchedule, send_scene_ready);
    app.run()
}

#[derive(Resource)]
struct RequestedBackend(Backend);

#[derive(Resource)]
struct Script {
    events: Vec<KeyEvent>,
    pressed: usize,
}

#[derive(Message)]
struct SceneReady;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Preparing,
    Starting,
    Playing,
    Ending,
}

#[derive(Resource, Default)]
struct Captures {
    phase: Phase,
    next_tick: u32,
    in_flight: u32,
    frames: Vec<FrameReport>,
    idle_mismatches: Option<usize>,
}

#[derive(SystemParam)]
struct RunInputs<'w> {
    requested: Res<'w, RequestedBackend>,
    script: Res<'w, Script>,
    expected: Res<'w, ExpectedRounds>,
}

fn spawn_target(
    mut commands: Commands,
    mut images: ResMut<Assets<Image>>,
    mut time: ResMut<Time<Virtual>>,
) {
    let target = Target::create(&mut images, VIEW_PIXELS);
    let _camera = commands.spawn(scene::yard_camera(target.render_target()));
    commands.insert_resource(target);
    time.pause();
}

fn send_scene_ready(mut preparation: Preparation<PreparedMaterial2d>) {
    if !preparation.pipelines_waiting()
        && preparation.scene_on_gpu::<Mesh2d, MeshMaterial2d<ColorMaterial>>()
    {
        preparation.send(SceneReady);
    }
}

fn press_scripted_keys(
    game: Res<Game>,
    mut script: ResMut<Script>,
    mut keyboard: MessageWriter<KeyboardInput>,
) {
    let game = game.into_inner();
    while let Some(event) =
        (script.events.get(script.pressed).copied()).filter(|event| event.tick <= game.tick())
    {
        let (key_code, logical_key) = event.key.arrow();
        let _sent = keyboard.write(KeyboardInput {
            key_code,
            logical_key,
            state: event.action.into(),
            text: None,
            repeat: false,
            window: Entity::PLACEHOLDER,
        });
        script.pressed += 1;
    }
}

fn capture(
    mut commands: Commands,
    game: Res<Game>,
    target: Res<Target>,
    mut camera: Single<&mut Camera>,
    mut scene_ready: MessageReader<SceneReady>,
    mut captures: ResMut<Captures>,
) {
    if captures.phase == Phase::Preparing && !scene_ready.is_empty() {
        captures.phase = Phase::Starting;
    }
    scene_ready.clear();
    let game = game.into_inner();
    let due = matches!(captures.phase, Phase::Starting | Phase::Playing)
        && game.tick() == captures.next_tick;
    let active = captures.phase == Phase::Preparing || due;
    if camera.is_active != active {
        camera.is_active = active;
    }
    if !due {
        return;
    }
    captures.in_flight += 1;
    captures.next_tick += CAPTURE_EVERY;
    if game.tick() == SCRIPT_TICKS {
        captures.phase = Phase::Ending;
    }
    let round = Round::clone(game);
    let _shot = commands.spawn(target.into_inner().screenshot()).observe(
        move |mut screenshot: On<ScreenshotCaptured>,
              view: Single<(&Camera, &GlobalTransform)>,
              expected: Res<ExpectedRounds>,
              mut captures: ResMut<Captures>,
              mut recorder: ResMut<Recorder>| {
            let image = mem::take(&mut screenshot.image);
            let view = view.into_inner();
            record_frame(
                &round,
                &image,
                view,
                &expected,
                &mut captures,
                &mut recorder,
            );
        },
    );
}

fn record_frame(
    round: &Round,
    image: &Image,
    (camera, transform): (&Camera, &GlobalTransform),
    expected: &ExpectedRounds,
    captures: &mut Captures,
    recorder: &mut Recorder,
) {
    captures.in_flight -= 1;
    if captures.phase == Phase::Starting {
        captures.phase = Phase::Playing;
    }
    let frame = match Frame::of_screenshot(image) {
        Ok(frame) => frame,
        Err(error) => {
            recorder.fail(error);
            return;
        }
    };
    let viewport_of = |point: Vec2| camera.world_to_viewport(transform, point.extend(0.0)).ok();
    let mismatches = probe::mismatches(&probe::probes(round), &frame, viewport_of);
    if round.tick() == SCRIPT_TICKS {
        let idle = probe::mismatches(&probe::probes(&expected.idle), &frame, viewport_of);
        captures.idle_mismatches = Some(idle.len());
    }
    captures.frames.push(FrameReport {
        tick: round.tick(),
        file: recorder.frame_file(round.tick()),
        mismatches,
    });
    recorder.add(round.tick(), frame);
}

fn pace(captures: Res<Captures>, mut time: ResMut<Time<Virtual>>) {
    let captures = captures.into_inner();
    if captures.phase == Phase::Playing && captures.in_flight <= 1 {
        time.unpause();
    } else {
        time.pause();
    }
}

fn finish(
    game: Res<Game>,
    adapter: Res<RenderAdapterInfo>,
    inputs: RunInputs,
    mut captures: ResMut<Captures>,
    mut recorder: ResMut<Recorder>,
    mut exit: MessageWriter<AppExit>,
) {
    let ended = captures.phase == Phase::Ending && captures.in_flight == 0;
    if !ended && recorder.failure().is_none() {
        return;
    }
    recorder.finish();
    let RunInputs {
        requested,
        script,
        expected,
    } = inputs;
    let round: &Round = game.into_inner();
    let info = adapter.into_inner();
    captures.frames.sort_by_key(|frame| frame.tick);
    let end = RunEnd::of(recorder.failure());
    let observed = Observed {
        end,
        device_type: info.device_type,
        backend: info.backend,
        requested: requested.0,
        round,
        frames: &captures.frames,
        idle_mismatches: captures.idle_mismatches,
    };
    let checks = report::evaluate(&observed, &expected);
    let passed = end == RunEnd::Completed && checks.iter().all(CheckResult::passed);
    let report = Report {
        adapter: Adapter::detect(info, PROGRAM),
        view: VIEW_PIXELS.to_array(),
        ticks_per_second: TICKS_PER_SECOND,
        capture_every: CAPTURE_EVERY,
        input: &script.events[..script.pressed],
        end: RoundReport::of(round),
        frames: &captures.frames,
        recording: recorder.recording_file(),
        end_reason: end,
        failure: recorder.failure(),
        checks,
        passed,
    };
    end_run(&report, &mut exit);
}
