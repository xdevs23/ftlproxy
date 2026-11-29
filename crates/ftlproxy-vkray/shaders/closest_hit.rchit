// SPDX-License-Identifier: GPL-3.0-only


#version 460
#extension GL_EXT_ray_tracing : require
#extension GL_GOOGLE_include_directive : require

#include "common.glsl"

layout(location = PRIMARY_PAYLOAD) rayPayloadInEXT Hit hit;

void main() {
    hit.instance = uint(gl_InstanceCustomIndexEXT);
    hit.primitive = uint(gl_PrimitiveID);
    hit.t = gl_HitTEXT;
    hit.normal = world_normal(hit.instance, hit.primitive, mat3(gl_WorldToObjectEXT));
}
