// SPDX-License-Identifier: GPL-3.0-only


#version 460
#extension GL_EXT_ray_tracing : require
#extension GL_GOOGLE_include_directive : require

#include "interface.glsl"

layout(location = SHADOW_PAYLOAD) rayPayloadInEXT uint occluded;

void main() {
    occluded = 0u;
}
