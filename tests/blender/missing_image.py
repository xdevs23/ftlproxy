# SPDX-License-Identifier: GPL-3.0-only

import argparse
import sys

import bpy


def keep_in_saved_file(image: bpy.types.Image) -> None:
    image.use_fake_user = True


def main(arguments: list[str]) -> None:
    parser = argparse.ArgumentParser(prog="missing_image")
    parser.add_argument("blend", help="the .blend file to copy")
    parser.add_argument("output", help="the copy")
    options = parser.parse_args(arguments)
    bpy.ops.wm.open_mainfile(filepath=options.blend, load_ui=False)
    image = bpy.data.images.new("missing", width=4, height=4)
    image.source = "FILE"
    image.filepath = "//missing.png"
    keep_in_saved_file(image)
    bpy.ops.wm.save_as_mainfile(filepath=options.output)


main(sys.argv[sys.argv.index("--") + 1 :])
