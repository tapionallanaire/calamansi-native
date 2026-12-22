#version 450

// the PICA200's fragment stages for one draw, the texture units, fragment lighting and the six combiners, then the alpha test
// they follow the software rasterizer, which follows the hardware

layout(location = 0) in vec4 in_color;
layout(location = 1) in vec4 in_texcoords01;
layout(location = 2) in vec2 in_texcoord2;
layout(location = 3) noperspective in float in_depth;
layout(location = 4) in vec4 in_quaternion;
// the view vector, and in w texture coord set 0's w
layout(location = 5) in vec4 in_view;

layout(location = 0) out vec4 out_color;

// what decides the shape of the fragment stages comes in as specialization constants, a pipeline per combination,
// so the driver compiles away the combiners' switches and the stages a draw doesn't use
// per combiner stage the source, operand, combiner and scale registers, then the buffer update,
// the texture units' config, if lighting's on, the alpha test's switch and function, and the depth mode
layout(constant_id = 0) const uint SOURCE0 = 0u;
layout(constant_id = 1) const uint SOURCE1 = 0u;
layout(constant_id = 2) const uint SOURCE2 = 0u;
layout(constant_id = 3) const uint SOURCE3 = 0u;
layout(constant_id = 4) const uint SOURCE4 = 0u;
layout(constant_id = 5) const uint SOURCE5 = 0u;
layout(constant_id = 6) const uint OPERAND0 = 0u;
layout(constant_id = 7) const uint OPERAND1 = 0u;
layout(constant_id = 8) const uint OPERAND2 = 0u;
layout(constant_id = 9) const uint OPERAND3 = 0u;
layout(constant_id = 10) const uint OPERAND4 = 0u;
layout(constant_id = 11) const uint OPERAND5 = 0u;
layout(constant_id = 12) const uint COMBINER0 = 0u;
layout(constant_id = 13) const uint COMBINER1 = 0u;
layout(constant_id = 14) const uint COMBINER2 = 0u;
layout(constant_id = 15) const uint COMBINER3 = 0u;
layout(constant_id = 16) const uint COMBINER4 = 0u;
layout(constant_id = 17) const uint COMBINER5 = 0u;
layout(constant_id = 18) const uint SCALE0 = 0u;
layout(constant_id = 19) const uint SCALE1 = 0u;
layout(constant_id = 20) const uint SCALE2 = 0u;
layout(constant_id = 21) const uint SCALE3 = 0u;
layout(constant_id = 22) const uint SCALE4 = 0u;
layout(constant_id = 23) const uint SCALE5 = 0u;
layout(constant_id = 24) const uint UPDATE = 0u;
layout(constant_id = 25) const uint TEXTURE_CONFIG = 0u;
layout(constant_id = 26) const uint LIGHTING = 0u;
layout(constant_id = 27) const uint ALPHA_TEST = 0u;
layout(constant_id = 28) const uint DEPTH_MODE = 0u;
// set, a generic pipeline that reads the above from the draw's registers instead, to draw w/ while the one for its combination compiles
// it keeps lighting and the procedural texture's switch, lots of code it skips when they're off
// it masks the rest like hardware.rs masks the constants, so both draw the same
layout(constant_id = 29) const uint DYNAMIC = 0u;

layout(set = 0, binding = 0) uniform sampler2D texture0;
layout(set = 0, binding = 1) uniform sampler2D texture1;
layout(set = 0, binding = 2) uniform sampler2D texture2;

struct Light {
    vec4 specular0;
    vec4 specular1;
    vec4 diffuse;
    vec4 ambient;
    vec4 position;
    vec4 direction;
    vec4 spot;
    // bias and scale into the distance table
    vec4 distance;
    // x, 1 directional, 2 two sided, 4 and 8 geometric factors, 16 distance
    // attenuation, 32 spotlight, 64 shadowed, y, which light it is
    uvec4 flags;
};

layout(std140, set = 0, binding = 3) uniform Draw {
    // per stage the source, operand, combiner, constant and scale registers
    uvec4 tev[12];
    // the buffer update and buffer color registers, the alpha test and the texture unit config
    uvec4 misc;
    // per unit the config word and the border color
    uvec4 units[3];
    // x, 1 a w buffer, 2 depth from the fragment's z, y, lighting is on, z and w, the depth map's scale and offset
    uvec4 flags;
    // x, the config, y, how many lights, z, bump mapping, w, shadow
    uvec4 light_config;
    // x, fresnel into the primary alpha, y, into the secondary, z, clamp
    // highlights, w, 1 when the half vector is read, 2 the view vector
    uvec4 light_flags;
    // distribution 0 and 1, fresnel, reflection red, green and blue and the spotlight, each w/ if it's read, its input, abs and scale
    uvec4 lookups[7];
    vec4 global_ambient;
    Light lights[8];
    // the procedural texture's registers, the config, the noise's u and v and its frequencies, then its table's config and offset
    uvec4 proctex[2];
    // x, the fog's color
    uvec4 fog;
};

// a combiner stage's source, operand, combiner and scale registers, the pipeline's constants or, if generic, the draw's
uvec4 stage_registers(uint stage, uvec4 constants) {
    if (DYNAMIC == 0u) {
        return constants;
    }
    uvec4 registers = tev[stage * 2u];
    return uvec4(registers.x & 0x0FFF0FFFu, registers.y & 0x00777FFFu, registers.z & 0x000F000Fu, tev[stage * 2u + 1u].x & 0x00030003u);
}

