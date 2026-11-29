// SPDX-License-Identifier: GPL-3.0-only

use bevy::camera::{RenderTarget, ScalingMode};
use bevy::core_pipeline::tonemapping::DebandDither;
use bevy::prelude::*;
use ftlproxy_render_support::frame::Rgb;
use serde::Serialize;

use crate::game::Game;
use crate::palette;
use crate::rules::{
    DEBRIS, DEBRIS_RADIUS, DebrisIndex, Outcome, POD_RADIUS, PODS, PodIndex, Round, SHIELDS,
    SHIP_RADIUS, ShieldIndex, YARD,
};

pub(crate) const VIEW_PIXELS: UVec2 = UVec2::new(640, 360);

const POD_PIPS: [Vec2; PODS.len()] = row(Vec2::new(-296.0, 167.0), 14.0);
const SHIELD_PIPS: [Vec2; SHIELDS as usize] = row(Vec2::new(296.0, 167.0), -14.0);
const POD_PIP_SIZE: f32 = 8.0;
const SHIELD_PIP_RADIUS: f32 = 5.0;
const BORDER_WIDTH: f32 = 4.0;

const STATION_RADIUS: f32 = 26.0;
const STATION_CORE_RADIUS: f32 = 12.0;

const NOSE: f32 = SHIP_RADIUS + 3.0;
const TAIL: f32 = 1.0 - SHIP_RADIUS;
const HULL_HALF_WIDTH: f32 = 8.0;
const FLAME_HALF_WIDTH: f32 = 4.0;
const FLAME_LENGTH: f32 = 11.0;
pub(crate) const SHIP_REACH: f32 = FLAME_LENGTH - TAIL;
const _: () = assert!(
    NOSE <= SHIP_REACH
        && TAIL * TAIL + HULL_HALF_WIDTH * HULL_HALF_WIDTH <= SHIP_REACH * SHIP_REACH
);

const STAR_COUNT: usize = 90;
const RANQD1_MULTIPLIER: u32 = 1_664_525;
const RANQD1_INCREMENT: u32 = 1_013_904_223;

const TUMBLE_PER_RADIAN: f32 = 3.0;

mod depth {
    pub(crate) const STARS: f32 = 0.0;
    pub(crate) const ORBITS: f32 = 1.0;
    pub(crate) const STATION: f32 = 2.0;
    pub(crate) const DEBRIS: f32 = 3.0;
    pub(crate) const FLAME: f32 = 4.0;
    pub(crate) const PODS: f32 = 5.0;
    pub(crate) const SHIP: f32 = 6.0;
    pub(crate) const PIPS: f32 = 7.0;
}

const fn row<const N: usize>(start: Vec2, step: f32) -> [Vec2; N] {
    let mut points = [start; N];
    let mut index = 1;
    while index < N {
        points[index] = Vec2::new(points[index - 1].x + step, start.y);
        index += 1;
    }
    points
}

pub(crate) struct ScenePlugin;

impl Plugin for ScenePlugin {
    fn build(&self, app: &mut App) {
        let _configured = app
            .insert_resource(ClearColor(palette::color(palette::BACKGROUND)))
            .add_systems(Startup, spawn_scene)
            .add_systems(Update, (show_ship, show_debris, show_pods, show_lamps));
    }
}

pub(crate) fn yard_camera(target: RenderTarget) -> impl Bundle {
    let view = VIEW_PIXELS.as_vec2();
    (
        Camera2d,
        target,
        DebandDither::Disabled,
        Projection::Orthographic(OrthographicProjection {
            scaling_mode: ScalingMode::AutoMin {
                min_width: view.x,
                min_height: view.y,
            },
            ..OrthographicProjection::default_2d()
        }),
    )
}

#[derive(Component)]
enum ShipPart {
    Hull,
    Flame,
}

#[derive(Component)]
struct Debris(DebrisIndex);

#[derive(Component)]
struct Pod(PodIndex);

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

impl Side {
    const ALL: [Side; 4] = [Side::Top, Side::Bottom, Side::Left, Side::Right];

