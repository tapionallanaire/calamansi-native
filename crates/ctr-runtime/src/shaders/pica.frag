#version 450

layout(location = 0) in vec4 v_color;
layout(location = 1) in vec3 v_tc0;
layout(location = 2) in vec2 v_tc1;
layout(location = 3) in vec2 v_tc2;
layout(location = 4) in float v_w_depth;

layout(set = 0, binding = 0) uniform PicaUbo {
    uvec4 stage_cfg[6];   // x=sources, y=mods, z=ops, w=scales
    vec4 stage_const[6];
    vec4 buf_init;
    uvec4 flags;          // x=tex_cfg, y=upd_reg, z=alpha_test, w=active_stages|(proj0<<8)|(t2_tc1<<9)
    vec4 depth_params;    // x=depth_scale, y=depth_offset, z=0, w=0
} ubo;

layout(set = 0, binding = 1) uniform sampler2D u_tex0;
layout(set = 0, binding = 2) uniform sampler2D u_tex1;
layout(set = 0, binding = 3) uniform sampler2D u_tex2;

layout(location = 0) out vec4 out_color;

vec4 pick_source(uint id, vec4 prim, vec4 t0, vec4 t1, vec4 t2, vec4 comb_buf, vec4 c_rgba, vec4 prev) {
    uint s = id & 0xFu;
    if (s == 0u) return prim;
    if (s == 1u) return vec4(0.92, 0.92, 0.92, 1.0);
    if (s == 2u) return vec4(0.0);
    if (s == 3u) return t0;
    if (s == 4u) return t1;
    if (s == 5u) return t2;
    if (s == 0xDu) return comb_buf;
    if (s == 0xEu) return c_rgba;
    return prev;
}

vec3 tev_color_mod(uint m, vec4 v) {
    uint mode = m & 0xFu;
    if (mode == 0u) return v.rgb;
    if (mode == 1u) return vec3(1.0) - v.rgb;
    if (mode == 2u) return vec3(v.a);
    if (mode == 3u) return vec3(1.0 - v.a);
    if (mode == 4u) return vec3(v.r);
    if (mode == 5u) return vec3(1.0 - v.r);
    if (mode == 8u) return vec3(v.g);
    if (mode == 9u) return vec3(1.0 - v.g);
    if (mode == 12u) return vec3(v.b);
    if (mode == 13u) return vec3(1.0 - v.b);
    return v.rgb;
}

float tev_alpha_mod(uint m, vec4 v) {
    uint mode = m & 7u;
    if (mode == 0u) return v.a;
    if (mode == 1u) return 1.0 - v.a;
    if (mode == 2u) return v.r;
    if (mode == 3u) return 1.0 - v.r;
    if (mode == 4u) return v.g;
    if (mode == 5u) return 1.0 - v.g;
    if (mode == 6u) return v.b;
    return 1.0 - v.b;
}

vec3 tev_combine_rgb(uint op, vec3 c0, vec3 c1, vec3 c2) {
    if (op == 0u) return c0;
    if (op == 1u) return c0 * c1;
    if (op == 2u) return min(vec3(1.0), c0 + c1);
    if (op == 3u) return clamp(c0 + c1 - vec3(0.5), 0.0, 1.0);
    if (op == 4u) return mix(c1, c0, c2);
    if (op == 5u) return max(vec3(0.0), c0 - c1);
    if (op == 6u || op == 7u) {
        float d = clamp(dot(c0 * 2.0 - 1.0, c1 * 2.0 - 1.0), 0.0, 1.0);
        return vec3(d);
    }
    if (op == 8u) return min(vec3(1.0), c0 * c1 + c2);
    if (op == 9u) return min(vec3(1.0), c0 + c1) * c2;
    return c0;
}

float tev_combine_a(uint op, float a0, float a1, float a2) {
    if (op == 0u) return a0;
    if (op == 1u) return a0 * a1;
    if (op == 2u) return min(1.0, a0 + a1);
    if (op == 3u) return clamp(a0 + a1 - 0.5, 0.0, 1.0);
    if (op == 4u) return mix(a1, a0, a2);
    if (op == 5u) return max(0.0, a0 - a1);
    if (op == 8u) return min(1.0, a0 * a1 + a2);
    if (op == 9u) return min(1.0, a0 + a1) * a2;
    return a0;
}