layout(std430, set = 0, binding = 4) readonly buffer Tables {
    // 24 tables of 256 entries, a value and the step to the next, then the
    // procedural texture's noise, color map and alpha map, 128 entries
    // each, and its 256 colors and their steps, two pairs an entry, then
    // the fog's 128, a value and a step
    vec2 tables[];
};

const uint PROCTEX_MAPS = 24u * 256u;
const uint PROCTEX_COLORS = PROCTEX_MAPS + 3u * 128u;
const uint PROCTEX_STEPS = PROCTEX_COLORS + 2u * 256u;
const uint FOG_TABLE = PROCTEX_STEPS + 2u * 256u;

const uint DISTRIBUTION0 = 0u;
const uint DISTRIBUTION1 = 1u;
const uint FRESNEL = 3u;
const uint REFLECT_BLUE = 4u;
const uint REFLECT_GREEN = 5u;
const uint REFLECT_RED = 6u;
const uint SPOTLIGHT = 8u;
const uint DISTANCE = 16u;

vec4 unpack_color(uint value) {
    return unpackUnorm4x8(value);
}

// a texture unit's sample, w/ v = 0 at the bottom row like the PICA has it and the border color outside the
// texture where the unit clamps to it
vec4 sample_unit(uint unit, vec2 uv) {
    uint config = units[unit].x;
    uint wrap_t = (config >> 8) & 7u;
    uint wrap_s = (config >> 12) & 7u;
    // precise like the combiners, the driver may still interpolate the coord itself a hair apart from one shader to another
    // units[unit].z != 0 holds (tex_height, surface_height) to sample a bottom-up color surface directly
    precise float raw_t = 1.0 - uv.y;
    precise vec2 st = vec2(uv.x, raw_t);
    if (units[unit].z != 0u) {
        st.y = 1.0 - raw_t * (float(units[unit].z) / float(units[unit].w));
    }
    // sampled b4 the border gets decided for each fragment,
    // so a texture pack's picture picks which of its sizes to draw w/ from all of a fragment's neighbors
    vec4 sampled;
    if (unit == 0u) {
        sampled = texture(texture0, st);
    } else if (unit == 1u) {
        sampled = texture(texture1, st);
    } else {
        sampled = texture(texture2, st);
    }
    bool border_s = (wrap_s & 3u) == 1u && (st.x < 0.0 || st.x >= 1.0);
    bool border_t = (wrap_t & 3u) == 1u && (raw_t < 0.0 || raw_t >= 1.0);
    return border_s || border_t ? unpack_color(units[unit].y) : sampled;
}

precise float lookup(uint table, uint entry, float delta) {
    vec2 value = tables[table * 256u + entry];
    return value.x + value.y * delta;
}

// a procedural texture map read at a coordinate from 0 to 1
precise float proctex_lookup(uint map, float coordinate) {
    float at = coordinate * 128.0;
    uint entry = min(uint(max(at, 0.0)), 127u);
    vec2 value = tables[PROCTEX_MAPS + map * 128u + entry];
    return value.x + (at - float(entry)) * value.y;
}

vec4 proctex_color(uint entry, uint base) {
    return vec4(tables[base + entry * 2u], tables[base + entry * 2u + 1u]);
}

// a pseudo random value from -1 to 1 for a point of the noise's grid
float proctex_random(uint x, uint y) {
    const uint rows[16] = uint[16](0u, 4u, 10u, 8u, 4u, 9u, 7u, 12u, 5u, 15u, 13u, 14u, 11u, 15u, 2u, 11u);
    const uint mixes[16] = uint[16](10u, 2u, 15u, 8u, 0u, 7u, 4u, 5u, 5u, 13u, 2u, 6u, 13u, 9u, 3u, 14u);
    uint u = (((x % 9u + 2u) * 3u) & 0xFu) ^ rows[(x / 9u) & 0xFu];
    uint v = (((y % 9u + 2u) * 3u) & 0xFu) ^ rows[(y / 9u) & 0xFu];
    if ((u & 3u) == 1u) {
        v += 4u;
    }
    v ^= (u & 1u) * 6u;
    v += 10u + u;
    v &= 0xFu;
    v ^= mixes[u];
    return -1.0 + float(v) * 2.0 / 15.0;
}

float proctex_shift(float other, uint mode, uint clamping) {
    float amount = clamping == 3u ? 1.0 : 0.5;
    int o = int(other);
    if (mode == 1u) {
        return amount * float((o / 2) % 2);
    } else if (mode == 2u) {
        return amount * float(((o + 1) / 2) % 2);
    }
    return 0.0;
}

precise float proctex_clamp(float c, uint mode) {
    switch (mode) {
        case 0u: return c > 1.0 ? 0.0 : c;
        case 1u: return min(c, 1.0);
        case 2u: return c - floor(c);
        case 3u: {
            int whole = int(c);
            float part = c - float(whole);
            return (whole % 2) == 0 ? part : 1.0 - part;
        }
        case 4u: return c <= 0.5 ? 0.0 : 1.0;
        default: return clamp(c, 0.0, 1.0);
    }
}

