// SPDX-License-Identifier: GPL-3.0-only

#version 460 core

uniform vec4 rect_left_bottom_right_top;
uniform float depth_zero_near_one_far;
uniform vec2 target_size;

out vec2 uv;

void main() {
    vec2 corner = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));
    uv = corner;
    vec2 pixel = mix(rect_left_bottom_right_top.xy, rect_left_bottom_right_top.zw, corner);
    gl_Position = vec4(pixel / target_size * 2.0 - 1.0, depth_zero_near_one_far * 2.0 - 1.0, 1.0);
}