    fn middle(self) -> Vec2 {
        let middle = YARD + Vec2::splat(BORDER_WIDTH / 2.0);
        match self {
            Side::Top => Vec2::new(0.0, middle.y),
            Side::Bottom => Vec2::new(0.0, -middle.y),
            Side::Left => Vec2::new(-middle.x, 0.0),
            Side::Right => Vec2::new(middle.x, 0.0),
        }
    }
}

#[derive(Component, Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Lamp {
    Pod(PodIndex),
    Shield(ShieldIndex),
    Border(Side),
}

impl Lamp {
    pub(crate) fn shade(self, round: &Round) -> Rgb {
        match self {
            Lamp::Pod(pod) if round.collected(pod) => palette::POD,
            Lamp::Pod(_) => palette::POD_DIM,
            Lamp::Shield(shield) if round.shield_left(shield) => palette::SHIELD,
            Lamp::Shield(_) => palette::SHIELD_DIM,
            Lamp::Border(_) => match round.outcome() {
                Outcome::Playing => palette::BORDER,
                Outcome::Won => palette::BORDER_WON,
                Outcome::Lost => palette::BORDER_LOST,
            },
        }
    }
}

pub(crate) fn lamp_layout() -> impl Iterator<Item = (Lamp, Vec2)> {
    let pods = (PodIndex::all().into_iter().zip(POD_PIPS)).map(|(pod, pip)| (Lamp::Pod(pod), pip));
    let shields = (ShieldIndex::all().into_iter().zip(SHIELD_PIPS))
        .map(|(shield, pip)| (Lamp::Shield(shield), pip));
    let border = Side::ALL.map(|side| (Lamp::Border(side), side.middle()));
    pods.chain(shields).chain(border)
}

fn spawn_scene(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ColorMaterial>>,
) {
    let mut paint = |shade: Rgb| MeshMaterial2d(materials.add(palette::color(shade)));
    let at = |position: Vec2, depth: f32| Transform::from_translation(position.extend(depth));

    let star = (
        Mesh2d(meshes.add(Rectangle::new(2.0, 2.0))),
        paint(palette::STAR),
    );
    commands.spawn_batch(
        star_positions().map(move |position| (star.clone(), at(position, depth::STARS))),
    );

    let rings = DEBRIS.map(|orbit| {
        let ring = Annulus::new(orbit.radius - 1.0, orbit.radius + 1.0);
        (
            Mesh2d(meshes.add(ring)),
            paint(palette::ORBIT),
            at(Vec2::ZERO, depth::ORBITS),
        )
    });
    commands.spawn_batch(rings);
    commands.spawn_batch([
        (
            Mesh2d(meshes.add(Circle::new(STATION_RADIUS))),
            paint(palette::STATION),
            at(Vec2::ZERO, depth::STATION),
        ),
        (
            Mesh2d(meshes.add(Circle::new(STATION_CORE_RADIUS))),
            paint(palette::STATION_CORE),
            at(Vec2::ZERO, depth::STATION + 0.5),
        ),
    ]);

    let rock = (
        Mesh2d(meshes.add(RegularPolygon::new(DEBRIS_RADIUS, 5))),
        paint(palette::DEBRIS),
    );
    commands.spawn_batch(
        (DebrisIndex::all().into_iter())
            .map(move |piece| (Debris(piece), rock.clone(), Transform::default())),
    );

    let pod = (
        Mesh2d(meshes.add(Rhombus::new(2.0 * POD_RADIUS, 2.0 * POD_RADIUS))),
        paint(palette::POD),
    );
    commands.spawn_batch(
        (PodIndex::all().into_iter())
            .map(move |index| (Pod(index), pod.clone(), at(index.position(), depth::PODS))),
    );

    let hull = Triangle2d::new(
        Vec2::new(NOSE, 0.0),
        Vec2::new(TAIL, HULL_HALF_WIDTH),
        Vec2::new(TAIL, -HULL_HALF_WIDTH),
    );
    let flame = Triangle2d::new(
        Vec2::new(TAIL, FLAME_HALF_WIDTH),
        Vec2::new(TAIL, -FLAME_HALF_WIDTH),
        Vec2::new(TAIL - FLAME_LENGTH, 0.0),
    );
    commands.spawn_batch([
        (
            ShipPart::Hull,
            Mesh2d(meshes.add(hull)),
            paint(palette::SHIP),
        ),
        (
            ShipPart::Flame,
            Mesh2d(meshes.add(flame)),
            paint(palette::FLAME),
        ),
    ]);

    let pod_pip = meshes.add(Rectangle::new(POD_PIP_SIZE, POD_PIP_SIZE));
    let shield_pip = meshes.add(Circle::new(SHIELD_PIP_RADIUS));
    let outer = YARD + Vec2::splat(BORDER_WIDTH);
    let horizontal = meshes.add(Rectangle::new(2.0 * outer.x, BORDER_WIDTH));
    let vertical = meshes.add(Rectangle::new(BORDER_WIDTH, 2.0 * outer.y));
    let start = Round::new();
    let lamps: Vec<_> = lamp_layout()
        .map(|(lamp, position)| {
            let mesh = match lamp {
                Lamp::Pod(_) => pod_pip.clone(),
                Lamp::Shield(_) => shield_pip.clone(),
                Lamp::Border(Side::Top | Side::Bottom) => horizontal.clone(),
                Lamp::Border(Side::Left | Side::Right) => vertical.clone(),
            };
            let material = paint(lamp.shade(&start));
            (lamp, Mesh2d(mesh), material, at(position, depth::PIPS))
        })
        .collect();
    commands.spawn_batch(lamps);
}