precise float proctex_combine(float u, float v, uint function) {
    float len = sqrt(u * u + v * v);
    switch (function) {
        case 0u: return u;
        case 1u: return u * u;
        case 2u: return v;
        case 3u: return v * v;
        case 4u: return (u + v) * 0.5;
        case 5u: return (u * u + v * v) * 0.5;
        case 6u: return min(len, 1.0);
        case 7u: return min(u, v);
        case 8u: return max(u, v);
        case 9u: return min(((u + v) * 0.5 + len) * 0.5, 1.0);
        default: return 0.0;
    }
}

// texture 3, made up from its coords like the software rasterizer has it, precise like the combiners are, same for lighting
precise vec4 procedural(vec2 uv) {
    uint config = proctex[0].x;
    uvec2 clamps = uvec2(config & 7u, (config >> 3) & 7u);
    float u = abs(uv.x);
    float v = abs(uv.y);
    vec2 shifts = vec2(proctex_shift(v, (config >> 16) & 3u, clamps.x), proctex_shift(u, (config >> 18) & 3u, clamps.y));
    if ((config & (1u << 15)) != 0u) {
        uint noise_u = proctex[0].y;
        uint noise_v = proctex[0].z;
        vec2 frequency = unpackHalf2x16(proctex[0].w);
        float x = 9.0 * frequency.x * abs(u + float(noise_u >> 16) / 4096.0);
        float y = 9.0 * frequency.y * abs(v + float(noise_v >> 16) / 4096.0);
        uint xi = uint(x);
        uint yi = uint(y);
        float xf = x - float(xi);
        float yf = y - float(yi);
        float g0 = proctex_random(xi, yi) * (xf + yf);
        float g1 = proctex_random(xi + 1u, yi) * (xf + yf - 1.0);
        float g2 = proctex_random(xi, yi + 1u) * (xf + yf - 1.0);
        float g3 = proctex_random(xi + 1u, yi + 1u) * (xf + yf - 2.0);
        float s = proctex_lookup(0u, xf);
        float t = proctex_lookup(0u, yf);
        float noise = mix(mix(g0, g1, s), mix(g2, g3, s), t);
        u = abs(u + noise * float(int(noise_u << 16) >> 16) / 4095.0);
        v = abs(v + noise * float(int(noise_v << 16) >> 16) / 4095.0);
    }
    u = proctex_clamp(u + shifts.x, clamps.x);
    v = proctex_clamp(v + shifts.y, clamps.y);

    float coordinate = proctex_lookup(1u, proctex_combine(u, v, (config >> 6) & 0xFu));
    uint lut = proctex[1].x;
    float width = float((lut >> 11) & 0xFFu);
    float at = float(proctex[1].y & 0xFFu) + coordinate * max(width - 1.0, 0.0);
    uint filtering = lut & 7u;
    vec4 color;
    if (filtering == 1u || filtering == 3u || filtering == 5u) {
        uint entry = min(uint(max(at, 0.0)), 255u);
        color = proctex_color(entry, PROCTEX_COLORS) + (at - float(entry)) * proctex_color(entry, PROCTEX_STEPS);
    } else {
        color = proctex_color(min(uint(max(round(at), 0.0)), 255u), PROCTEX_COLORS);
    }
    color = clamp(color / 255.0, 0.0, 1.0);
    // alpha of its own skips the color table, the map gives it
    if ((config & (1u << 14)) != 0u) {
        color.a = clamp(proctex_lookup(2u, proctex_combine(u, v, (config >> 10) & 0xFu)), 0.0, 1.0);
    }
    return color;
}

precise vec3 rotate(vec4 q, vec3 v) {
    vec3 inner = cross(q.xyz, v);
    return v + 2.0 * cross(q.xyz, inner + v * q.w);
}

precise float quantize(float c) {
    return floor(clamp(c, 0.0, 1.0) * 255.0) / 255.0;
}

vec4 pick_texture(uint idx, vec4 t0, vec4 t1, vec4 t2, vec4 t3) {
    if (idx == 0u) return t0;
    if (idx == 1u) return t1;
    if (idx == 2u) return t2;
    return t3;
}

float eval_light_lookup(
    uint i, uint table, uvec4 l, uint config, bool two_sided,
    vec3 normal, vec3 tangent, vec3 norm_view, vec3 light_vector, vec3 half_unit, vec3 spot_dir
) {
    float result = 0.0;
    switch (l.y) {
        case 0u: result = dot(normal, half_unit); break;
        case 1u: result = dot(norm_view, half_unit); break;
        case 2u: result = dot(normal, norm_view); break;
        case 3u: result = dot(light_vector, normal); break;
        case 4u: result = dot(light_vector, spot_dir); break;
        case 5u:
            if (config == 8u) {
                float along = dot(normal, half_unit);
                result = dot(half_unit - normal * along, tangent);
            }
            break;
        default: break;
    }
    uint entry;
    float delta;
    if (l.z != 0u) {
        result = two_sided ? abs(result) : max(result, 0.0);
        float e = clamp(floor(result * 256.0), 0.0, 255.0);
        entry = uint(e);
        delta = result * 256.0 - e;
    } else {
        // the signed index wraps into the upper half of the table
        float e = clamp(floor(result * 128.0), -128.0, 127.0);
        entry = uint(int(e)) & 0xFFu;
        delta = result * 128.0 - e;
    }
    return uintBitsToFloat(l.w) * lookup(table, entry, delta);
}

