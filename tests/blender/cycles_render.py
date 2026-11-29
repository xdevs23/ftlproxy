# SPDX-License-Identifier: GPL-3.0-only

import argparse
import dataclasses
import enum
import json
import re
import sys
import time
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path

import bpy


# Source of the compute device types: `get_device_types` in
# intern/cycles/blender/addon/properties.py of Blender 5.2.3 (checked on 2026-11-27).
class Backend(enum.Enum):
    CPU = ("CPU", "NONE", "CPU")
    CUDA = ("CUDA", "CUDA", "GPU")
    OPTIX = ("OPTIX", "OPTIX", "GPU")
    HIP = ("HIP", "HIP", "GPU")
    METAL = ("METAL", "METAL", "GPU")
    ONEAPI = ("ONEAPI", "ONEAPI", "GPU")

    def __init__(self, device_type: str, compute_device_type: str, scene_device: str) -> None:
        self.device_type = device_type
        self.compute_device_type = compute_device_type
        self.scene_device = scene_device


# Source of the PCI address at the end of the id:
# intern/cycles/device/oneapi/device_impl.cpp of Blender 5.2.2.
PCI_ADDRESS = re.compile(r"_([0-9a-f]{4}:[0-9a-f]{2}:[0-9a-f]{2}\.[0-7])$")


@dataclass(frozen=True)
class Device:
    type: str
    name: str
    id: str
    pci_address: str | None

    @classmethod
    def of(cls, entry: bpy.types.PropertyGroup) -> "Device":
        address = PCI_ADDRESS.search(entry.id)
        return cls(
            type=entry.type,
            name=entry.name,
            id=entry.id,
            pci_address=address.group(1) if address else None,
        )


@dataclass(frozen=True)
class Listing:
    devices: list[Device]


@dataclass(frozen=True)
class Settings:
    width: int
    height: int
    samples: int
    seed: int


@dataclass(frozen=True)
class Rendered:
    selected: list[Device]
    blend: str
    scene: str
    settings: Settings
    seconds: float
    output: str


class MissingFilesError(Exception):
    def __init__(self, blend: Path, missing: list[str]) -> None:
        super().__init__(f"{blend} links files that do not exist: {', '.join(missing)}")


def missing_files() -> list[str]:
    libraries = [library.filepath for library in bpy.data.libraries if library.is_missing]
    images = [
        image.filepath
        for image in bpy.data.images
        if image.source == "FILE"
        and image.packed_file is None
        and not Path(bpy.path.abspath(image.filepath, library=image.library)).is_file()
    ]
    return libraries + images


def load(blend: Path) -> bpy.types.Scene:
    bpy.ops.wm.open_mainfile(filepath=str(blend), load_ui=False)
    if missing := missing_files():
        raise MissingFilesError(blend, missing)
    return bpy.context.scene


def exclude_what_differs_between_devices(scene: bpy.types.Scene) -> None:
    scene.render.use_compositing = False
    scene.render.use_sequencer = False
    scene.render.use_border = False
    scene.cycles.use_adaptive_sampling = False
    scene.cycles.use_denoising = False
    scene.cycles.time_limit = 0.0


def configure(scene: bpy.types.Scene, settings: Settings) -> None:
    scene.render.engine = "CYCLES"
    scene.render.resolution_x = settings.width
    scene.render.resolution_y = settings.height
    scene.render.resolution_percentage = 100
    scene.render.image_settings.file_format = "PNG"
    cycles = scene.cycles
    cycles.samples = settings.samples
    cycles.seed = settings.seed
    cycles.use_animated_seed = False
    exclude_what_differs_between_devices(scene)
    applied = Settings(
        width=scene.render.resolution_x,
        height=scene.render.resolution_y,
        samples=cycles.samples,
        seed=cycles.seed,
    )
    if applied != settings:
        raise ValueError(
            f"Blender set {applied} in place of the requested {settings}: a value is out of range"
        )


def cycles_preferences() -> bpy.types.AddonPreferences:
    return bpy.context.preferences.addons["cycles"].preferences


def select(scene: bpy.types.Scene, backend: Backend) -> list[Device]:
    preferences = cycles_preferences()
    preferences.get_device_list(backend.device_type)
    devices = [
        Device.of(entry) for entry in preferences.devices if entry.type == backend.device_type
    ]
    if not devices:
        raise LookupError(f"Cycles finds no device of the type {backend.device_type}")
    preferences.compute_device_type = backend.compute_device_type
    for entry in preferences.devices:
        entry.use = entry.type == backend.device_type
    scene.cycles.device = backend.scene_device
    return devices


def list_devices(backend: Backend | None) -> Listing:
    preferences = cycles_preferences()
    preferences.refresh_devices()
    return Listing(
        devices=[
            Device.of(entry)
            for entry in preferences.devices
            if backend is None or entry.type == backend.device_type
        ]
    )


def render(backend: Backend, blend: Path, settings: Settings, output: str) -> Rendered:
    scene = load(blend)
    configure(scene, settings)
    devices = select(scene, backend)
    scene.render.filepath = output
    started = time.monotonic()
    result = bpy.ops.render.render(write_still=True)
    if result != {"FINISHED"}:
        raise RuntimeError(f"the render ended with {sorted(result)}")
    return Rendered(
        selected=devices,
        blend=str(blend),
        scene=scene.name,
        settings=settings,
        seconds=round(time.monotonic() - started, 3),
        output=output,
    )


def main(arguments: Sequence[str]) -> None:
    parser = argparse.ArgumentParser(prog="ftlproxy-cycles")
    parser.add_argument("--report-fd", type=int, required=True, help="the file of the report")
    commands = parser.add_subparsers(required=True)
    devices = commands.add_parser("devices", help="list the devices of Cycles")
    devices.add_argument("--device", choices=Backend.__members__, help="the type of the devices")
    devices.set_defaults(
        run=lambda options: list_devices(
            Backend[options.device] if options.device is not None else None
        )
    )
    rendering = commands.add_parser("render", help="render a scene to a PNG file")
    rendering.add_argument("--scenes", type=Path, required=True, help="the directory of the scenes")
    rendering.add_argument("--device", choices=Backend.__members__, required=True)
    rendering.add_argument("--output", required=True, help="the PNG file")
    rendering.add_argument("--blend", type=Path, required=True, help="the .blend file of the scene")
    rendering.add_argument("--width", type=int, required=True)
    rendering.add_argument("--height", type=int, required=True)
    rendering.add_argument("--samples", type=int, required=True, help="the samples per pixel")
    rendering.add_argument("--seed", type=int, required=True)
    rendering.set_defaults(
        run=lambda options: render(
            Backend[options.device],
            blend=options.scenes / options.blend,
            settings=Settings(
                width=options.width,
                height=options.height,
                samples=options.samples,
                seed=options.seed,
            ),
            output=options.output,
        )
    )
    options = parser.parse_args(arguments)
    report = options.run(options)
    with open(options.report_fd, "w", closefd=False) as out:
        json.dump(dataclasses.asdict(report), out, indent=2)
        out.write("\n")


main(sys.argv[sys.argv.index("--") + 1 :])
