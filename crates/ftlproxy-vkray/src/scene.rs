// SPDX-License-Identifier: GPL-3.0-only

use serde::Serialize;

const CAMERA: [f32; 3] = [0.0074, 3.2123, 9.0];
const DOWN: Turn = Turn {
    cos: 0.96,
    sin: 0.28,
};
const PIXEL: f32 = 1.0 / 256.0;

const ROUNDING_ULPS: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Hit {
    pub instance: u32,
    pub primitive: u32,
}

pub struct Mesh {
    vertices: Vec<[f32; 3]>,
    triangles: Vec<[u32; 3]>,
    normals: Vec<[f32; 3]>,
}

impl Mesh {
    pub fn floor(half: f32) -> Mesh {
        let corners = [
            [-half, 0.0, -half],
            [-half, 0.0, half],
            [half, 0.0, half],
            [half, 0.0, -half],
        ];
        Mesh::of_squares([(corners, [0.0, 1.0, 0.0])])
    }

    pub fn cube() -> Mesh {
        let faces = (0..3).flat_map(|axis| {
            [1.0, -1.0].map(|sign| {
                let along = |offset: usize, length: f32| {
                    let mut vector = [0.0; 3];
                    vector[(axis + offset) % 3] = length;
                    vector
                };
                let (normal, u, v) = (along(0, sign), along(1, 1.0), along(2, sign));
                let corner =
                    |a: f32, b: f32| std::array::from_fn(|i| normal[i] + a * u[i] + b * v[i]);
                let corners = [
                    corner(-1.0, -1.0),
                    corner(1.0, -1.0),
                    corner(1.0, 1.0),
                    corner(-1.0, 1.0),
                ];
                (corners, normal)
            })
        });
        Mesh::of_squares(faces)
    }

    fn of_squares(squares: impl IntoIterator<Item = ([[f32; 3]; 4], [f32; 3])>) -> Mesh {
        let mut mesh = Mesh {
            vertices: Vec::new(),
            triangles: Vec::new(),
            normals: Vec::new(),
        };
        for (corners, normal) in squares {
            let first = u32::try_from(mesh.vertices.len()).expect("fewer than 2^32 vertices");
            mesh.vertices.extend(corners);
            (mesh.triangles).extend([[first, first + 1, first + 2], [first, first + 2, first + 3]]);
            mesh.normals.extend([normal; 2]);
        }
        assert!(!mesh.triangles.is_empty(), "a mesh has a triangle");
        mesh
    }

    pub fn vertices(&self) -> &[[f32; 3]] {
        &self.vertices
    }

    pub fn triangles(&self) -> &[[u32; 3]] {
        &self.triangles
    }

    pub fn normals(&self) -> &[[f32; 3]] {
        &self.normals
    }
}

#[derive(Clone, Copy)]
pub struct Turn {
    pub cos: f32,
    pub sin: f32,
}

#[derive(Clone, Copy)]
pub struct Transform(pub [[f32; 4]; 3]);

impl Transform {
    pub fn scaled(scale: f32) -> Transform {
        Transform([
            [scale, 0.0, 0.0, 0.0],
            [0.0, scale, 0.0, 0.0],
            [0.0, 0.0, scale, 0.0],
        ])
    }

    pub fn turned_about_x(self, Turn { cos, sin }: Turn) -> Transform {
        self.then([[1.0, 0.0, 0.0], [0.0, cos, -sin], [0.0, sin, cos]])
    }

    pub fn turned_about_y(self, Turn { cos, sin }: Turn) -> Transform {
        self.then([[cos, 0.0, sin], [0.0, 1.0, 0.0], [-sin, 0.0, cos]])
    }

    pub fn moved(mut self, offset: [f32; 3]) -> Transform {
        for (row, offset) in self.0.iter_mut().zip(offset) {
            row[3] += offset;
        }
        self
    }

    fn then(self, map: [[f32; 3]; 3]) -> Transform {
        let Transform(rows) = self;
        Transform(map.map(|row| {
            std::array::from_fn(|column| (0..3).map(|k| row[k] * rows[k][column]).sum())
        }))
    }

