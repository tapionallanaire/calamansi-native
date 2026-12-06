#version 450

layout(location = 0) in vec4 in_pos;
layout(location = 1) in vec4 in_color;
layout(location = 2) in vec4 in_tc0;   // u, v, tc0_w, 0
layout(location = 3) in vec4 in_tc12;  // tc1.u, tc1.v, tc2.u, tc2.v

layout(set = 0, binding = 0) uniform PicaUbo {
    uvec4 stage_cfg[6];   // x=sources, y=mods, z=ops, w=scales
    vec4 stage_const[6];
    vec4 buf_init;
    uvec4 flags;          // x=tex_cfg, y=upd_reg, z=alpha_test, w=active_stages|(proj0<<8)|(t2_tc1<<9)
    vec4 depth_params;    // x=depth_scale, y=depth_offset, z=0, w=0
} ubo;

layout(location = 0) out vec4 v_color;
layout(location = 1) out vec3 v_tc0;
layout(location = 2) out vec2 v_tc1;
layout(location = 3) out vec2 v_tc2;
layout(location = 4) out float v_w_depth;

void main() {
    float raw_z = in_pos.z * ubo.depth_params.x + in_pos.w * ubo.depth_params.y;
    float w_abs = max(abs(in_pos.w), 1e-6);
    float z_vk = (ubo.depth_params.z > 0.5)
        ? (clamp(raw_z, 0.0, 1.0) * in_pos.w)
        : clamp(raw_z, 0.0, w_abs);
    gl_Position = vec4(in_pos.x, -in_pos.y, z_vk, in_pos.w);
    v_color = clamp(in_color, 0.0, 1.0);
    v_tc0 = in_tc0.xyz;
    v_tc1 = in_tc12.xy;
    v_tc2 = in_tc12.zw;
    v_w_depth = raw_z;
}
