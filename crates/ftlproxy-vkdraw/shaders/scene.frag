// SPDX-License-Identifier: GPL-3.0-only


#version 450

layout(set = 0, binding = 0) uniform sampler2D scene_texture;

layout(push_constant) uniform Draw {
    vec4 color;
    uint textured;
} draw;

layout(location = 0) in vec2 texture_coordinates;

layout(location = 0) out vec4 color;

void main() {
    color = draw.textured != 0u ? texture(scene_texture, texture_coordinates) : draw.color;
}
