// SPDX-License-Identifier: GPL-3.0-only

#version 460 core

uniform vec4 flat_color;

out vec4 color;

void main() {
    color = flat_color;
}
