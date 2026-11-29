// SPDX-License-Identifier: GPL-3.0-only

use std::convert::identity;
use std::time::Duration;

use bevy::app::{PluginGroupBuilder, ScheduleRunnerPlugin};
use bevy::asset::AsAssetId;
use bevy::camera::RenderTarget;
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::render::MainWorld;
use bevy::render::erased_render_asset::ErasedRenderAssets;
use bevy::render::mesh::RenderMesh;
use bevy::render::render_asset::RenderAssets;
use bevy::render::render_resource::{PipelineCache, TextureFormat};
use bevy::render::texture::GpuImage;
use bevy::render::view::screenshot::Screenshot;
use bevy::window::ExitCondition;

use crate::backend::{self, Backend};

#[must_use]
pub fn plugins(backend: Backend) -> PluginGroupBuilder {
    let window = WindowPlugin {
        primary_window: None,
        exit_condition: ExitCondition::DontExit,
        ..default()
    };
    DefaultPlugins
        .set(window)
        .set(backend::render_plugin(Some(backend)))
        .add(ScheduleRunnerPlugin::run_loop(Duration::ZERO))
}

#[derive(Resource)]
pub struct Target(Handle<Image>);

impl Target {
    pub fn create(images: &mut Assets<Image>, size: UVec2) -> Target {
        let image = Image::new_target_texture(size.x, size.y, TextureFormat::Rgba8UnormSrgb, None);
        Target(images.add(image))
    }

    #[must_use]
    pub fn render_target(&self) -> RenderTarget {
        self.0.clone().into()
    }

    #[must_use]
    pub fn screenshot(&self) -> Screenshot {
        Screenshot::image(self.0.clone())
    }
}

#[derive(SystemParam)]
pub struct Preparation<'w, P: Send + Sync + 'static> {
    main_world: ResMut<'w, MainWorld>,
    pipelines: Res<'w, PipelineCache>,
    images: Res<'w, RenderAssets<GpuImage>>,
    meshes: Res<'w, RenderAssets<RenderMesh>>,
    materials: Res<'w, ErasedRenderAssets<P>>,
}

impl<P: Send + Sync + 'static> Preparation<'_, P> {
    #[must_use]
    pub fn pipelines(&self) -> &PipelineCache {
        &self.pipelines
    }

    #[must_use]
    pub fn pipelines_waiting(&self) -> bool {
        self.pipelines.waiting_pipelines().next().is_some()
    }

    pub fn scene_on_gpu<M, Mat>(&mut self) -> bool
    where
        M: Component + AsAssetId<Asset = Mesh>,
        Mat: Component + AsAssetId,
    {
        let Preparation {
            main_world,
            images,
            meshes,
            materials,
            ..
        } = self;
        let target_on_gpu = (main_world.get_resource::<Target>())
            .is_some_and(|target| images.get(target.0.id()).is_some());
        let mut parts = main_world.query::<(&M, &Mat)>();
        let parts_on_gpu = parts.iter(main_world).map(|(mesh, material)| {
            meshes.get(mesh.as_asset_id()).is_some()
                && materials.get(material.as_asset_id()).is_some()
        });
        target_on_gpu && every_part(parts_on_gpu)
    }

    pub fn send<Sent: Message>(&mut self, message: Sent) {
        let _id_unread_as_no_reader_looks_messages_up_by_id =
            self.main_world.write_message(message);
    }
}

fn every_part(on_gpu: impl IntoIterator<Item = bool>) -> bool {
    let mut parts = on_gpu.into_iter().peekable();
    parts.peek().is_some() && parts.all(identity)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scene_is_on_the_gpu_once_each_of_its_parts_is_and_a_scene_without_parts_is_not() {
        assert!(every_part([true, true]));
        assert!(!every_part([true, false]));
        assert!(!every_part([]));
    }
}