// what fragment lighting leaves in the primary and secondary colors
void shade(vec4 t0, vec4 t1, vec4 t2, vec4 t3, out vec4 diffuse_out, out vec4 specular_out) {
    const bool L_SPEC = DYNAMIC == 0u;
    const uint SPEC_COUNT = L_SPEC ? ((LIGHTING >> 1) & 0xFu) : 8u;
    const uint SPEC_BUMP = (LIGHTING >> 12) & 3u;
    const bool SPEC_SHADOW = (LIGHTING & (1u << 14)) != 0u;
    const bool SPEC_ANISO = (LIGHTING & (1u << 15)) != 0u;
    const bool SPEC_HALF = (LIGHTING & (1u << 16)) != 0u;
    const bool SPEC_VIEW = (LIGHTING & (1u << 17)) != 0u;
    const bool SPEC_POINT = (LIGHTING & (1u << 18)) != 0u;
    const bool SPEC_DIST = (LIGHTING & (1u << 19)) != 0u;
    const bool SPEC_GEO = (LIGHTING & (1u << 20)) != 0u;
    const bool SPEC_SPOT = (LIGHTING & (1u << 21)) != 0u;

    uint config = light_config.x;
    float length_q = length(in_quaternion);
    vec4 q = length_q > 0.0 ? in_quaternion / length_q : vec4(0.0, 0.0, 0.0, 1.0);

    uint shadow_word = light_config.w;
    vec4 shadow = vec4(1.0);
    if ((!L_SPEC || SPEC_SHADOW) && (shadow_word & 1u) != 0u) {
        shadow = pick_texture((shadow_word >> 4) & 3u, t0, t1, t2, t3);
        if ((shadow_word & 0x100u) != 0u) {
            shadow = vec4(1.0) - shadow;
        }
    }

    vec3 surface_normal = vec3(0.0, 0.0, 1.0);
    vec3 surface_tangent = vec3(1.0, 0.0, 0.0);
    if (!L_SPEC || SPEC_BUMP != 0u) {
        uint bump = light_config.z;
        uint bump_mode = L_SPEC ? SPEC_BUMP : (bump & 3u);
        if (bump_mode == 1u) {
            surface_normal = pick_texture((bump >> 4) & 3u, t0, t1, t2, t3).xyz * 2.0 - 1.0;
            if ((bump & 0x100u) != 0u) {
                surface_normal.z = sqrt(max(1.0 - dot(surface_normal.xy, surface_normal.xy), 0.0));
            }
        } else if (bump_mode == 2u) {
            surface_tangent = pick_texture((bump >> 4) & 3u, t0, t1, t2, t3).xyz * 2.0 - 1.0;
        }
    }
    vec3 normal = rotate(q, surface_normal);
    vec3 tangent = (!L_SPEC ? (config == 8u) : SPEC_ANISO) ? rotate(q, surface_tangent) : surface_tangent;
    bool needs_half = L_SPEC ? SPEC_HALF : ((light_flags.w & 1u) != 0u);
    bool needs_view = L_SPEC ? SPEC_VIEW : ((light_flags.w & 2u) != 0u);
    vec3 view = in_view.xyz;
    vec3 norm_view = needs_view ? normalize(view) : vec3(0.0);

    precise vec4 diffuse_sum = vec4(0.0, 0.0, 0.0, 1.0);
    precise vec4 specular_sum = vec4(0.0, 0.0, 0.0, 1.0);
    uint count = L_SPEC ? SPEC_COUNT : light_config.y;
    for (uint slot = 0u; slot < SPEC_COUNT; slot++) {
        if (!L_SPEC && slot >= count) {
            break;
        }
        uint lflags = lights[slot].flags.x;
        uint number = lights[slot].flags.y;
        bool two_sided = (lflags & 2u) != 0u;
        vec3 light_vector = (!L_SPEC || SPEC_POINT)
            ? ((lflags & 1u) != 0u ? lights[slot].direction.xyz : normalize(lights[slot].position.xyz + view))
            : lights[slot].direction.xyz;
        vec3 half_vector = vec3(0.0);
        vec3 half_unit = vec3(0.0);
        if (needs_half) {
            half_vector = norm_view + light_vector;
            half_unit = normalize(half_vector);
        }

        float distance = 1.0;
        if ((!L_SPEC || SPEC_DIST) && (lflags & 16u) != 0u) {
            vec3 offset = -view - lights[slot].position.xyz;
            float place = clamp(lights[slot].distance.y * length(offset) + lights[slot].distance.x, 0.0, 1.0);
            float entry = clamp(floor(place * 256.0), 0.0, 255.0);
            distance = lookup(DISTANCE + number, uint(entry), place * 256.0 - entry);
        }

        vec3 spot_dir = (!L_SPEC || SPEC_SPOT) ? lights[slot].spot.xyz : vec3(0.0);
        float v0 = ((!L_SPEC || (LIGHTING & (1u << 5)) != 0u) && lookups[0].x != 0u)
            ? eval_light_lookup(0u, DISTRIBUTION0, lookups[0], config, two_sided, normal, tangent, norm_view, light_vector, half_unit, spot_dir) : 1.0;
        float v1 = ((!L_SPEC || (LIGHTING & (1u << 6)) != 0u) && lookups[1].x != 0u)
            ? eval_light_lookup(1u, DISTRIBUTION1, lookups[1], config, two_sided, normal, tangent, norm_view, light_vector, half_unit, spot_dir) : 1.0;
        float v2 = ((!L_SPEC || (LIGHTING & (1u << 7)) != 0u) && lookups[2].x != 0u)
            ? eval_light_lookup(2u, FRESNEL, lookups[2], config, two_sided, normal, tangent, norm_view, light_vector, half_unit, spot_dir) : 1.0;
        float v3 = ((!L_SPEC || (LIGHTING & (1u << 8)) != 0u) && lookups[3].x != 0u)
            ? eval_light_lookup(3u, REFLECT_RED, lookups[3], config, two_sided, normal, tangent, norm_view, light_vector, half_unit, spot_dir) : 1.0;
        float v4 = ((!L_SPEC || (LIGHTING & (1u << 9)) != 0u) && lookups[4].x != 0u)
            ? eval_light_lookup(4u, REFLECT_GREEN, lookups[4], config, two_sided, normal, tangent, norm_view, light_vector, half_unit, spot_dir) : 1.0;
        float v5 = ((!L_SPEC || (LIGHTING & (1u << 10)) != 0u) && lookups[5].x != 0u)
            ? eval_light_lookup(5u, REFLECT_BLUE, lookups[5], config, two_sided, normal, tangent, norm_view, light_vector, half_unit, spot_dir) : 1.0;
        float v6 = ((!L_SPEC || SPEC_SPOT) && lookups[6].x != 0u && (lflags & 32u) != 0u)
            ? eval_light_lookup(6u, SPOTLIGHT + number, lookups[6], config, two_sided, normal, tangent, norm_view, light_vector, half_unit, spot_dir) : 1.0;

        float spot = v6;
        vec3 reflect_color = vec3(v3, ((!L_SPEC || (LIGHTING & (1u << 9)) != 0u) && lookups[4].x != 0u) ? v4 : v3, ((!L_SPEC || (LIGHTING & (1u << 10)) != 0u) && lookups[5].x != 0u) ? v5 : v3);
        vec3 specular0 = lights[slot].specular0.rgb * v0;
        vec3 specular1 = v1 * reflect_color * lights[slot].specular1.rgb;

        // only the last light applies fresnel
        if ((!L_SPEC || (LIGHTING & (1u << 7)) != 0u) && slot == count - 1u && lookups[2].x != 0u) {
            if (light_flags.x != 0u) {
                diffuse_sum.a = v2;
            }
            if (light_flags.y != 0u) {
                specular_sum.a = v2;
            }
        }

        float facing = dot(light_vector, normal);
        facing = two_sided ? abs(facing) : max(facing, 0.0);
        float highlights = light_flags.z != 0u && facing == 0.0 ? 0.0 : 1.0;
        if ((!L_SPEC || SPEC_GEO) && (lflags & 12u) != 0u) {
            float length2 = dot(half_vector, half_vector);
            float factor = length2 == 0.0 ? 0.0 : min(facing / length2, 1.0);
            if ((lflags & 4u) != 0u) {
                specular0 *= factor;
            }
            if ((lflags & 8u) != 0u) {
                specular1 *= factor;
            }
        }

        bool shadowed = (!L_SPEC || SPEC_SHADOW) && (lflags & 64u) != 0u && (shadow_word & 1u) != 0u;
        vec3 shadow_primary = shadowed && (shadow_word & 0x200u) != 0u ? shadow.rgb : vec3(1.0);
        vec3 shadow_secondary = shadowed && (shadow_word & 0x400u) != 0u ? shadow.rgb : vec3(1.0);
        vec3 diffuse = (lights[slot].diffuse.rgb * facing + lights[slot].ambient.rgb) * distance * spot;
        vec3 specular = (specular0 + specular1) * highlights * distance * spot;
        diffuse_sum.rgb += diffuse * shadow_primary;
        specular_sum.rgb += specular * shadow_secondary;
    }

    if ((!L_SPEC || SPEC_SHADOW) && (shadow_word & 0x800u) != 0u) {
        if (light_flags.x != 0u) {
            diffuse_sum.a *= shadow.a;
        }
        if (light_flags.y != 0u) {
            specular_sum.a *= shadow.a;
        }
    }
    diffuse_sum.rgb += global_ambient.rgb;
    diffuse_out = vec4(quantize(diffuse_sum.r), quantize(diffuse_sum.g), quantize(diffuse_sum.b), quantize(diffuse_sum.a));
    specular_out = vec4(quantize(specular_sum.r), quantize(specular_sum.g), quantize(specular_sum.b), quantize(specular_sum.a));
}

