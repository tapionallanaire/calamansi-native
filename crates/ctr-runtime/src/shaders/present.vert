#version 450

layout(push_constant) uniform PresentPc {
    vec4 dst_rect; // (x0, y0, x1, y1) in Vulkan NDC [-1..1]
    uint flags;    // bit 0: rotate_90_ccw (3DS GPU RT), bit 1: flip_v_src, bit 2: flip_y_out
    uint pad0;
    uint pad1;
    uint pad2;
} pc;

layout(location = 0) out vec2 v_uv;

void main() {
    // 4-vertex triangle strip: 0=(x0,y0), 1=(x1,y0), 2=(x0,y1), 3=(x1,y1)
    vec2 corner = vec2(float(gl_VertexIndex & 1), float((gl_VertexIndex >> 1) & 1));
    vec2 ndc = vec2(
        mix(pc.dst_rect.x, pc.dst_rect.z, corner.x),
        mix(pc.dst_rect.y, pc.dst_rect.w, corner.y)
    );
    gl_Position = vec4(ndc, 0.0, 1.0);
    v_uv = corner;
}
