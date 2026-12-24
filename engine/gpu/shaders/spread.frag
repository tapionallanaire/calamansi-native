#version 450

// what a buffer's pixels hold, given to each of their samples, see spread in hardware.rs.
layout(set = 0, binding = 0) uniform sampler2D pixels;

#ifndef OF_DEPTH
layout(location = 0) out vec4 color;
#endif

void main() {
    vec4 pixel = texelFetch(pixels, ivec2(gl_FragCoord.xy), 0);
#ifdef OF_DEPTH
    gl_FragDepth = pixel.r;
#else
    color = pixel;
#endif
}
