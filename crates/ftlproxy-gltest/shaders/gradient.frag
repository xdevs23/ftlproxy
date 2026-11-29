// SPDX-License-Identifier: GPL-3.0-only

#version 460 core

out vec4 color;

void main() {
    ivec2 pixel = ivec2(gl_FragCoord.xy);
    color = vec4(float(pixel.x * 2), float(pixel.y * 2), 96.0, 255.0) / 255.0;
}
