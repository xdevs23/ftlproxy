// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod pipeline;
mod report;
mod run;
mod scene;
mod shadow;

use std::mem;
use std::path::PathBuf;

use bevy::asset::UntypedAssetLoadFailedEvent;
use bevy::pbr::PreparedMaterial;
use bevy::prelude::*;
use bevy::render::error_handler::{RenderError, RenderErrorHandler, RenderErrorPolicy};
use bevy::render::renderer::{RenderAdapterInfo, RenderDevice};
use bevy::render::view::screenshot::ScreenshotCaptured;
use bevy::render::{ExtractSchedule, RenderApp};
use bevy::solari::SolariPlugins;
use bevy::solari::scene::RaytracingSceneBindings;
use clap::Parser;
use ftlproxy_causes::print_failure;
use ftlproxy_render_support::adapter::Adapter;
use ftlproxy_render_support::backend::Backend;
use ftlproxy_render_support::frame::{self, Frame};
use ftlproxy_render_support::offscreen::{self, Preparation, Target};
use ftlproxy_render_support::report::end_run;

use crate::pipeline::FailedPipeline;
use crate::report::{End, Report, SolariFeatures};
use crate::run::{Prepared, Progress, Run};
use crate::scene::VIEW_PIXELS;

const IMAGE: &str = "solari.png";

const PROGRAM: &str = env!("CARGO_BIN_NAME");

#[derive(Parser)]
struct Arguments {
    /// The directory for the image.
    #[arg(long)]
    out: PathBuf,
}

fn main() -> AppExit {
    let Arguments { out } = Arguments::parse();
    if let Err(error) = frame::create_directory(&out) {
        print_failure(PROGRAM, &error);
        return AppExit::error();
    }
    let mut app = App::new();
    let _configured = app
        .add_plugins((offscreen::plugins(Backend::Vulkan), SolariPlugins))
        .add_message::<Prepared>()
        .insert_resource(RenderErrorHandler(end_on_render_error))
        .insert_resource(FramePath(out.join(IMAGE)))
        .init_resource::<Run>()
        .add_systems(Startup, set_up)
        .add_systems(Update, (end_on_failed_asset, capture, finish).chain());
    let _render = (app.sub_app_mut(RenderApp)).add_systems(ExtractSchedule, send_prepared);
    app.run()
}

#[derive(Resource)]
struct FramePath(PathBuf);

fn set_up(
    mut commands: Commands,
    device: Res<RenderDevice>,
    mut images: ResMut<Assets<Image>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut run: ResMut<Run>,
) {
    let features = SolariFeatures::of(device.into_inner().features());
    let target = Target::create(&mut images, VIEW_PIXELS);
    if features.complete() {
        let target = target.render_target();
        scene::spawn(&mut commands, &mut meshes, &mut materials, target);
    } else {
        run.end(End::MissingFeatures);
    }
    commands.insert_resource(target);
    commands.insert_resource(features);
}

fn send_prepared(
    mut preparation: Preparation<PreparedMaterial>,
    bindings: Option<Res<RaytracingSceneBindings>>,
) {
    let progress = Progress {
        failed: (preparation.pipelines().pipelines())
            .filter_map(FailedPipeline::of)
            .collect(),
        pipelines_waiting: preparation.pipelines_waiting(),
        scene_on_gpu: preparation.scene_on_gpu::<Mesh3d, MeshMaterial3d<StandardMaterial>>(),
        scene_bound: bindings.is_some_and(|bindings| bindings.bind_group.is_some()),
    };
    if let Some(prepared) = progress.prepared() {
        preparation.send(prepared);
    }
}

fn end_on_failed_asset(
    mut failed: MessageReader<UntypedAssetLoadFailedEvent>,
    mut run: ResMut<Run>,
) {
    for failed in failed.read() {
        run.end(End::from(failed));
    }
}

fn capture(
    mut commands: Commands,
    target: Res<Target>,
    mut prepared: MessageReader<Prepared>,
    mut run: ResMut<Run>,
) {
    let target = target.into_inner();
    for prepared in prepared.read() {
        if run.advance(prepared) {
            let _shot = commands.spawn(target.screenshot()).observe(record_frame);
        }
    }
}

fn record_frame(
    mut screenshot: On<ScreenshotCaptured>,
    view: Single<(&Camera, &GlobalTransform)>,
    path: Res<FramePath>,
    mut run: ResMut<Run>,
) {
    let frame = match Frame::of_screenshot(&mem::take(&mut screenshot.image)) {
        Ok(frame) => frame,
        Err(failure) => {
            run.end(End::FrameUnreadable { failure });
            return;
        }
    };
    let (camera, transform) = view.into_inner();
    let viewport_of = |point| camera.world_to_viewport(transform, point).ok();
    let probes = shadow::measure(&scene::probes(), &frame, viewport_of);
    let path = &path.into_inner().0;
    run.end(match frame.write_png(path) {
        Ok(()) => End::Captured {
            image: path.clone(),
            probes,
        },
        Err(failure) => End::ImageNotWritten { failure, probes },
    });
}

fn end_on_render_error(
    error: &RenderError,
    main_world: &mut World,
    _render_world: &mut World,
) -> RenderErrorPolicy {
    main_world.resource_mut::<Run>().end(End::from(error));
    RenderErrorPolicy::StopRendering
}

fn finish(
    run: Res<Run>,
    adapter: Res<RenderAdapterInfo>,
    features: Res<SolariFeatures>,
    mut exit: MessageWriter<AppExit>,
) {
    let Run::Ended(end) = run.into_inner() else {
        return;
    };
    let info = adapter.into_inner();
    let adapter = Adapter::detect(info, PROGRAM);
    let report = Report::of(adapter, info.device_type, features.into_inner(), end);
    end_run(&report, &mut exit);
}
