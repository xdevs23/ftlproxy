// SPDX-License-Identifier: GPL-3.0-only


#include "interface.glsl"

struct Hit {
    uint instance;
    uint primitive;
    float t;
    vec3 normal;
};

layout(set = 0, binding = SCENE_BINDING) uniform accelerationStructureEXT scene;
layout(std430, set = 0, binding = MATERIALS_BINDING) readonly buffer Materials {
    Material materials[];
};
layout(std430, set = 0, binding = NORMALS_BINDING) readonly buffer Normals {
    vec4 normals[];
};
layout(std430, set = 0, binding = PIXELS_BINDING) writeonly buffer Pixels {
    Pixel pixels[];
};

vec3 primary_direction(uvec2 pixel) {
    return normalize(view.corner + (float(pixel.x) + 0.5) * view.step_x
        + (float(pixel.y) + 0.5) * view.step_y);
}

vec3 world_normal(uint instance, uint primitive, mat3 world_to_object) {
    vec3 normal = normals[materials[instance].first_normal + primitive].xyz;
    return normalize(normal * world_to_object);
}

vec3 shadow_origin(vec3 point, vec3 normal) {
    return point + view.shadow_offset * normal;
}

Pixel shade(uint instance, uint primitive, vec3 normal, bool shadowed) {
    float lambert = shadowed ? 0.0 : max(dot(normal, view.light), 0.0);
    vec3 color = materials[instance].albedo * (view.ambient + view.diffuse * lambert);
    return Pixel(color, instance, primitive, shadowed ? 1u : 0u);
}

Pixel sky() {
    return Pixel(view.sky, NO_HIT, NO_HIT, 0u);
}

void write_pixel(uvec2 pixel, Pixel value) {
    pixels[pixel.y * view.width + pixel.x] = value;
}