precise vec3 color_operand(vec4 s, uint operand) {
    switch (operand) {
        case 0x1u: return vec3(1.0) - s.rgb;
        case 0x2u: return vec3(s.a);
        case 0x3u: return vec3(1.0 - s.a);
        case 0x4u: return vec3(s.r);
        case 0x5u: return vec3(1.0 - s.r);
        case 0x8u: return vec3(s.g);
        case 0x9u: return vec3(1.0 - s.g);
        case 0xCu: return vec3(s.b);
        case 0xDu: return vec3(1.0 - s.b);
        default: return s.rgb;
    }
}

precise float alpha_operand(vec4 s, uint operand) {
    switch (operand) {
        case 0x0u: return s.a;
        case 0x1u: return 1.0 - s.a;
        case 0x2u: return s.r;
        case 0x3u: return 1.0 - s.r;
        case 0x4u: return s.g;
        case 0x5u: return 1.0 - s.g;
        case 0x6u: return s.b;
        default: return 1.0 - s.b;
    }
}

// the ops' results are precise so the driver fuses no multiply into an add
// it'd do that one way where it knows the op and another where the generic shader doesn't, rounding differently
vec3 combine_rgb(uint op, vec3 a, vec3 b, vec3 c) {
    precise vec3 result;
    switch (op) {
        case 0u: result = a; break;
        case 1u: result = a * b; break;
        case 2u: result = min(a + b, vec3(1.0)); break;
        case 3u: result = clamp(a + b - 0.5, 0.0, 1.0); break;
        case 4u: result = a * c + b * (vec3(1.0) - c); break;
        case 5u: result = max(a - b, vec3(0.0)); break;
        case 6u:
        case 7u: {
            // both inputs are signed values packed into 0 to 1
            float d = clamp(dot(a * 2.0 - 1.0, b * 2.0 - 1.0), 0.0, 1.0);
            result = vec3(d);
            break;
        }
        case 8u: result = min(a * b + c, vec3(1.0)); break;
        default: result = min(a + b, vec3(1.0)) * c; break;
    }
    return result;
}