fn star_positions() -> impl Iterator<Item = Vec2> {
    let view = VIEW_PIXELS.as_vec2();
    let mut seed: u32 = 0x5eed_0b17;
    let mut next_share_of_view = move || {
        seed = seed
            .wrapping_mul(RANQD1_MULTIPLIER)
            .wrapping_add(RANQD1_INCREMENT);
        let [high, low, ..] = seed.to_be_bytes();
        f32::from(u16::from_be_bytes([high, low])) / 65_536.0
    };
    (0..STAR_COUNT)
        .map(move |_| (Vec2::new(next_share_of_view(), next_share_of_view()) - 0.5) * view)
}

fn visibility_for(visible: bool) -> Visibility {
    if visible {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    }
}

fn show_ship(game: Res<Game>, mut parts: Query<(&ShipPart, &mut Transform, &mut Visibility)>) {
    let game = game.into_inner();
    let rotation = Quat::from_rotation_z(game.heading());
    for (part, mut transform, mut visibility) in &mut parts {
        let (depth, visible) = match part {
            ShipPart::Hull => (depth::SHIP, game.ship_visible()),
            ShipPart::Flame => (depth::FLAME, game.ship_visible() && game.steering()),
        };
        *transform = Transform::from_translation(game.ship().extend(depth)).with_rotation(rotation);
        let _changed = visibility.set_if_neq(visibility_for(visible));
    }
}

fn show_debris(game: Res<Game>, mut debris: Query<(&Debris, &mut Transform)>) {
    let game = game.into_inner();
    for (Debris(piece), mut transform) in &mut debris {
        transform.translation = game.debris_position(*piece).extend(depth::DEBRIS);
        transform.rotation = Quat::from_rotation_z(TUMBLE_PER_RADIAN * game.debris_angle(*piece));
    }
}

fn show_pods(game: Res<Game>, mut pods: Query<(&Pod, &mut Visibility)>) {
    let game = game.into_inner();
    for (Pod(pod), mut visibility) in &mut pods {
        let _changed = visibility.set_if_neq(visibility_for(!game.collected(*pod)));
    }
}

fn show_lamps(
    game: Res<Game>,
    mut materials: ResMut<Assets<ColorMaterial>>,
    lamps: Query<(&Lamp, &MeshMaterial2d<ColorMaterial>)>,
) {
    let game = game.into_inner();
    for (lamp, MeshMaterial2d(handle)) in lamps {
        let color = palette::color(lamp.shade(game));
        if let Some(mut material) = materials.get_mut(handle)
            && material.color != color
        {
            material.color = color;
        }
    }
}
