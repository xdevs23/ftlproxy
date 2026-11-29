// SPDX-License-Identifier: GPL-3.0-only

use std::f32::consts::FRAC_PI_6;

use bevy::camera::{CameraMainTextureUsages, Exposure, RenderTarget};
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::light::light_consts::lux;
use bevy::prelude::*;
use bevy::render::render_resource::TextureUsages;
use bevy::solari::prelude::{RaytracingMesh3d, SolariLighting};
use serde::Serialize;

pub(crate) const VIEW_PIXELS: UVec2 = UVec2::new(640, 360);

const CUBE_HALF_EDGE: f32 = 0.5;
const CUBE_CENTER: Vec3 = Vec3::new(0.0, 1.5, 0.0);
const FLOOR_EDGE: f32 = 8.0;
const SUN_FROM_ZENITH: f32 = FRAC_PI_6;
const CAMERA_AT: Vec3 = Vec3::new(-5.0, 4.0, 2.5);
const CAMERA_LOOKS_AT: Vec3 = Vec3::new(-0.4, 0.6, 0.0);
const FLOOR_COLOR: Color = Color::linear_rgb(0.8, 0.8, 0.8);
const CUBE_COLOR: Color = Color::linear_rgb(0.6, 0.2, 0.05);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Sunlight {
    Umbra,
    Lit,
}

pub(crate) struct Probe {
    pub point: Vec3,
    pub sunlight: Sunlight,
}

pub(crate) fn probes() -> [Probe; 5] {
    let umbra = |offset: f32| Probe {
        point: on_floor_below(CUBE_CENTER + Vec3::Z * offset),
        sunlight: Sunlight::Umbra,
    };
    let lit = |offset: f32| Probe {
        point: on_floor_below(CUBE_CENTER) + Vec3::Z * offset,
        sunlight: Sunlight::Lit,
    };
    let half = CUBE_HALF_EDGE;
    [
        umbra(-half / 2.0),
        umbra(0.0),
        umbra(half / 2.0),
        lit(-2.0 * half),
        lit(2.0 * half),
    ]
}

pub(crate) fn umbra_share() -> f32 {
    brightest_channel(FLOOR_COLOR) * brightest_channel(CUBE_COLOR)
}

fn brightest_channel(color: Color) -> f32 {
    let LinearRgba {
        red, green, blue, ..
    } = color.to_linear();
    red.max(green).max(blue)
}

pub(crate) fn spawn(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    target: RenderTarget,
) {
    let parts = [
        (floor_mesh(), FLOOR_COLOR, Vec3::ZERO),
        (cube_mesh(), CUBE_COLOR, CUBE_CENTER),
    ];
    for (mesh, base_color, center) in parts {
        let mesh = meshes.add(mesh);
        let material = materials.add(StandardMaterial {
            base_color,
            perceptual_roughness: 1.0,
            ..default()
        });
        let _part = commands.spawn((
            Mesh3d(mesh.clone()),
            RaytracingMesh3d(mesh),
            MeshMaterial3d(material),
            Transform::from_translation(center),
        ));
    }
    let _sun = commands.spawn((
        DirectionalLight {
            illuminance: lux::DIRECT_SUNLIGHT,
            shadow_maps_enabled: false,
            ..default()
        },
        Transform::default().looking_to(-toward_sun(), Vec3::Y),
    ));
    let _camera = commands.spawn((
        Camera3d::default(),
        target,
        camera_transform(),
        SolariLighting::default(),
        CameraMainTextureUsages::default().with(TextureUsages::STORAGE_BINDING),
        Msaa::Off,
        Exposure::SUNLIGHT,
        Tonemapping::None,
        DebandDither::Disabled,
    ));
}

fn toward_sun() -> Vec3 {
    Vec3::new(SUN_FROM_ZENITH.sin(), SUN_FROM_ZENITH.cos(), 0.0)
}

