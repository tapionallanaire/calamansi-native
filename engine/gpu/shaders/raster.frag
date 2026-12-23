#version 450
#extension GL_EXT_control_flow_attributes : require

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
// fragment lighting's shape (B05), when LIGHTING has bit 1 ("shaped"): bits 2-4 the light count
// less one, 5 configuration 8, 6 and 7 fresnel into the primary / secondary alpha, 8 clamp
// highlights, 9 and 10 the half / view vector read, 11 bump mapping on, 12 the shadow on,
// then whether any light is 13 distance attenuated, 14 a spotlight, 15 geometric, 16
// shadowed, 17 two sided, 18 every light is directional, and 20-26 which of the seven lookups are on. LIGHT_LOOKUPS holds
// each lookup's input in 3 bits and its abs above, 4 bits a lookup. they are the values the
// draw's uniforms hold, so the shader draws the same; the light loop and the lookups' switch
// then compile away. unshaped (the generic pipeline, keys from before), all comes from the
// uniforms
layout(constant_id = 30) const uint LIGHT_LOOKUPS = 0u;
const bool SHAPED = (LIGHTING & 2u) != 0u;
const bool ALL_DIRECTIONAL = (LIGHTING & 0x40002u) == 0x40002u;
// bump mapping may be on: unshaped, or shaped with it on (0/1 arithmetic, see READS_LIGHTING)
const uint BUMP_ON = 1u - ((LIGHTING >> 1u) & 1u) * (1u - ((LIGHTING >> 11u) & 1u));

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
    // per unit the config word, the border color, the u scale of a texture drawn into a squeezed buffer
    // (float bits, 0 for none), and, when the unit samples a whole buffer straight from its surface,
    // the texture's height over the surface's (float bits, 1.0 when they're as tall, 0 when it samples a copy)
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
    // x, the fog's color, y, what gas scales by (float bits), z, the target's width and height in pixels, a half each,
    // w, the rows of the target's image above it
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

// a point sample of a flipped image at the texel the PICA picks for v: it
// rounds v down to a texel counted from the bottom row, then flips that.
// flipped first, a v on a texel's edge would round into the texel above
// (Etrian Odyssey V's map overlay samples its icon atlas at v = 1 for the
// transparent bottom row). the coordinate moves to that texel's middle, at
// the level of detail the unmoved one gives
vec4 point_sample(sampler2D image, vec2 at, float v) {
    float rows = float(textureSize(image, 0).y);
    vec2 moved = vec2(at.x, (rows - floor(v * rows) - 0.5) / rows);
    return textureGrad(image, moved, dFdx(at), dFdy(at));
}

