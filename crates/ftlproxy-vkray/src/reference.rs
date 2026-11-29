// SPDX-License-Identifier: GPL-3.0-only

use crate::compare::{Image, Outcome, Sample};
use crate::scene::{Hit, Scene, Transform};
use crate::vector::Vec3;

pub(crate) fn render(scene: &Scene) -> Image<Sample> {
    let world = World::new(scene);
    let camera = &scene.camera;
    Image::from_fn(camera.width, camera.height, |(x, y)| {
        world.shade(&world.primary_ray(x, y))
    })
}

#[derive(Clone, Copy, Debug)]
struct Ray {
    origin: Vec3,
    direction: Vec3,
    t_min: f64,
    t_max: f64,
}

impl Ray {
    fn at(&self, t: f64) -> Vec3 {
        self.origin + self.direction * t
    }
}

struct Triangle {
    hit: Hit,
    corners: [Vec3; 3],
}

impl Triangle {
    fn normal(&self) -> Vec3 {
        let [a, b, c] = self.corners;
        (b - a).cross(c - a).normalized()
    }
}

struct World<'s> {
    scene: &'s Scene,
    triangles: Vec<Triangle>,
    max_distance: f64,
    shadow_offset: f64,
}

impl<'s> World<'s> {
    fn new(scene: &'s Scene) -> World<'s> {
        let triangles = (0..)
            .zip(scene.instances())
            .flat_map(|(instance, placed)| {
                let mesh = scene.mesh_of(placed);
                (0..)
                    .zip(mesh.triangles())
                    .map(move |(primitive, triangle)| Triangle {
                        hit: Hit {
                            instance,
                            primitive,
                        },
                        corners: (triangle).map(|vertex| {
                            to_world(&placed.transform, mesh.vertices()[vertex as usize])
                        }),
                    })
            })
            .collect();
        World {
            scene,
            triangles,
            max_distance: f64::from(scene.max_distance()),
            shadow_offset: f64::from(scene.shadow_offset()),
        }
    }

    fn primary_ray(&self, x: u16, y: u16) -> Ray {
        let camera = &self.scene.camera;
        let direction = Vec3::from(camera.corner)
            + Vec3::from(camera.step_x) * (f64::from(x) + 0.5)
            + Vec3::from(camera.step_y) * (f64::from(y) + 0.5);
        Ray {
            origin: camera.origin.into(),
            direction: direction.normalized(),
            t_min: 0.0,
            t_max: self.max_distance,
        }
    }

    fn shadow_ray(&self, point: Vec3, normal: Vec3) -> Ray {
        Ray {
            origin: point + normal * self.shadow_offset,
            direction: self.scene.lighting.light.into(),
            t_min: 0.0,
            t_max: self.max_distance,
        }
    }

    fn shade(&self, ray: &Ray) -> Sample {
        let lighting = &self.scene.lighting;
        let Some((t, triangle)) = self.closest(ray) else {
            return Sample {
                outcome: Outcome::Miss,
                color: lighting.sky.map(f64::from),
            };
        };
        let normal = triangle.normal();
        let shadowed = self.hits_any(&self.shadow_ray(ray.at(t), normal));
        let lambert = if shadowed {
            0.0
        } else {
            normal.dot(lighting.light.into()).max(0.0)
        };
        let reflected = f64::from(lighting.ambient) + f64::from(lighting.diffuse) * lambert;
        let albedo = self.scene.instances()[triangle.hit.instance as usize].albedo;
        Sample {
            outcome: Outcome::Hit {
                triangle: triangle.hit,
                shadowed,
            },
            color: albedo.map(|channel| f64::from(channel) * reflected),
        }
    }

    fn closest(&self, ray: &Ray) -> Option<(f64, &Triangle)> {
        (self.triangles.iter())
            .filter_map(|triangle| intersect(ray, &triangle.corners).map(|t| (t, triangle)))
            .min_by(|(near, _), (far, _)| near.total_cmp(far))
    }

    fn hits_any(&self, ray: &Ray) -> bool {
        (self.triangles.iter()).any(|triangle| intersect(ray, &triangle.corners).is_some())
    }
}

fn to_world(transform: &Transform, vertex: [f32; 3]) -> Vec3 {
    let point = Vec3::from(vertex);
    let [x, y, z] = (transform.0)
        .map(|row| Vec3::from([row[0], row[1], row[2]]).dot(point) + f64::from(row[3]));
    Vec3 { x, y, z }
}

struct Crossing {
    t: f64,
    inside: bool,
}

fn crossing(ray: &Ray, &[a, b, c]: &[Vec3; 3]) -> Option<Crossing> {
    let (ab, ac) = (b - a, c - a);
    let across = ray.direction.cross(ac);
    let det = ab.dot(across);
    if det == 0.0 {
        return None;
    }
    let from_a = ray.origin - a;
    let normal_part = from_a.cross(ab);
    let weight_b = from_a.dot(across) / det;
    let weight_c = ray.direction.dot(normal_part) / det;
    Some(Crossing {
        t: ac.dot(normal_part) / det,
        inside: weight_b >= 0.0 && weight_c >= 0.0 && weight_b + weight_c <= 1.0,
    })
}

fn intersect(ray: &Ray, corners: &[Vec3; 3]) -> Option<f64> {
    crossing(ray, corners)
        .filter(|crossing| crossing.inside && (ray.t_min..=ray.t_max).contains(&crossing.t))
        .map(|crossing| crossing.t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::coordinates;
    use crate::scene::{Instance, Mesh, MeshId};

    const FACING: [Vec3; 3] = [
        Vec3 {
            x: 0.0,
            y: 0.0,
            z: -2.0,
        },
        Vec3 {
            x: 2.0,
            y: 0.0,
            z: -2.0,
        },
        Vec3 {
            x: 0.0,
            y: 2.0,
            z: -2.0,
        },
    ];

    fn point([x, y, z]: [f64; 3]) -> Vec3 {
        Vec3 { x, y, z }
    }

    fn ray(origin: [f64; 3], direction: [f64; 3]) -> Ray {
        Ray {
            origin: point(origin),
            direction: point(direction).normalized(),
            t_min: 0.0,
            t_max: 100.0,
        }
    }

    const AHEAD: [f64; 3] = [0.0, 0.0, -1.0];

    #[test]
    fn a_ray_hits_a_triangle_ahead_at_its_distance_and_from_behind() {
        let t = intersect(&ray([0.5, 0.5, 0.0], AHEAD), &FACING).expect("a hit");
        assert!((t - 2.0).abs() < 1e-12, "{t}");
        assert!(intersect(&ray([0.5, 0.5, -4.0], [0.0, 0.0, 1.0]), &FACING).is_some());
    }

    #[test]
    fn a_ray_misses_a_triangle_beside_behind_beyond_or_before_it() {
        let through = ray([0.5, 0.5, 0.0], AHEAD);
        let misses = [
            ray([1.5, 1.5, 0.0], AHEAD),
            ray([0.5, 0.5, -3.0], AHEAD),
            Ray {
                t_max: 1.9,
                ..through
            },
            Ray {
                t_min: 2.1,
                ..through
            },
        ];
        for missing in misses {
            assert!(intersect(&missing, &FACING).is_none(), "{missing:?}");
        }
    }

    #[test]
    fn a_ray_parallel_to_a_triangle_misses_it_in_and_above_its_plane() {
        let along = [1.0, 0.0, 0.0];
        assert!(crossing(&ray([-1.0, 0.5, -2.0], along), &FACING).is_none());
        assert!(intersect(&ray([-1.0, 0.5, -1.5], along), &FACING).is_none());
    }

    #[test]
    fn a_triangle_without_area_is_never_hit() {
        let line = [FACING[0], FACING[1], point([1.0, 0.0, -2.0])];
        assert!(intersect(&ray([0.5, 0.0, 0.0], AHEAD), &line).is_none());
    }

    #[test]
    fn a_ray_through_the_shared_edge_of_two_triangles_hits_them() {
        let other = [FACING[1], point([2.0, 2.0, -2.0]), FACING[2]];
        let on_edge = ray([1.0, 1.0, 0.0], AHEAD);
        assert!(intersect(&on_edge, &FACING).is_some());
        assert!(intersect(&on_edge, &other).is_some());
    }

    fn scene_of(meshes: Vec<Mesh>, placed: &[(usize, [f32; 3])]) -> Scene {
        let fixed = Scene::fixed();
        let mut scene = Scene::new(fixed.camera, fixed.lighting);
        let meshes: Vec<MeshId> = meshes
            .into_iter()
            .map(|mesh| scene.add_mesh(mesh))
            .collect();
        for &(mesh, offset) in placed {
            scene.add_instance(Instance {
                mesh: meshes[mesh],
                transform: Transform::scaled(1.0).moved(offset),
                albedo: [0.5, 0.25, 1.0],
            });
        }
        scene
    }

    fn found(sample: &Sample) -> Option<(u32, bool)> {
        match sample.outcome {
            Outcome::Miss => None,
            Outcome::Hit { triangle, shadowed } => Some((triangle.instance, shadowed)),
        }
    }

    #[test]
    fn the_closest_hit_is_on_the_nearer_instance_whatever_their_order() {
        for (depths, near) in [([-3.0, -6.0], 0), ([-6.0, -3.0], 1)] {
            let placed = depths.map(|z| (0, [0.0, 0.0, z]));
            let scene = scene_of(vec![Mesh::cube()], &placed);
            let world = World::new(&scene);
            let (t, triangle) = world.closest(&ray([0.1, 0.2, 0.0], AHEAD)).expect("a hit");
            assert_eq!(triangle.hit.instance, near);
            assert!((t - 2.0).abs() < 1e-12, "{t}");
            assert!(
                (8..10).contains(&triangle.hit.primitive),
                "{:?}",
                triangle.hit
            );
        }
    }

    #[test]
    fn a_point_in_the_shadow_of_a_cube_is_dark_and_one_in_the_open_is_lit() {
        let scene = scene_of(
            vec![Mesh::floor(10.0), Mesh::cube()],
            &[(0, [0.0; 3]), (1, [0.0, 2.0, 0.0])],
        );
        let world = World::new(&scene);
        let down = [0.0, -1.0, 0.0];
        let shaded = world.shade(&ray([1.2, 5.0, -0.9], down));
        assert_eq!(found(&shaded), Some((0, true)));
        let lit = world.shade(&ray([4.0, 5.0, 4.0], down));
        assert_eq!(found(&lit), Some((0, false)));
        let expected = [0.5, 0.25, 1.0].map(|albedo| albedo * (0.25 + 0.75 * 0.8));
        for (got, want) in lit.color.iter().zip(expected) {
            assert!((got - want).abs() < 1e-6, "{:?}", lit.color);
        }
        for (got, albedo) in shaded.color.iter().zip([0.5, 0.25, 1.0]) {
            assert!((got - albedo * 0.25).abs() < 1e-6, "{:?}", shaded.color);
        }
    }

    #[test]
    fn a_face_turned_from_the_light_is_in_the_shadow_of_its_own_cube() {
        let scene = scene_of(vec![Mesh::cube()], &[(0, [0.0, 2.0, 0.0])]);
        let world = World::new(&scene);
        let turned = world.shade(&ray([5.0, 2.0, 0.0], [-1.0, 0.0, 0.0]));
        let facing = world.shade(&ray([-5.0, 2.0, 0.0], [1.0, 0.0, 0.0]));
        assert_eq!(found(&turned), Some((0, true)));
        assert_eq!(found(&facing), Some((0, false)));
    }

    #[test]
    fn a_miss_shows_the_sky() {
        let scene = scene_of(vec![Mesh::cube()], &[(0, [0.0, 0.0, -5.0])]);
        let missed = World::new(&scene).shade(&ray([0.0, 0.0, 0.0], [0.0, 1.0, 0.0]));
        let sky = scene.lighting.sky.map(f64::from);
        assert_eq!(missed.outcome, Outcome::Miss);
        assert!((missed.color.iter().zip(sky)).all(|(got, want)| (got - want).abs() < 1e-12));
    }

    #[test]
    fn the_fixed_scene_shows_each_instance_hidden_parts_and_shadows_between_instances() {
        let scene = Scene::fixed();
        let world = World::new(&scene);
        let mut misses = 0;
        let mut seen = Vec::new();
        for (x, y) in coordinates(scene.camera.width, scene.camera.height) {
            let primary = world.primary_ray(x, y);
            let Some((t, triangle)) = world.closest(&primary) else {
                misses += 1;
                continue;
            };
            let crossed: Vec<u32> = (world.triangles.iter())
                .filter(|other| intersect(&primary, &other.corners).is_some())
                .map(|other| other.hit.instance)
                .collect();
            let shadow = world.shadow_ray(primary.at(t), triangle.normal());
            let caster = world
                .closest(&shadow)
                .map(|(_, caster)| caster.hit.instance);
            seen.push((triangle.hit.instance, crossed, caster));
        }
        assert!(misses > 0, "the sky shows");
        for instance in 0..5 {
            assert!(
                seen.iter().any(|(first, ..)| *first == instance),
                "{instance} shows"
            );
        }
        let hidden = (seen.iter()).any(|(first, crossed, _)| *first == 1 && crossed.contains(&4));
        assert!(hidden, "cube 1 hides a part of cube 4");
        let cast = (seen.iter()).any(|(first, _, caster)| *first == 2 && *caster == Some(3));
        assert!(cast, "cube 3 casts a shadow onto cube 2");
        let shadowed = (seen.iter()).any(|(first, _, caster)| *first == 0 && caster.is_some());
        assert!(shadowed, "a cube casts a shadow onto the floor");
        let lit = (seen.iter()).any(|(first, _, caster)| *first == 0 && caster.is_none());
        assert!(lit, "some point of the floor is lit");
    }

    const DEPTH: f64 = 1e-3;

    #[test]
    fn every_ray_of_the_fixed_scene_keeps_clear_of_what_decides_its_outcome() {
        let scene = Scene::fixed();
        let clearance = f64::from(scene.rounding_bound());
        let world = World::new(&scene);
        let close: Vec<_> = coordinates(scene.camera.width, scene.camera.height)
            .filter_map(|(x, y)| {
                let primary = world.primary_ray(x, y);
                let closest = world.closest(&primary);
                let shadow = closest.map(|(t, triangle)| {
                    any_hit_margin(&world, &world.shadow_ray(primary.at(t), triangle.normal()))
                });
                let margin = closest_hit_margin(&world, &primary).min(shadow.unwrap_or(f64::MAX));
                (margin < clearance).then_some((x, y, margin))
            })
            .collect();
        assert!(close.is_empty(), "rays closer than {clearance}: {close:?}");
    }

    fn closest_hit_margin(world: &World, ray: &Ray) -> f64 {
        let closest = world.closest(ray);
        let first = closest.map(|(_, triangle)| triangle.hit);
        let depth = closest.map_or(f64::INFINITY, |(t, _)| t);
        (world.triangles.iter())
            .filter(|triangle| {
                crossing(ray, &triangle.corners).is_none_or(|c| c.t <= depth + DEPTH)
            })
            .map(|triangle| {
                let behind = intersect(ray, &triangle.corners)
                    .filter(|_| Some(triangle.hit) != first)
                    .map_or(f64::INFINITY, |t| t - depth);
                clearance(ray, &triangle.corners).min(behind)
            })
            .fold(f64::INFINITY, f64::min)
    }

    fn any_hit_margin(world: &World, ray: &Ray) -> f64 {
        let (hits, misses): (Vec<_>, Vec<_>) = (world.triangles.iter())
            .map(|triangle| {
                (
                    intersect(ray, &triangle.corners).is_some(),
                    clearance(ray, &triangle.corners),
                )
            })
            .partition(|(hit, _)| *hit);
        if hits.is_empty() {
            misses
                .iter()
                .map(|(_, margin)| *margin)
                .fold(f64::INFINITY, f64::min)
        } else {
            hits.iter().map(|(_, margin)| *margin).fold(0.0, f64::max)
        }
    }

    fn clearance(ray: &Ray, corners: &[Vec3; 3]) -> f64 {
        let ends = crossing(ray, corners)
            .filter(|crossing| crossing.inside)
            .map_or(f64::INFINITY, |c| {
                (c.t - ray.t_min).abs().min((ray.t_max - c.t).abs())
            });
        let span = [ray.at(ray.t_min), ray.at(ray.t_max)];
        (0..3)
            .map(|i| segment_distance(span, [corners[i], corners[(i + 1) % 3]]))
            .fold(ends, f64::min)
    }

    fn segment_distance([start, end]: [Vec3; 2], [other_start, other_end]: [Vec3; 2]) -> f64 {
        let (along, other, between) = (end - start, other_end - other_start, start - other_start);
        let (squared, other_squared) = (along.dot(along), other.dot(other));
        let (both, along_between, other_between) =
            (along.dot(other), along.dot(between), other.dot(between));
        let denominator = squared * other_squared - both * both;
        let share = if denominator > 0.0 {
            ((both * other_between - along_between * other_squared) / denominator).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let other_share = (both * share + other_between) / other_squared;
        let (share, other_share) = if other_share < 0.0 {
            ((-along_between / squared).clamp(0.0, 1.0), 0.0)
        } else if other_share > 1.0 {
            (((both - along_between) / squared).clamp(0.0, 1.0), 1.0)
        } else {
            (share, other_share)
        };
        ((start + along * share) - (other_start + other * other_share)).length()
    }

    #[test]
    fn segments_have_the_distance_of_their_closest_points() {
        let segment = |from, to| [point(from), point(to)];
        let base = segment([0.0, 0.0, 0.0], [2.0, 0.0, 0.0]);
        let cases = [
            (segment([1.0, -1.0, 1.0], [1.0, 1.0, 1.0]), 1.0),
            (segment([0.0, 1.0, 0.0], [2.0, 1.0, 0.0]), 1.0),
            (segment([3.0, 0.0, 0.0], [4.0, 0.0, 0.0]), 1.0),
            (segment([3.0, 4.0, 0.0], [3.0, 5.0, 0.0]), 17.0_f64.sqrt()),
            (segment([1.0, 1.0, 0.0], [1.0, -1.0, 0.0]), 0.0),
        ];
        for (other, distance) in cases {
            let got = segment_distance(base, other);
            assert!((got - distance).abs() < 1e-12, "{other:?}: {got}");
        }
    }
}
