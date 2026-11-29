# SPDX-License-Identifier: GPL-3.0-only

import argparse
import math
import sys
from collections.abc import Callable
from dataclasses import dataclass

import bmesh
import bpy
from mathutils import Vector

AIM_POINT = Vector((0.0, 0.0, 0.8))

type Color = tuple[float, float, float]
type Point = tuple[float, float, float]


@dataclass(frozen=True)
class Surface:
    color: Color
    roughness: float
    metallic: float = 0.0
    emission: float = 0.0
    checker: Color | None = None


@dataclass(frozen=True)
class Shape:
    name: str
    build: Callable[[bmesh.types.BMesh], object]
    surface: Surface
    location: Point
    turn_degrees: float = 0.0
    smooth: bool = False


SHAPES = (
    Shape(
        "ground",
        lambda mesh: bmesh.ops.create_grid(mesh, x_segments=1, y_segments=1, size=12.0),
        Surface(color=(0.75, 0.75, 0.75), roughness=0.8, checker=(0.15, 0.15, 0.15)),
        location=(0.0, 0.0, 0.0),
    ),
    Shape(
        "sphere",
        lambda mesh: bmesh.ops.create_uvsphere(mesh, u_segments=64, v_segments=32, radius=1.0),
        Surface(color=(0.8, 0.1, 0.08), roughness=0.25),
        location=(-1.6, 0.2, 1.0),
        smooth=True,
    ),
    Shape(
        "cube",
        lambda mesh: bmesh.ops.create_cube(mesh, size=1.4),
        Surface(color=(0.9, 0.75, 0.4), roughness=0.15, metallic=1.0),
        location=(1.3, -0.5, 0.7),
        turn_degrees=30.0,
    ),
    Shape(
        "cone",
        lambda mesh: bmesh.ops.create_cone(
            mesh, cap_ends=True, segments=48, radius1=0.8, radius2=0.0, depth=2.0
        ),
        Surface(color=(0.1, 0.3, 0.8), roughness=0.6),
        location=(0.4, 2.0, 1.0),
    ),
    Shape(
        "lamp",
        lambda mesh: bmesh.ops.create_uvsphere(mesh, u_segments=32, v_segments=16, radius=0.35),
        Surface(color=(1.0, 0.6, 0.25), roughness=0.5, emission=8.0),
        location=(-0.2, -1.8, 0.35),
        smooth=True,
    ),
)


def material(name: str, surface: Surface) -> bpy.types.Material:
    material = bpy.data.materials.new(name)
    nodes = material.node_tree.nodes
    bsdf = nodes["Principled BSDF"]
    bsdf.inputs["Base Color"].default_value = (*surface.color, 1.0)
    bsdf.inputs["Roughness"].default_value = surface.roughness
    bsdf.inputs["Metallic"].default_value = surface.metallic
    bsdf.inputs["Emission Color"].default_value = (*surface.color, 1.0)
    bsdf.inputs["Emission Strength"].default_value = surface.emission
    if surface.checker is not None:
        checker = nodes.new("ShaderNodeTexChecker")
        checker.inputs["Scale"].default_value = 12.0
        checker.inputs["Color1"].default_value = (*surface.color, 1.0)
        checker.inputs["Color2"].default_value = (*surface.checker, 1.0)
        material.node_tree.links.new(checker.outputs["Color"], bsdf.inputs["Base Color"])
    return material


def add_shape(scene: bpy.types.Scene, shape: Shape) -> None:
    mesh = bpy.data.meshes.new(shape.name)
    built = bmesh.new()
    shape.build(built)
    built.to_mesh(mesh)
    built.free()
    if shape.smooth:
        mesh.shade_smooth()
    mesh.materials.append(material(shape.name, shape.surface))
    target = bpy.data.objects.new(shape.name, mesh)
    target.location = shape.location
    target.rotation_euler.z = math.radians(shape.turn_degrees)
    scene.collection.objects.link(target)


def add_aimed(
    scene: bpy.types.Scene, name: str, data: bpy.types.ID, location: Point
) -> bpy.types.Object:
    aimed = bpy.data.objects.new(name, data)
    aimed.location = location
    aimed.rotation_euler = (AIM_POINT - aimed.location).to_track_quat("-Z", "Y").to_euler()
    scene.collection.objects.link(aimed)
    return aimed


def build(scene: bpy.types.Scene) -> None:
    for shape in SHAPES:
        add_shape(scene, shape)
    sun = bpy.data.lights.new("sun", "SUN")
    sun.energy = 2.5
    add_aimed(scene, "sun", sun, location=(4.0, -2.0, 8.0))
    area = bpy.data.lights.new("area", "AREA")
    area.energy = 400.0
    area.size = 2.0
    add_aimed(scene, "area", area, location=(-4.0, -4.0, 5.0))
    camera = bpy.data.cameras.new("camera")
    camera.lens = 40.0
    scene.camera = add_aimed(scene, "camera", camera, location=(7.5, -7.0, 4.5))
    world = bpy.data.worlds.new("world")
    world.node_tree.nodes["Background"].inputs["Color"].default_value = (0.05, 0.07, 0.1, 1.0)
    scene.world = world


def main(arguments: list[str]) -> None:
    parser = argparse.ArgumentParser(prog="shapes_scene")
    parser.add_argument("output", help="the .blend file")
    options = parser.parse_args(arguments)
    bpy.ops.wm.read_factory_settings(use_empty=True)
    build(bpy.context.scene)
    bpy.ops.wm.save_as_mainfile(filepath=options.output)


main(sys.argv[sys.argv.index("--") + 1 :])