float combine_alpha(uint op, float a, float b, float c) {
    precise float result;
    switch (op) {
        case 0u: result = a; break;
        case 1u: result = a * b; break;
        case 2u: result = min(a + b, 1.0); break;
        case 3u: result = clamp(a + b - 0.5, 0.0, 1.0); break;
        case 4u: result = a * c + b * (1.0 - c); break;
        case 5u: result = max(a - b, 0.0); break;
        case 6u:
        case 7u: result = a; break;
        case 8u: result = min(a * b + c, 1.0); break;
        default: result = min(a + b, 1.0) * c; break;
    }
    return result;
}

uint operation(uint raw) {
    uint op = raw & 0xFu;
    return op > 9u ? 9u : op;
}

float scale_factor(uint raw) {
    uint s = raw & 3u;
    return s == 1u ? 2.0 : s == 2u ? 4.0 : 1.0;
}

bool compare(uint function, float value, float reference) {
    switch (function) {
        case 0u: return false;
        case 1u: return true;
        case 2u: return value == reference;
        case 3u: return value != reference;
        case 4u: return value < reference;
        case 5u: return value <= reference;
        case 6u: return value > reference;
        default: return value >= reference;
    }
}

// a source's value for a combiner stage
vec4 source_value(uint s, vec4 primary, vec4 fragment_primary, vec4 fragment_secondary, vec4 textures[4], vec4 previous, vec4 held, vec4 constant) {
    switch (s) {
        case 0x0u: return primary;
        case 0x1u: return fragment_primary;
        case 0x2u: return fragment_secondary;
        case 0x3u: return textures[0];
        case 0x4u: return textures[1];
        case 0x5u: return textures[2];
        case 0x6u: return textures[3];
        case 0xDu: return held;
        case 0xEu: return constant;
        default: return previous;
    }
}

// one combiner stage, its registers and the buffer update register are constant in each pipeline except the generic one
void combine_stage(
    uint stage, uvec4 registers, uint update,
    vec4 primary, vec4 fragment_primary, vec4 fragment_secondary, vec4 textures[4],
    inout vec4 previous, inout vec4 held, inout vec4 next_buffer
) {
    uint source = registers.x;
    uint operand = registers.y;
    uint combiner = registers.z;
    uint scale = registers.w;
    // a stage handing the previous color on as is changes nothing, the color's between 0 and 1 already
    // titles leave most stages like that, and the generic shader, which can't drop them at compile time, skips them at run time
    bool passes = (source & 0x000F000Fu) == 0x000F000Fu && (operand & 0x700Fu) == 0u
        && (combiner & 0x000F000Fu) == 0u && scale == 0u;
    if (!passes) {
        vec4 constant = unpack_color(tev[stage * 2u].w);
        vec4 rgb_in[3];
        vec4 alpha_in[3];
        for (uint i = 0u; i < 3u; i++) {
            rgb_in[i] = source_value((source >> (i * 4u)) & 0xFu, primary, fragment_primary, fragment_secondary, textures, previous, held, constant);
            alpha_in[i] = source_value((source >> (16u + i * 4u)) & 0xFu, primary, fragment_primary, fragment_secondary, textures, previous, held, constant);
        }
        uint color_op = operation(combiner);
        uint alpha_op = operation(combiner >> 16);
        vec3 rgb = combine_rgb(
            color_op,
            color_operand(rgb_in[0], operand & 0xFu),
            color_operand(rgb_in[1], (operand >> 4) & 0xFu),
            color_operand(rgb_in[2], (operand >> 8) & 0xFu)
        );
        float alpha = color_op == 7u
            ? rgb.r
            : combine_alpha(
                alpha_op,
                alpha_operand(alpha_in[0], (operand >> 12) & 0x7u),
                alpha_operand(alpha_in[1], (operand >> 16) & 0x7u),
                alpha_operand(alpha_in[2], (operand >> 20) & 0x7u)
            );
        precise vec4 scaled = clamp(vec4(rgb * scale_factor(scale), alpha * scale_factor(scale >> 16)), 0.0, 1.0);
        previous = scaled;
    }

    held = next_buffer;
    if (stage < 4u) {
        if ((update & (0x100u << stage)) != 0u) {
            next_buffer.rgb = previous.rgb;
        }
        if ((update & (0x1000u << stage)) != 0u) {
            next_buffer.a = previous.a;
        }
    }
}