// a texture unit's sample, with v = 0 at the bottom row as the PICA has it
// and the border color outside the texture where the unit clamps to it
vec4 sample_unit(uint unit, vec2 uv) {
    uint config = units[unit].x;
    uint wrap_t = (config >> 8) & 7u;
    uint wrap_s = (config >> 12) & 7u;
    // precise as the combiners are. the coordinate itself the driver may
    // still interpolate a hair apart from one shader to another
    precise vec2 flipped = vec2(uv.x, 1.0 - uv.y);
    precise vec2 st = flipped;
    // a unit sampling a whole buffer the GPU drew straight from its surface
    // (units[unit].w, see Hardware::direct_source), whose rows run bottom
    // first, reads it unflipped; wrapping commutes with the flip. a texture
    // taller than its surface has the surface's rows at its top, and at a
    // share of 1 the coordinate comes through exact
    if (units[unit].w != 0u) {
        float share = uintBitsToFloat(units[unit].w);
        st.y = (1.0 - share) + uv.y * share;
    }
    // sampled before the border is decided on for each fragment, so that a
    // texture pack's picture picks which of its sizes to draw with from all
    // of a fragment's neighbours
    vec4 sampled;
    // a texture drawn into the left half of its buffer, squeezed across, reads at the u
    // scale the unit's third word holds, 0 for none
    vec2 at = units[unit].z != 0u ? vec2(st.x * uintBitsToFloat(units[unit].z), st.y) : st;
    // point sampled both magnified and minified (bits 1 and 2), from a flipped image
    bool point = units[unit].w == 0u && (config & 6u) == 0u;
    if (unit == 0u) {
        sampled = point ? point_sample(texture0, at, uv.y) : texture(texture0, at);
    } else if (unit == 1u) {
        sampled = point ? point_sample(texture1, at, uv.y) : texture(texture1, at);
    } else {
        sampled = point ? point_sample(texture2, at, uv.y) : texture(texture2, at);
    }
    bool border_s = (wrap_s & 3u) == 1u && (flipped.x < 0.0 || flipped.x >= 1.0);
    // a point sample's v = 1 rounds past the top row, as point_sample has it
    bool outside_t = point ? uv.y < 0.0 || uv.y >= 1.0 : flipped.y < 0.0 || flipped.y >= 1.0;
    bool border_t = (wrap_t & 3u) == 1u && outside_t;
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
    // precise spelled out: older glslang does not carry it in from the callers
    precise float scaled = float(v) * 2.0 / 15.0;
    precise float noise = -1.0 + scaled;
    return noise;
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

// whether lookup i is on, its input and whether it takes the absolute value, from the
// pipeline's shape or the draw's uniforms
bool lookup_on(uint i) {
    return SHAPED ? ((LIGHTING >> (20u + i)) & 1u) != 0u : lookups[i].x != 0u;
}
uint lookup_input(uint i) {
    return SHAPED ? (LIGHT_LOOKUPS >> (4u * i)) & 7u : lookups[i].y;
}
bool lookup_abs(uint i) {
    return SHAPED ? ((LIGHT_LOOKUPS >> (4u * i + 3u)) & 1u) != 0u : lookups[i].z != 0u;
}

// a lookup's value for a light. precise spelled out here and on what the light loop hands it:
// older glslang does not carry it in from the callers
precise float eval_light_lookup(
    uint i, uint table, bool config8, bool two_sided,
    vec3 normal, vec3 tangent, vec3 norm_view, vec3 light_vector, vec3 half_unit, vec3 spot_dir
) {
    precise float result = 0.0;
    switch (lookup_input(i)) {
        case 0u: result = dot(normal, half_unit); break;
        case 1u: result = dot(norm_view, half_unit); break;
        case 2u: result = dot(normal, norm_view); break;
        case 3u: result = dot(light_vector, normal); break;
        case 4u: result = dot(light_vector, spot_dir); break;
        case 5u:
            if (config8) {
                precise float along = dot(normal, half_unit);
                result = dot(half_unit - normal * along, tangent);
            }
            break;
        default: break;
    }
    uint entry;
    precise float delta;
    if (lookup_abs(i)) {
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
    return uintBitsToFloat(lookups[i].w) * lookup(table, entry, delta);
}

// what fragment lighting leaves in the primary and secondary colors
void shade(vec4 t0, vec4 t1, vec4 t2, vec4 t3, out vec4 diffuse_out, out vec4 specular_out) {
    bool config8 = SHAPED ? (LIGHTING & 32u) != 0u : light_config.x == 8u;
    float length_q = length(in_quaternion);
    vec4 q = length_q > 0.0 ? in_quaternion / length_q : vec4(0.0, 0.0, 0.0, 1.0);

    uint shadow_word = light_config.w;
    bool shadow_on = SHAPED ? (LIGHTING & 0x1000u) != 0u : (shadow_word & 1u) != 0u;
    vec4 shadow = vec4(1.0);
    if (shadow_on) {
        shadow = pick_texture((shadow_word >> 4) & 3u, t0, t1, t2, t3);
        if ((shadow_word & 0x100u) != 0u) {
            shadow = vec4(1.0) - shadow;
        }
    }

    vec3 surface_normal = vec3(0.0, 0.0, 1.0);
    vec3 surface_tangent = vec3(1.0, 0.0, 0.0);
    uint bump = light_config.z;
    uint bump_mode = BUMP_ON != 0u ? bump & 3u : 0u;
    if (bump_mode == 1u) {
        surface_normal = pick_texture((bump >> 4) & 3u, t0, t1, t2, t3).xyz * 2.0 - 1.0;
        if ((bump & 0x100u) != 0u) {
            surface_normal.z = sqrt(max(1.0 - dot(surface_normal.xy, surface_normal.xy), 0.0));
        }
    } else if (bump_mode == 2u) {
        surface_tangent = pick_texture((bump >> 4) & 3u, t0, t1, t2, t3).xyz * 2.0 - 1.0;
    }
    precise vec3 normal = rotate(q, surface_normal);
    precise vec3 tangent = config8 ? rotate(q, surface_tangent) : surface_tangent;
    bool needs_half = SHAPED ? (LIGHTING & 0x200u) != 0u : (light_flags.w & 1u) != 0u;
    bool needs_view = SHAPED ? (LIGHTING & 0x400u) != 0u : (light_flags.w & 2u) != 0u;
    bool fresnel_primary = SHAPED ? (LIGHTING & 0x40u) != 0u : light_flags.x != 0u;
    bool fresnel_secondary = SHAPED ? (LIGHTING & 0x80u) != 0u : light_flags.y != 0u;
    bool clamp_highlights = SHAPED ? (LIGHTING & 0x100u) != 0u : light_flags.z != 0u;
    // the light flags any light has: directional always, the rest as the shape says
    uint any_flags = SHAPED ? 1u | ((LIGHTING >> 17u) & 1u) * 2u | ((LIGHTING >> 15u) & 1u) * 12u
        | ((LIGHTING >> 13u) & 1u) * 16u | ((LIGHTING >> 14u) & 1u) * 32u | ((LIGHTING >> 16u) & 1u) * 64u : 0xFFFFFFFFu;
    vec3 view = in_view.xyz;
    precise vec3 norm_view = needs_view ? normalize(view) : vec3(0.0);

    precise vec4 diffuse_sum = vec4(0.0, 0.0, 0.0, 1.0);
    precise vec4 specular_sum = vec4(0.0, 0.0, 0.0, 1.0);
    uint count = SHAPED ? ((LIGHTING >> 2u) & 7u) + 1u : light_config.y;
    [[unroll]] for (uint slot = 0u; slot < count; slot++) {
        uint lflags = lights[slot].flags.x & any_flags;
        uint number = lights[slot].flags.y;
        bool two_sided = (lflags & 2u) != 0u;
        precise vec3 light_vector = ALL_DIRECTIONAL || (lflags & 1u) != 0u ? lights[slot].direction.xyz : normalize(lights[slot].position.xyz + view);
        precise vec3 half_vector = vec3(0.0);
        precise vec3 half_unit = vec3(0.0);
        if (needs_half) {
            half_vector = norm_view + light_vector;
            half_unit = normalize(half_vector);
        }

        float distance = 1.0;
        if ((lflags & 16u) != 0u) {
            vec3 offset = -view - lights[slot].position.xyz;
            float place = clamp(lights[slot].distance.y * length(offset) + lights[slot].distance.x, 0.0, 1.0);
            float entry = clamp(floor(place * 256.0), 0.0, 255.0);
            distance = lookup(DISTANCE + number, uint(entry), place * 256.0 - entry);
        }

        // written out, not looped over an array, so no driver has to index one
        vec3 spot_dir = lights[slot].spot.xyz;
        float distribution0 = lookup_on(0u)
            ? eval_light_lookup(0u, DISTRIBUTION0, config8, two_sided, normal, tangent, norm_view, light_vector, half_unit, spot_dir) : 1.0;
        float distribution1 = lookup_on(1u)
            ? eval_light_lookup(1u, DISTRIBUTION1, config8, two_sided, normal, tangent, norm_view, light_vector, half_unit, spot_dir) : 1.0;
        float fresnel = lookup_on(2u)
            ? eval_light_lookup(2u, FRESNEL, config8, two_sided, normal, tangent, norm_view, light_vector, half_unit, spot_dir) : 1.0;
        float red = lookup_on(3u)
            ? eval_light_lookup(3u, REFLECT_RED, config8, two_sided, normal, tangent, norm_view, light_vector, half_unit, spot_dir) : 1.0;
        float green = lookup_on(4u)
            ? eval_light_lookup(4u, REFLECT_GREEN, config8, two_sided, normal, tangent, norm_view, light_vector, half_unit, spot_dir) : red;
        float blue = lookup_on(5u)
            ? eval_light_lookup(5u, REFLECT_BLUE, config8, two_sided, normal, tangent, norm_view, light_vector, half_unit, spot_dir) : red;
        float spot = lookup_on(6u) && (lflags & 32u) != 0u
            ? eval_light_lookup(6u, SPOTLIGHT + number, config8, two_sided, normal, tangent, norm_view, light_vector, half_unit, spot_dir) : 1.0;

        vec3 reflect_color = vec3(red, green, blue);
        vec3 specular0 = lights[slot].specular0.rgb * distribution0;
        vec3 specular1 = distribution1 * reflect_color * lights[slot].specular1.rgb;

        // only the last light applies fresnel
        if (slot == count - 1u && lookup_on(2u)) {
            if (fresnel_primary) {
                diffuse_sum.a = fresnel;
            }
            if (fresnel_secondary) {
                specular_sum.a = fresnel;
            }
        }

        float facing = dot(light_vector, normal);
        facing = two_sided ? abs(facing) : max(facing, 0.0);
        float highlights = clamp_highlights && facing == 0.0 ? 0.0 : 1.0;
        if ((lflags & 12u) != 0u) {
            float length2 = dot(half_vector, half_vector);
            float factor = length2 == 0.0 ? 0.0 : min(facing / length2, 1.0);
            if ((lflags & 4u) != 0u) {
                specular0 *= factor;
            }
            if ((lflags & 8u) != 0u) {
                specular1 *= factor;
            }
        }

        bool shadowed = (lflags & 64u) != 0u && shadow_on;
        vec3 shadow_primary = shadowed && (shadow_word & 0x200u) != 0u ? shadow.rgb : vec3(1.0);
        vec3 shadow_secondary = shadowed && (shadow_word & 0x400u) != 0u ? shadow.rgb : vec3(1.0);
        vec3 diffuse = (lights[slot].diffuse.rgb * facing + lights[slot].ambient.rgb) * distance * spot;
        vec3 specular = (specular0 + specular1) * highlights * distance * spot;
        diffuse_sum.rgb += diffuse * shadow_primary;
        specular_sum.rgb += specular * shadow_secondary;
    }

    if (shadow_on && (shadow_word & 0x800u) != 0u) {
        if (fresnel_primary) {
            diffuse_sum.a *= shadow.a;
        }
        if (fresnel_secondary) {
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
        // written out, not looped: with the registers constant the driver folds each source
        // to one value only when no loop index stands between them
        vec4 rgb_in[3] = vec4[3](
            source_value((source >> 0u) & 0xFu, primary, fragment_primary, fragment_secondary, textures, previous, held, constant),
            source_value((source >> 4u) & 0xFu, primary, fragment_primary, fragment_secondary, textures, previous, held, constant),
            source_value((source >> 8u) & 0xFu, primary, fragment_primary, fragment_secondary, textures, previous, held, constant)
        );
        vec4 alpha_in[3] = vec4[3](
            source_value((source >> 16u) & 0xFu, primary, fragment_primary, fragment_secondary, textures, previous, held, constant),
            source_value((source >> 20u) & 0xFu, primary, fragment_primary, fragment_secondary, textures, previous, held, constant),
            source_value((source >> 24u) & 0xFu, primary, fragment_primary, fragment_secondary, textures, previous, held, constant)
        );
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


// what each pipeline's constants say about its combiners, worked out as it compiles (B05).
// a source of 1 or 2 is fragment lighting; one past 6 other than E (the constant) is the
// previous stage's result or the buffer. only the inputs an operation reads count: replace
// reads the first, lerp (4), multiply-add (8) and add-multiply (9 and past) all three, the
// rest two. spelled as 0/1 uints with & and |, as the shader compiler's optimizer
// mishandles the ! it makes of && and || in these
#define IS(s, v) uint((s) == (v))
#define LIT(s) (IS(s, 1u) | IS(s, 2u))
#define READS1(op) uint(((op) & 0xFu) != 0u)
#define READS2(op) (IS((op) & 0xFu, 4u) | uint(((op) & 0xFu) >= 8u))
#define SOURCE_AT(S, shift) (((S) >> (shift)) & 0xFu)
#define STAGE_READS_LIGHTING(S, C) ( \
    LIT(SOURCE_AT(S, 0u)) | (READS1(C) & LIT(SOURCE_AT(S, 4u))) | (READS2(C) & LIT(SOURCE_AT(S, 8u))) | \
    LIT(SOURCE_AT(S, 16u)) | (READS1((C) >> 16u) & LIT(SOURCE_AT(S, 20u))) | (READS2((C) >> 16u) & LIT(SOURCE_AT(S, 24u))))
// the generic pipeline reads its combiners as it runs, so it always lights
const bool READS_LIGHTING = (uint(DYNAMIC != 0u)
    | STAGE_READS_LIGHTING(SOURCE0, COMBINER0) | STAGE_READS_LIGHTING(SOURCE1, COMBINER1)
    | STAGE_READS_LIGHTING(SOURCE2, COMBINER2) | STAGE_READS_LIGHTING(SOURCE3, COMBINER3)
    | STAGE_READS_LIGHTING(SOURCE4, COMBINER4) | STAGE_READS_LIGHTING(SOURCE5, COMBINER5)) != 0u;
// an alpha input that needs nothing but the textures, the vertex color, the constant and
// earlier alphas: not lighting, and no color channel of the previous result or the buffer
#define UNCHAINED(s) (uint((s) <= 6u) | IS(s, 0xEu))
#define ALPHA_INPUT_UNLIT(S, O, i) ((1u - LIT(SOURCE_AT(S, 16u + 4u * (i)))) & \
    (UNCHAINED(SOURCE_AT(S, 16u + 4u * (i))) | uint((((O) >> (12u + 4u * (i))) & 7u) < 2u)))
// for the inputs the alpha operation reads, and no DOT3_RGBA, which writes a color into it
#define STAGE_ALPHA_UNLIT(S, O, C) (ALPHA_INPUT_UNLIT(S, O, 0u) & \
    ((1u - READS1((C) >> 16u)) | ALPHA_INPUT_UNLIT(S, O, 1u)) & \
    ((1u - READS2((C) >> 16u)) | ALPHA_INPUT_UNLIT(S, O, 2u)) & uint(((C) & 0xFu) != 7u))
// the alpha test can then come before lighting and the color combiners: a fragment it
// throws away pays for neither. the alpha it tests is worked out by the same operations
// the color's alpha is, so it is the same value, and the test after them is left out
const bool EARLY_ALPHA_TEST = (uint(DYNAMIC == 0u) & uint((ALPHA_TEST & 1u) != 0u)
    & STAGE_ALPHA_UNLIT(SOURCE0, OPERAND0, COMBINER0) & STAGE_ALPHA_UNLIT(SOURCE1, OPERAND1, COMBINER1)
    & STAGE_ALPHA_UNLIT(SOURCE2, OPERAND2, COMBINER2) & STAGE_ALPHA_UNLIT(SOURCE3, OPERAND3, COMBINER3)
    & STAGE_ALPHA_UNLIT(SOURCE4, OPERAND4, COMBINER4) & STAGE_ALPHA_UNLIT(SOURCE5, OPERAND5, COMBINER5)) != 0u;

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

// gas, in the depth mode's bits, see gas.rs: 4 the draw adds up a density, 5 it turns one into an alpha, 6 from the sum
// w/ what surfaces cut off left out, 7 texture 2 is the depth buffer, 8 and 9 which side of it counts, 10 and 11 the unit
// holding the sums
const uint GAS_ADDS = 16u;
const uint GAS_SHADES = 32u;

// the density a fragment adds to the pixel's plain sum (the low half, blue and alpha), and to the one surfaces cut off
// (the high half, red and green), by how far the surface lies from it
vec4 gas_density(float density, uint mode) {
    float cut = 1.0;
    if ((mode & 128u) != 0u) {
        vec2 size = vec2(fog.z & 0xFFFFu, fog.z >> 16);
        vec2 at = vec2(gl_FragCoord.x, size.y + float(fog.w) - gl_FragCoord.y) / size;
        // d24s8 as rgba8, the stencil in red
        uvec3 bytes = uvec3(round(textureLod(texture2, at, 0.0).abg * 255.0));
        float stored = float(bytes.x | bytes.y << 8 | bytes.z << 16) / 16777215.0;
        float depth = fragment_depth();
        uint function = (mode >> 8) & 3u;
        bool counts = function == 1u || (function == 2u && depth > stored) || (function == 3u && depth < stored);
        cut = counts ? clamp(abs(stored - depth) * uintBitsToFloat(fog.y), 0.0, 1.0) : 0.0;
    }
    return vec4(0.0, floor(density * cut), 0.0, density);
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

    // w/o fragment lighting, or w/ nothing reading it, the primary fragment color is the vertex color and there's no specular term
    vec4 fragment_primary = primary;
    vec4 fragment_secondary = vec4(0.0, 0.0, 0.0, 1.0);
    uint update = DYNAMIC != 0u ? misc.x & 0xFF00u : UPDATE;
    uint alpha_test = DYNAMIC != 0u ? misc.z & 0x71u : ALPHA_TEST;

    if (EARLY_ALPHA_TEST) {
        // the combiners for the alpha alone, lighting standing in unlit, which the alpha
        // does not read; the color they work out goes unused
        vec4 alpha_previous = primary;
        vec4 alpha_held = vec4(0.0);
        vec4 alpha_next = unpack_color(misc.y);
        combine_stage(0u, uvec4(SOURCE0, OPERAND0, COMBINER0, SCALE0), update, primary, primary, fragment_secondary, textures, alpha_previous, alpha_held, alpha_next);
        combine_stage(1u, uvec4(SOURCE1, OPERAND1, COMBINER1, SCALE1), update, primary, primary, fragment_secondary, textures, alpha_previous, alpha_held, alpha_next);
        combine_stage(2u, uvec4(SOURCE2, OPERAND2, COMBINER2, SCALE2), update, primary, primary, fragment_secondary, textures, alpha_previous, alpha_held, alpha_next);
        combine_stage(3u, uvec4(SOURCE3, OPERAND3, COMBINER3, SCALE3), update, primary, primary, fragment_secondary, textures, alpha_previous, alpha_held, alpha_next);
        combine_stage(4u, uvec4(SOURCE4, OPERAND4, COMBINER4, SCALE4), update, primary, primary, fragment_secondary, textures, alpha_previous, alpha_held, alpha_next);
        combine_stage(5u, uvec4(SOURCE5, OPERAND5, COMBINER5, SCALE5), update, primary, primary, fragment_secondary, textures, alpha_previous, alpha_held, alpha_next);
        precise float early_alpha = floor(alpha_previous.a * 255.0);
        if (!compare((alpha_test >> 4) & 7u, early_alpha, float((misc.z >> 8) & 0xFFu))) {
            discard;
        }
    }

    if (LIGHTING != 0u && READS_LIGHTING) {
        shade(textures[0], textures[1], textures[2], textures[3], fragment_primary, fragment_secondary);
    }

    vec4 previous = primary;
    // the buffer lags a stage behind, the first stage reads zero, the second the configured buffer color
    vec4 held = vec4(0.0);
    vec4 next_buffer = unpack_color(misc.y);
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
    if (EARLY_ALPHA_TEST) {
        // tested before lighting, with the same alpha
    } else if ((alpha_test & 1u) != 0u && !compare((alpha_test >> 4) & 7u, color.a, float((misc.z >> 8) & 0xFFu))) {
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
    uint gas_mode = DYNAMIC != 0u ? flags.x : DEPTH_MODE;
    if ((gas_mode & GAS_SHADES) != 0u) {
        uvec4 sums = uvec4(round(textures[(gas_mode >> 10) & 3u] * 255.0));
        uint sum = (gas_mode & 64u) != 0u ? sums.r << 8 | sums.g : sums.b << 8 | sums.a;
        precise float index = float(sum) / 255.0 * uintBitsToFloat(fog.y) * 128.0;
        precise float entry = clamp(floor(index), 0.0, 127.0);
        vec2 lookup = tables[FOG_TABLE + uint(entry)];
        color.a = floor(clamp(lookup.x + lookup.y * (index - entry), 0.0, 1.0) * 255.0);
    }
    if ((gas_mode & GAS_ADDS) != 0u) {
        color = gas_density(color.r, gas_mode);
    }
    precise vec4 written = color / 255.0;
    out_color = written;

#ifdef WRITES_DEPTH
    gl_FragDepth = fragment_depth();
#endif
}
