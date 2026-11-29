// SPDX-License-Identifier: GPL-3.0-only

use std::{fmt, slice};

use ash::vk;
use ftlproxy_vkray_interface::{CULL_MASK, Material, NO_HIT, Pixel, View};
use serde::Serialize;

use crate::compare::{Outcome, Sample};
use crate::scene::{Camera, Hit, Lighting, Scene};

impl From<&Scene> for View {
    fn from(scene: &Scene) -> View {
        let Camera {
            origin,
            corner,
            step_x,
            step_y,
            width,
            height,
        } = scene.camera;
        let Lighting {
            light,
            ambient,
            diffuse,
            sky,
        } = scene.lighting;
        View {
            origin,
            ambient,
            corner,
            diffuse,
            step_x,
            shadow_offset: scene.shadow_offset(),
            step_y,
            max_distance: scene.max_distance(),
            light,
            width: u32::from(width),
            sky,
            height: u32::from(height),
        }
    }
}

pub(crate) fn pack_materials(scene: &Scene) -> (Vec<Material>, Vec<[f32; 4]>) {
    let mut first_normals = Vec::new();
    let mut normals = Vec::new();
    for mesh in scene.meshes() {
        first_normals.push(u32::try_from(normals.len()).expect("fewer than 2^32 triangles"));
        normals.extend(mesh.normals().iter().map(|&[x, y, z]| [x, y, z, 0.0]));
    }
    let materials = (scene.instances().iter())
        .map(|instance| Material {
            albedo: instance.albedo,
            first_normal: first_normals[instance.mesh.index()],
        })
        .collect();
    (materials, normals)
}

pub(crate) fn build_instance_records(
    scene: &Scene,
    bottom_levels: &[vk::DeviceAddress],
) -> Vec<vk::AccelerationStructureInstanceKHR> {
    (0..)
        .zip(scene.instances())
        .map(|(index, instance): (u32, _)| {
            assert!(index < 1 << 24, "a custom index has 24 bits");
            let rows = instance.transform.0;
            vk::AccelerationStructureInstanceKHR {
                transform: vk::TransformMatrixKHR {
                    matrix: std::array::from_fn(|value| rows[value / 4][value % 4]),
                },
                instance_custom_index_and_mask: vk::Packed24_8::new(index, CULL_MASK),
                instance_shader_binding_table_record_offset_and_flags: vk::Packed24_8::new(0, 0),
                acceleration_structure_reference: vk::AccelerationStructureReferenceKHR {
                    device_handle: bottom_levels[instance.mesh.index()],
                },
            }
        })
        .collect()
}

const _: () = assert!(
    size_of::<vk::AccelerationStructureInstanceKHR>() == 48 + 4 + 4 + 8,
    "an instance has no padding"
);

pub(crate) fn instance_bytes(records: &[vk::AccelerationStructureInstanceKHR]) -> &[u8] {
    // SAFETY: `slice::from_raw_parts` is an `unsafe fn`, and the byte view is unavoidable: ash
    // does not implement the traits of zerocopy for `VkAccelerationStructureInstanceKHR`, so no
    // safe view of its bytes exists. As the call requires, the pointer is valid for reads of
    // `size_of_val(records)` bytes for as long as `records` is borrowed, which the result is, and
    // every byte is initialized: ash declares the type `#[repr(C)]` with 48 bytes of the
    // transform, two `u32`s and the 8 bytes of a reference, so it has no padding, as the assertion
    // above checks, and both fields of the union of the reference have its 8 bytes.
    unsafe { slice::from_raw_parts(records.as_ptr().cast::<u8>(), size_of_val(records)) }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub(crate) struct MalformedPixel {
    pub color: [f32; 3],
    pub instance: u32,
    pub primitive: u32,
    pub shadowed: u32,
}

impl fmt::Display for MalformedPixel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let MalformedPixel {
            color,
            instance,
            primitive,
            shadowed,
        } = self;
        write!(
            f,
            "a malformed pixel of the color {color:?}, the instance {instance:#x}, the triangle \
             {primitive:#x} and the shadow flag {shadowed:#x}"
        )
    }
}

impl TryFrom<&Pixel> for Sample {
    type Error = MalformedPixel;