    fn apply(&self, point: [f32; 3]) -> [f32; 3] {
        let [x, y, z] = point;
        self.0
            .map(|[a, b, c, offset]| a * x + b * y + c * z + offset)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeshId(usize);

impl MeshId {
    pub fn index(self) -> usize {
        self.0
    }
}

pub struct Instance {
    pub mesh: MeshId,
    pub transform: Transform,
    pub albedo: [f32; 3],
}

#[derive(Clone, Copy)]
pub struct Camera {
    pub origin: [f32; 3],
    pub corner: [f32; 3],
    pub step_x: [f32; 3],
    pub step_y: [f32; 3],
    pub width: u16,
    pub height: u16,
}

#[derive(Clone, Copy)]
pub struct Lighting {
    pub light: [f32; 3],
    pub ambient: f32,
    pub diffuse: f32,
    pub sky: [f32; 3],
}

pub struct Scene {
    meshes: Vec<Mesh>,
    instances: Vec<Instance>,
    pub camera: Camera,
    pub lighting: Lighting,
}

impl Scene {
    pub fn new(camera: Camera, lighting: Lighting) -> Scene {
        Scene {
            meshes: Vec::new(),
            instances: Vec::new(),
            camera,
            lighting,
        }
    }

    pub fn add_mesh(&mut self, mesh: Mesh) -> MeshId {
        self.meshes.push(mesh);
        MeshId(self.meshes.len() - 1)
    }

    pub fn add_instance(&mut self, instance: Instance) {
        assert!(instance.mesh.0 < self.meshes.len(), "a mesh of the scene");
        self.instances.push(instance);
    }

    pub fn meshes(&self) -> &[Mesh] {
        &self.meshes
    }

    pub fn instances(&self) -> &[Instance] {
        &self.instances
    }

    pub fn mesh_of(&self, instance: &Instance) -> &Mesh {
        &self.meshes[instance.mesh.0]
    }

    pub fn max_distance(&self) -> f32 {
        let (low, high) = self.bounds();
        let diagonal = (0..3)
            .map(|axis| (high[axis] - low[axis]).powi(2))
            .sum::<f32>();
        2.0 * diagonal.sqrt()
    }

    pub fn shadow_offset(&self) -> f32 {
        2.0 * self.rounding_bound()
    }

    pub fn rounding_bound(&self) -> f32 {
        let (low, high) = self.bounds();
        let largest =
            (low.iter().chain(&high)).fold(0.0_f32, |largest, value| largest.max(value.abs()));
        ROUNDING_ULPS * f32::EPSILON * largest
    }

    fn bounds(&self) -> ([f32; 3], [f32; 3]) {
        let points = (self.instances.iter()).flat_map(|instance| {
            let mesh = self.mesh_of(instance);
            (mesh.vertices.iter()).map(|&vertex| instance.transform.apply(vertex))
        });
        let origin = self.camera.origin;
        (points).fold((origin, origin), |(low, high), point| {
            (
                std::array::from_fn(|axis| low[axis].min(point[axis])),
                std::array::from_fn(|axis| high[axis].max(point[axis])),
            )
        })
    }

    pub fn fixed() -> Scene {
        let mut scene = Scene::new(camera(), lighting());
        let floor = scene.add_mesh(Mesh::floor(6.0));
        let cube = scene.add_mesh(Mesh::cube());
        scene.add_instance(Instance {
            mesh: floor,
            transform: Transform::scaled(1.0),
            albedo: [0.6, 0.6, 0.58],
        });
        let cubes = [
            (
                (Transform::scaled(0.8).turned_about_y(Turn { cos: 0.8, sin: 0.6 }))
                    .moved([-1.8, 1.1, 0.6]),
                [0.85, 0.22, 0.18],
            ),
            (
                (Transform::scaled(0.7).turned_about_x(Turn {
                    cos: 12.0 / 13.0,
                    sin: 5.0 / 13.0,
                }))
                .turned_about_y(Turn {
                    cos: 0.96,
                    sin: -0.28,
                })
                .moved([0.5, 1.3, -1.4]),
                [0.2, 0.7, 0.3],
            ),
            (
                (Transform::scaled(0.4).turned_about_x(Turn { cos: 0.8, sin: 0.6 }))
                    .turned_about_y(Turn { cos: 0.6, sin: 0.8 })
                    .moved([-0.652, 3.22, -0.536]),
                [0.25, 0.4, 0.9],
            ),
            (
                (Transform::scaled(0.55).turned_about_y(Turn {
                    cos: 0.28,
                    sin: 0.96,
                }))
                .moved([-3.4, 0.9, -1.8]),
                [0.9, 0.75, 0.2],
            ),
        ];
        for (transform, albedo) in cubes {
            scene.add_instance(Instance {
                mesh: cube,
                transform,
                albedo,
            });
        }
        scene
    }
}

fn camera() -> Camera {
    let (width, height) = (256, 192);
    let Turn { cos, sin } = DOWN;
    let forward = [0.0, -sin, -cos];
    let up = [0.0, cos, -sin];
    let right = [1.0, 0.0, 0.0];
    let half_width = PIXEL * f32::from(width) / 2.0;
    let half_height = PIXEL * f32::from(height) / 2.0;
    Camera {
        origin: CAMERA,
        corner: std::array::from_fn(|axis| {
            forward[axis] - half_width * right[axis] + half_height * up[axis]
        }),
        step_x: right.map(|value| PIXEL * value),
        step_y: up.map(|value| -PIXEL * value),
        width,
        height,
    }
}

fn lighting() -> Lighting {
    Lighting {
        light: [-0.48, 0.8, 0.36],
        ambient: 0.25,
        diffuse: 0.75,
        sky: [0.45, 0.6, 0.85],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vector::Vec3;

    #[test]
    fn each_normal_is_that_of_the_corners_of_its_triangle_and_the_cube_faces_out() {
        for (mesh, faces_out) in [(Mesh::floor(2.0), false), (Mesh::cube(), true)] {
            for (triangle, &normal) in mesh.triangles.iter().zip(&mesh.normals) {
                let [a, b, c] = triangle.map(|vertex| Vec3::from(mesh.vertices[vertex as usize]));
                let normal = Vec3::from(normal);
                let winding = (b - a).cross(c - a).normalized();
                assert!((winding - normal).length() < 1e-12, "{triangle:?}");
                let centroid = (a + b + c) * (1.0 / 3.0);
                assert!(!faces_out || normal.dot(centroid) > 0.0, "{triangle:?}");
            }
        }
        assert_eq!(Mesh::floor(2.0).triangles.len(), 2);
        assert_eq!(Mesh::cube().triangles.len(), 12);
    }

    #[test]
    fn a_transform_turns_then_moves() {
        let turned = Transform::scaled(2.0)
            .turned_about_y(Turn { cos: 0.0, sin: 1.0 })
            .moved([1.0, 2.0, 3.0]);
        let column = |c: usize| turned.0.map(|row| row[c]);
        assert_eq!(column(0), [0.0, 0.0, -2.0]);
        assert_eq!(column(2), [2.0, 0.0, 0.0]);
        assert_eq!(column(3), [1.0, 2.0, 3.0]);
        assert_eq!(turned.apply([1.0, 1.0, 1.0]), [3.0, 4.0, 1.0]);
    }

    #[test]
    fn the_rays_and_the_shadow_offset_follow_from_the_box_around_the_scene() {
        let camera = Camera {
            origin: [0.0, 0.0, 4.0],
            ..camera()
        };
        let mut scene = Scene::new(camera, lighting());
        let cube = scene.add_mesh(Mesh::cube());
        scene.add_instance(Instance {
            mesh: cube,
            transform: Transform::scaled(1.0).moved([0.0, 0.0, -2.0]),
            albedo: [1.0; 3],
        });
        assert_eq!(scene.bounds(), ([-1.0, -1.0, -3.0], [1.0, 1.0, 4.0]));
        let diagonal = 57.0_f32.sqrt();
        assert!((scene.max_distance() - 2.0 * diagonal).abs() < 1e-5);
        assert_eq!(scene.rounding_bound(), ROUNDING_ULPS * f32::EPSILON * 4.0);
        assert_eq!(scene.shadow_offset(), 2.0 * scene.rounding_bound());
    }
}