void main() {
    uint tex_cfg = ubo.flags.x;
    uint upd_reg = ubo.flags.y;
    uint alpha_test = ubo.flags.z;
    uint active_stages = ubo.flags.w & 0xFu;
    bool is_proj0 = ((ubo.flags.w >> 8u) & 1u) != 0u;
    bool tex2_use_tc1 = ((ubo.flags.w >> 9u) & 1u) != 0u;

    vec4 tex0 = vec4(1.0);
    if ((tex_cfg & 1u) != 0u) {
        vec2 uv0 = v_tc0.xy;
        if (is_proj0 && abs(v_tc0.z) > 1e-6) {
            uv0 /= v_tc0.z;
        }
        tex0 = texture(u_tex0, vec2(uv0.x, 1.0 - uv0.y));
    }
    vec4 tex1 = vec4(1.0);
    if ((tex_cfg & 2u) != 0u) {
        tex1 = texture(u_tex1, vec2(v_tc1.x, 1.0 - v_tc1.y));
    }
    vec4 tex2 = vec4(1.0);
    if ((tex_cfg & 4u) != 0u) {
        vec2 uv2 = tex2_use_tc1 ? v_tc1 : v_tc2;
        tex2 = texture(u_tex2, vec2(uv2.x, 1.0 - uv2.y));
    }

    vec4 prev = vec4(0.0);
    vec4 comb_buf = vec4(0.0);
    vec4 next_comb_buf = ubo.buf_init;

    for (uint i = 0u; i < 6u; ++i) {
        if (i >= active_stages) break;
        uvec4 cfg = ubo.stage_cfg[i];
        vec4 c_rgba = ubo.stage_const[i];
        uint sources = cfg.x;
        uint mods = cfg.y;
        uint ops = cfg.z;
        uint scales = cfg.w;

        uint cs0 = sources & 0xFu;
        uint cs1 = (sources >> 4u) & 0xFu;
        uint cs2 = (sources >> 8u) & 0xFu;
        if (i == 0u && cs0 == 0xFu) cs0 = cs2;
        if (i == 0u && cs1 == 0xFu) cs1 = cs2;

        vec3 c0 = tev_color_mod(mods, pick_source(cs0, v_color, tex0, tex1, tex2, comb_buf, c_rgba, prev));
        vec3 c1 = tev_color_mod(mods >> 4u, pick_source(cs1, v_color, tex0, tex1, tex2, comb_buf, c_rgba, prev));
        vec3 c2 = tev_color_mod(mods >> 8u, pick_source(cs2, v_color, tex0, tex1, tex2, comb_buf, c_rgba, prev));

        float a0 = tev_alpha_mod(mods >> 12u, pick_source(sources >> 16u, v_color, tex0, tex1, tex2, comb_buf, c_rgba, prev));
        float a1 = tev_alpha_mod(mods >> 16u, pick_source(sources >> 20u, v_color, tex0, tex1, tex2, comb_buf, c_rgba, prev));
        float a2 = tev_alpha_mod(mods >> 20u, pick_source(sources >> 24u, v_color, tex0, tex1, tex2, comb_buf, c_rgba, prev));

        uint c_op = ops & 0xFu;
        uint a_op = (ops >> 16u) & 0xFu;
        vec3 rgb = tev_combine_rgb(c_op, c0, c1, c2);
        float alpha = (c_op == 7u) ? rgb.r : tev_combine_a(a_op, a0, a1, a2);

        uint cs = scales & 3u;
        float c_scale = (cs == 1u) ? 2.0 : ((cs == 2u) ? 4.0 : 1.0);
        uint as = (scales >> 16u) & 3u;
        float a_scale = (as == 1u) ? 2.0 : ((as == 2u) ? 4.0 : 1.0);

        prev = vec4(min(vec3(1.0), rgb * c_scale), min(1.0, alpha * a_scale));
        comb_buf = next_comb_buf;
        if (i < 4u) {
            if (((upd_reg >> (8u + i)) & 1u) != 0u) next_comb_buf.rgb = prev.rgb;
            if (((upd_reg >> (12u + i)) & 1u) != 0u) next_comb_buf.a = prev.a;
        }
    }

    if ((alpha_test & 1u) != 0u) {
        uint func = (alpha_test >> 4u) & 7u;
        uint a_u8 = uint(clamp(prev.a, 0.0, 1.0) * 255.0 + 0.5);
        uint ref_u8 = (alpha_test >> 8u) & 0xFFu;
        bool pass = true;
        if (func == 0u) pass = false;
        else if (func == 1u) pass = true;
        else if (func == 2u) pass = (a_u8 == ref_u8);
        else if (func == 3u) pass = (a_u8 != ref_u8);
        else if (func == 4u) pass = (a_u8 < ref_u8);
        else if (func == 5u) pass = (a_u8 <= ref_u8);
        else if (func == 6u) pass = (a_u8 > ref_u8);
        else pass = (a_u8 >= ref_u8);
        if (!pass) discard;
    }

#ifdef W_BUFFERING
    gl_FragDepth = clamp(v_w_depth, 0.0, 1.0);
#endif
    out_color = prev;
}
