#version 450
// one oversized triangle covers the viewport w/ no vertex buffer (the big triangle trick)
layout(location = 0) out vec2 uv;
layout(push_constant) uniform Attributes {
    layout(offset = 0) int orientation;
    // the image holds the screen as a surface does, turned a quarter and
    // flipped (see GpuScreen::transposed): its coordinates are (1 - v, 1 - u)
    int transposed;
} attributes;
void main() {
    vec2 position = vec2((gl_VertexIndex << 1) & 2, gl_VertexIndex & 2);
    uv = position;
    if (attributes.orientation == 90) {
        uv = vec2(uv.y, 1.0 - uv.x);
    } else if (attributes.orientation == 180) {
        uv = vec2(1.0 - uv.x, 1.0 - uv.y);
    } else if (attributes.orientation == 270) {
        uv = vec2(1.0 - uv.y, uv.x);
    }
    if (attributes.transposed != 0) {
        uv = vec2(1.0 - uv.y, 1.0 - uv.x);
    }
    gl_Position = vec4(position * 2.0 - 1.0, 0.0, 1.0);
}