    fn try_from(pixel: &Pixel) -> Result<Sample, MalformedPixel> {
        let &Pixel {
            color,
            instance,
            primitive,
            shadowed,
        } = pixel;
        let malformed = MalformedPixel {
            color,
            instance,
            primitive,
            shadowed,
        };
        let shadowed = match shadowed {
            0 => false,
            1 => true,
            _ => return Err(malformed),
        };
        let outcome = match (instance, primitive, shadowed) {
            (NO_HIT, NO_HIT, false) => Outcome::Miss,
            (NO_HIT, _, _) | (_, NO_HIT, _) => return Err(malformed),
            (instance, primitive, shadowed) => Outcome::Hit {
                triangle: Hit {
                    instance,
                    primitive,
                },
                shadowed,
            },
        };
        if color.iter().any(|channel| channel.is_nan()) {
            return Err(malformed);
        }
        Ok(Sample {
            outcome,
            color: color.map(f64::from),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{Instance, Mesh, Transform};

    fn mixed_scene() -> Scene {
        let fixed = Scene::fixed();
        let mut scene = Scene::new(fixed.camera, fixed.lighting);
        let cube = scene.add_mesh(Mesh::cube());
        let floor = scene.add_mesh(Mesh::floor(1.0));
        for (mesh, albedo) in [(floor, [0.1; 3]), (cube, [0.2; 3]), (floor, [0.3; 3])] {
            scene.add_instance(Instance {
                mesh,
                transform: Transform::scaled(1.0),
                albedo,
            });
        }
        scene
    }

    #[test]
    fn each_material_points_to_the_first_normal_of_the_mesh_of_its_instance() {
        let scene = mixed_scene();
        let (materials, normals) = pack_materials(&scene);
        assert_eq!(normals.len(), 12 + 2);
        let first: Vec<_> = materials
            .iter()
            .map(|m| (m.first_normal, m.albedo))
            .collect();
        assert_eq!(first, [(12, [0.1; 3]), (0, [0.2; 3]), (12, [0.3; 3])]);
        let floor_normal = Mesh::floor(1.0).normals()[0];
        assert_eq!(
            normals[12],
            [floor_normal[0], floor_normal[1], floor_normal[2], 0.0]
        );
    }

    #[test]
    fn each_record_has_its_index_the_mask_and_the_bottom_level_of_its_mesh() {
        let scene = mixed_scene();
        let records = build_instance_records(&scene, &[0x1000, 0x2000]);
        let packed: Vec<_> = (records.iter())
            .map(|record| {
                // SAFETY: reading a field of a union is unsafe. Every record holds the device
                // handle, which `build_instance_records` writes.
                let structure = unsafe { record.acceleration_structure_reference.device_handle };
                let mask = record.instance_custom_index_and_mask;
                (mask.low_24(), mask.high_8(), structure)
            })
            .collect();
        assert_eq!(
            packed,
            [(0, 0xff, 0x2000), (1, 0xff, 0x1000), (2, 0xff, 0x2000)]
        );
        assert_eq!(instance_bytes(&records).len(), 3 * 64);
    }

    #[test]
    fn a_pixel_reads_as_a_sample_only_as_a_shader_writes_it() {
        let pixel = |instance, primitive, shadowed| Pixel {
            color: [0.5, 0.25, 1.0],
            instance,
            primitive,
            shadowed,
        };
        let outcome = |pixel: &Pixel| Sample::try_from(pixel).map(|sample| sample.outcome);
        let triangle = Hit {
            instance: 2,
            primitive: 7,
        };
        assert_eq!(outcome(&pixel(NO_HIT, NO_HIT, 0)), Ok(Outcome::Miss));
        assert_eq!(
            outcome(&pixel(2, 7, 1)),
            Ok(Outcome::Hit {
                triangle,
                shadowed: true
            })
        );
        let malformed = [
            pixel(2, 7, 2),
            pixel(NO_HIT, 7, 0),
            pixel(2, NO_HIT, 0),
            pixel(NO_HIT, NO_HIT, 1),
            Pixel {
                color: [f32::NAN, 0.0, 0.0],
                ..pixel(2, 7, 0)
            },
            Pixel {
                color: [f32::from_bits(u32::MAX); 3],
                ..pixel(u32::MAX, u32::MAX, u32::MAX)
            },
        ];
        for pixel in malformed {
            assert!(Sample::try_from(&pixel).is_err(), "{pixel:?}");
        }
    }
}