fn on_floor_below(point: Vec3) -> Vec3 {
    let sun = toward_sun();
    point - sun * (point.y / sun.y)
}

fn camera_transform() -> Transform {
    Transform::from_translation(CAMERA_AT).looking_at(CAMERA_LOOKS_AT, Vec3::Y)
}

fn floor_mesh() -> Mesh {
    traceable(
        Plane3d::default()
            .mesh()
            .size(FLOOR_EDGE, FLOOR_EDGE)
            .build(),
    )
}

fn cube_mesh() -> Mesh {
    traceable(Cuboid::from_length(2.0 * CUBE_HALF_EDGE).mesh().build())
}

fn traceable(mesh: Mesh) -> Mesh {
    (mesh.with_generated_tangents())
        .expect("a primitive mesh has the positions, normals and UVs that tangents need")
}

#[cfg(test)]
mod tests {
    use bevy::camera::CameraProjection;
    use bevy::light::SunDisk;
    use bevy::mesh::{Indices, PrimitiveTopology};
    use bevy::shape::{Aabb3d, BoundingVolume, RayCast3d};

    use super::*;

    fn cube() -> Aabb3d {
        Aabb3d::new(CUBE_CENTER, Vec3::splat(CUBE_HALF_EDGE))
    }

    fn distance_to(aabb: &Aabb3d, point: Vec3, direction: Vec3) -> Option<f32> {
        let direction = Dir3::new(direction).unwrap();
        RayCast3d::new(point, direction, f32::MAX).aabb_intersection_at(aabb)
    }

    #[test]
    fn the_cube_hides_the_whole_sun_from_the_umbra_and_none_of_it_from_the_lit_floor() {
        let half_angle = (SunDisk::default().angular_size / 2.0).tan();
        let cube = cube();
        for probe in probes() {
            let reach = probe.point.distance(CUBE_CENTER) + Vec3::splat(CUBE_HALF_EDGE).length();
            let departure = Vec3::splat(reach * half_angle);
            match probe.sunlight {
                Sunlight::Umbra => {
                    let core = cube.shrink(departure);
                    assert!(distance_to(&core, probe.point, toward_sun()).is_some());
                }
                Sunlight::Lit => {
                    let around = cube.grow(departure);
                    assert!(distance_to(&around, probe.point, toward_sun()).is_none());
                }
            }
        }
    }

    #[test]
    fn the_camera_sees_every_probe_in_the_view_and_not_behind_the_cube() {
        let view = VIEW_PIXELS.as_vec2();
        let projection = PerspectiveProjection {
            aspect_ratio: view.x / view.y,
            ..default()
        };
        let clip_from_world =
            projection.get_clip_from_view() * camera_transform().to_matrix().inverse();
        for probe in probes() {
            let ndc = clip_from_world.project_point3(probe.point);
            assert!(ndc.x.abs() < 1.0 && ndc.y.abs() < 1.0 && ndc.z > 0.0);
            let sight = probe.point - CAMERA_AT;
            let blocked = distance_to(&cube(), CAMERA_AT, sight);
            assert!(blocked.is_none_or(|distance| distance > sight.length()));
        }
    }

    #[test]
    fn every_mesh_has_the_attributes_and_indices_that_solari_traces() {
        let attributes = [
            Mesh::ATTRIBUTE_POSITION.id,
            Mesh::ATTRIBUTE_NORMAL.id,
            Mesh::ATTRIBUTE_UV_0.id,
            Mesh::ATTRIBUTE_TANGENT.id,
        ];
        for mesh in [floor_mesh(), cube_mesh()] {
            assert!(mesh.enable_raytracing);
            assert_eq!(mesh.primitive_topology(), PrimitiveTopology::TriangleList);
            assert!(matches!(mesh.indices(), Some(Indices::U32(_))));
            assert!(
                mesh.attributes()
                    .map(|(attribute, _)| attribute.id)
                    .eq(attributes)
            );
        }
    }
}