#ifdef WRITES_DEPTH
// what the GPU shaded maps z/w itself, which the clipper got exactly, precise like the combiners
// built like that only for a w buffer and for a depth map the viewport can't hold,
// the rest leave depth to the rasterizer, which lets the GPU skip what's hidden b4 shading it
float fragment_depth() {
    precise float depth = in_depth;
    uint depth_mode = DYNAMIC != 0u ? flags.x : DEPTH_MODE;
    if ((depth_mode & 2u) != 0u) {
        depth = -gl_FragCoord.z * uintBitsToFloat(flags.z) + uintBitsToFloat(flags.w);
    }
    if ((depth_mode & 1u) != 0u) {
        depth /= gl_FragCoord.w;
    }
    return clamp(depth, 0.0, 1.0);
}
#else
// the viewport mapped the depth like the PICA does
float fragment_depth() {
    return gl_FragCoord.z;
}
#endif

float early_alpha_arg(uint asrc, uint aoper, vec4 primary, vec4 textures[4], float e_prev, float e_held, vec4 constant) {
    if (asrc == 0xDu) {
        return (aoper == 1u) ? (1.0 - e_held) : e_held;
    }
    if (asrc == 0xFu || (asrc > 0x6u && asrc < 0xDu)) {
        return (aoper == 1u) ? (1.0 - e_prev) : e_prev;
    }
    vec4 v = (asrc == 0x0u) ? primary
        : (asrc == 0x3u) ? textures[0]
        : (asrc == 0x4u) ? textures[1]
        : (asrc == 0x5u) ? textures[2]
        : (asrc == 0x6u) ? textures[3]
        : constant;
    return alpha_operand(v, aoper);
}

void early_alpha_stage(
    uint stage, uvec4 r,
    vec4 primary, vec4 textures[4],
    inout float e_prev, inout float e_held, inout float e_next
) {
    uint src = r.x;
    uint op = r.y;
    uint comb = r.z;
    uint sc = r.w;
    bool passes = (src & 0x000F000Fu) == 0x000F000Fu && (op & 0x700Fu) == 0u
        && (comb & 0x000F000Fu) == 0u && sc == 0u;
    if (!passes) {
        vec4 constant = unpack_color(tev[stage * 2u].w);
        float a0 = early_alpha_arg((src >> 16u) & 0xFu, (op >> 12u) & 0x7u, primary, textures, e_prev, e_held, constant);
        float a1 = early_alpha_arg((src >> 20u) & 0xFu, (op >> 16u) & 0x7u, primary, textures, e_prev, e_held, constant);
        float a2 = early_alpha_arg((src >> 24u) & 0xFu, (op >> 20u) & 0x7u, primary, textures, e_prev, e_held, constant);
        float a = combine_alpha(operation(comb >> 16u), a0, a1, a2);
        precise float scaled_a = clamp(a * scale_factor(sc >> 16u), 0.0, 1.0);
        e_prev = scaled_a;
    }
    e_held = e_next;
    if (stage < 4u && (UPDATE & (0x1000u << stage)) != 0u) {
        e_next = e_prev;
    }
}

