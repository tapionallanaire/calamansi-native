#version 450

layout(push_constant) uniform PresentPc {
    vec4 dst_rect;
    uint flags; // bit 0: rotate_90_ccw (3DS column-major GPU RT), bit 1: flip_v_src
    uint pad0;
    uint pad1;
    uint pad2;
} pc;

layout(set = 0, binding = 0) uniform sampler2D u_tex;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;

void main() {
    vec2 uv = v_uv;
    if ((pc.flags & 1u) != 0u) {
        // 3DS GPU render target is 240x400 (or 3x: 720x1200) column-major:
        // landscape (out_u, out_v) -> RT (1.0 - out_v, flip_v ? (1.0 - out_u) : out_u)
        float rt_u = 1.0 - uv.y;
        float rt_v = ((pc.flags & 2u) != 0u) ? (1.0 - uv.x) : uv.x;
        uv = vec2(rt_u, rt_v);
    }
    vec4 c = texture(u_tex, uv);
    o_color = vec4(c.rgb, 1.0);
}
