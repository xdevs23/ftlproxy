// SPDX-License-Identifier: GPL-3.0-only

#version 460 core

uniform sampler2D palette;

in vec2 uv;

out vec4 color;

void main() {
    color = texture(palette, uv);
}