void main() {
    vec4 primary = clamp(in_color, 0.0, 1.0);

    // the units the config turns on, unit 2 can read coord set 1 instead of its own
    uint texture_config = DYNAMIC != 0u ? (misc.w & 0x2307u) | (TEXTURE_CONFIG & 0x400u) : TEXTURE_CONFIG;
    vec4 textures[4] = vec4[4](vec4(0.0, 0.0, 0.0, 1.0), vec4(0.0, 0.0, 0.0, 1.0), vec4(0.0, 0.0, 0.0, 1.0), vec4(0.0, 0.0, 0.0, 1.0));
    if ((texture_config & 1u) != 0u) {
        // a projected texture (type 3 in bits 28 to 30 of the unit's config) divides its coords by set 0's w;
        // specialized via TEXTURE_CONFIG bit 14 so non-projected draws dead-strip in_view.w.
        bool projected = DYNAMIC != 0u ? (((units[0].x >> 28) & 7u) == 3u) : ((TEXTURE_CONFIG & 0x4000u) != 0u);
        textures[0] = sample_unit(0u, projected ? in_texcoords01.xy / in_view.w : in_texcoords01.xy);
    }
    if ((texture_config & 2u) != 0u) {
        textures[1] = sample_unit(1u, in_texcoords01.zw);
    }
    if ((texture_config & 4u) != 0u) {
        textures[2] = sample_unit(2u, (texture_config & (1u << 13)) != 0u ? in_texcoords01.zw : in_texcoord2);
    }
    if ((texture_config & (1u << 10)) != 0u) {
        uint set = min((texture_config >> 8) & 3u, 2u);
        textures[3] = procedural(set == 0u ? in_texcoords01.xy : (set == 1u ? in_texcoords01.zw : in_texcoord2));
    }

    // Early alpha-test discard before fragment lighting (ALPHA_TEST bit 7 set by host when
    // alpha test + lighting are active and no TEV stage's alpha depends on lighting/DOT3_RGBA/prev.rgb).
    bool early_alpha_done = false;
    if (DYNAMIC == 0u && (ALPHA_TEST & 0x80u) != 0u) {
        float e_prev = primary.a;
        float e_held = 0.0;
        float e_next = unpack_color(misc.y).a;
        early_alpha_stage(0u, uvec4(SOURCE0, OPERAND0, COMBINER0, SCALE0), primary, textures, e_prev, e_held, e_next);
        early_alpha_stage(1u, uvec4(SOURCE1, OPERAND1, COMBINER1, SCALE1), primary, textures, e_prev, e_held, e_next);
        early_alpha_stage(2u, uvec4(SOURCE2, OPERAND2, COMBINER2, SCALE2), primary, textures, e_prev, e_held, e_next);
        early_alpha_stage(3u, uvec4(SOURCE3, OPERAND3, COMBINER3, SCALE3), primary, textures, e_prev, e_held, e_next);
        early_alpha_stage(4u, uvec4(SOURCE4, OPERAND4, COMBINER4, SCALE4), primary, textures, e_prev, e_held, e_next);
        early_alpha_stage(5u, uvec4(SOURCE5, OPERAND5, COMBINER5, SCALE5), primary, textures, e_prev, e_held, e_next);
        precise float early_a = floor(e_prev * 255.0);
        if (!compare((ALPHA_TEST >> 4u) & 7u, early_a, float((misc.z >> 8u) & 0xFFu))) {
            discard;
        }
        early_alpha_done = true;
    }

    // w/o fragment lighting the primary fragment color is the vertex color and there's no specular term
    vec4 fragment_primary = primary;
    vec4 fragment_secondary = vec4(0.0, 0.0, 0.0, 1.0);
    if (LIGHTING != 0u) {
        shade(textures[0], textures[1], textures[2], textures[3], fragment_primary, fragment_secondary);
    }

    vec4 previous = primary;
    // the buffer lags a stage behind, the first stage reads zero, the second the configured buffer color
    vec4 held = vec4(0.0);
    vec4 next_buffer = unpack_color(misc.y);
    uint update = DYNAMIC != 0u ? misc.x & 0xFF00u : UPDATE;
    combine_stage(0u, stage_registers(0u, uvec4(SOURCE0, OPERAND0, COMBINER0, SCALE0)), update, primary, fragment_primary, fragment_secondary, textures, previous, held, next_buffer);
    combine_stage(1u, stage_registers(1u, uvec4(SOURCE1, OPERAND1, COMBINER1, SCALE1)), update, primary, fragment_primary, fragment_secondary, textures, previous, held, next_buffer);
    combine_stage(2u, stage_registers(2u, uvec4(SOURCE2, OPERAND2, COMBINER2, SCALE2)), update, primary, fragment_primary, fragment_secondary, textures, previous, held, next_buffer);
    combine_stage(3u, stage_registers(3u, uvec4(SOURCE3, OPERAND3, COMBINER3, SCALE3)), update, primary, fragment_primary, fragment_secondary, textures, previous, held, next_buffer);
    combine_stage(4u, stage_registers(4u, uvec4(SOURCE4, OPERAND4, COMBINER4, SCALE4)), update, primary, fragment_primary, fragment_secondary, textures, previous, held, next_buffer);
    combine_stage(5u, stage_registers(5u, uvec4(SOURCE5, OPERAND5, COMBINER5, SCALE5)), update, primary, fragment_primary, fragment_secondary, textures, previous, held, next_buffer);

    // the color leaves as whole bytes, like the software path truncates
    // precise, like everything from the operands on,
    // or where the driver knows the operands it works 1 minus a times 255 out as 255 minus 255a,
    // which rounds to the other side of a byte
    precise vec4 color = floor(previous * 255.0);
    uint alpha_test = DYNAMIC != 0u ? misc.z & 0x71u : ALPHA_TEST;
    if (!early_alpha_done && (alpha_test & 1u) != 0u && !compare((alpha_test >> 4) & 7u, color.a, float((misc.z >> 8) & 0xFFu))) {
        discard;
    }
    // the fog, by the fragment's depth thru its table, the table's factor of the color and the rest of the fog's, the alpha test came b4
    // 5 turns it on, 7 is gas; specialized via DEPTH_MODE bit 3 so non-fog pipelines drop the Tables SSBO completely
    bool fog_on = DYNAMIC != 0u ? ((misc.x & 7u) == 5u) : ((DEPTH_MODE & 8u) != 0u);
    if (fog_on) {
        float depth = fragment_depth();
        precise float index = ((misc.x & 0x10000u) != 0u ? 1.0 - depth : depth) * 128.0;
        precise float entry = clamp(floor(index), 0.0, 127.0);
        vec2 lookup = tables[FOG_TABLE + uint(entry)];
        precise float factor = clamp(lookup.x + lookup.y * (index - entry), 0.0, 1.0);
        vec3 fog_color = vec3(fog.x & 0xFFu, (fog.x >> 8) & 0xFFu, (fog.x >> 16) & 0xFFu);
        color.rgb = floor(factor * color.rgb + (1.0 - factor) * fog_color);
    }
    precise vec4 written = color / 255.0;
    out_color = written;

#ifdef WRITES_DEPTH
    gl_FragDepth = fragment_depth();
#endif
}
