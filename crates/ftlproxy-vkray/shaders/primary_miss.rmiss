// SPDX-License-Identifier: GPL-3.0-only


#version 460
#extension GL_EXT_ray_tracing : require
#extension GL_GOOGLE_include_directive : require

#include "common.glsl"

layout(location = PRIMARY_PAYLOAD) rayPayloadInEXT Hit hit;

void main() {
    hit.instance = NO_HIT;
}
