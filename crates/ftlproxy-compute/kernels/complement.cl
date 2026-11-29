// SPDX-License-Identifier: GPL-3.0-only

kernel void complement(global uint *values, uint seed) {
    size_t index = get_global_id(0);
    values[index] = ~values[index] ^ seed;
}
