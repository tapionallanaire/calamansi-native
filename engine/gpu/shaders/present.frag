#version 450
// compiled three times, as it is, with STEREO defined, which draws the top
// screen's two pictures in one for 3D, and with PANEL defined, which draws a
// piece of a screen with its alpha, premultiplied, for a blending pipeline:
//   glslc present.frag -o present.frag.spv
//   glslc -DSTEREO present.frag -o present_stereo.frag.spv
//   glslc -DPANEL present.frag -o present_panel.frag.spv
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 colour;
layout(set = 0, binding = 0) uniform sampler2D screen;
#ifdef STEREO
layout(set = 0, binding = 1) uniform sampler2D right_eye;
#endif
// where the screen lies in the image, its corner and size as texture coords,
// then the corners inset by half a texel, which samples stay inside so filtering takes nothing from around it
// the whole image when it holds just the screen
// mode: how it is scaled, 0 smooth (linear), 1 pixels (nearest) or 2 sharp-bilinear,
// plus three times how its edges are smoothed, 0 not, 1 FXAA balanced or 2 FXAA high
layout(push_constant) uniform Crop {
    layout(offset = 16) vec4 area;
    vec4 bounds;
    int mode;
#ifdef PANEL
    // above 0, the piece is a veil instead: black of this alpha, which dims
    // what lies under it. below 0, a whole screen of that opacity
    float veil;
#endif
#ifdef STEREO
    // how the eyes are shown, 1 in red and cyan, 2 on alternate rows, if they swap, then where the right eye's picture lies
    int stereo;
    int swap;
    int unused;
    vec4 right_area;
    vec4 right_bounds;
#endif
} crop;

float luma(vec3 rgb) {
    return dot(rgb, vec3(0.299, 0.587, 0.114));
}

vec4 sampleClamped(sampler2D image, vec2 p, vec4 bounds) {
    return texture(image, clamp(p, bounds.xy, bounds.zw));
}

// Fast Approximate Anti-Aliasing (FXAA 3.11 edge-directed morphological AA)
// the alpha goes with the colors, so a premultiplied piece stays premultiplied
vec4 fxaa(sampler2D image, vec2 at, vec2 invSize, vec4 bounds, bool highQuality) {
    vec4 rgbaM  = sampleClamped(image, at, bounds);
    vec4 rgbaNW = sampleClamped(image, at + vec2(-invSize.x, -invSize.y), bounds);
    vec4 rgbaNE = sampleClamped(image, at + vec2( invSize.x, -invSize.y), bounds);
    vec4 rgbaSW = sampleClamped(image, at + vec2(-invSize.x,  invSize.y), bounds);
    vec4 rgbaSE = sampleClamped(image, at + vec2( invSize.x,  invSize.y), bounds);

    float lumaM  = luma(rgbaM.rgb);
    float lumaNW = luma(rgbaNW.rgb);
    float lumaNE = luma(rgbaNE.rgb);
    float lumaSW = luma(rgbaSW.rgb);
    float lumaSE = luma(rgbaSE.rgb);

    float lumaMin = min(lumaM, min(min(lumaNW, lumaNE), min(lumaSW, lumaSE)));
    float lumaMax = max(lumaM, max(max(lumaNW, lumaNE), max(lumaSW, lumaSE)));
    float lumaRange = lumaMax - lumaMin;

    float edgeThreshold = highQuality ? 0.0625 : 0.0833;
    float edgeMin = highQuality ? 0.025 : 0.0312;
    if (lumaRange < max(edgeMin, lumaMax * edgeThreshold)) {
        return rgbaM;
    }

    vec2 dir;
    dir.x = -((lumaNW + lumaNE) - (lumaSW + lumaSE));
    dir.y =  ((lumaNW + lumaSW) - (lumaNE + lumaSE));

    float dirReduce = max((lumaNW + lumaNE + lumaSW + lumaSE) * 0.03125, 1.0 / 128.0);
    float rcpDirMin = 1.0 / (min(abs(dir.x), abs(dir.y)) + dirReduce);
    float spanMax = highQuality ? 8.0 : 5.0;
    dir = clamp(dir * rcpDirMin, vec2(-spanMax), vec2(spanMax)) * invSize;

    vec4 rgbaA = 0.5 * (
        sampleClamped(image, at + dir * (1.0 / 3.0 - 0.5), bounds) +
        sampleClamped(image, at + dir * (2.0 / 3.0 - 0.5), bounds)
    );
    vec4 rgbaB = rgbaA * 0.5 + 0.25 * (
        sampleClamped(image, at + dir * -0.5, bounds) +
        sampleClamped(image, at + dir *  0.5, bounds)
    );

    if (highQuality) {
        vec4 rgbaC = rgbaB * 0.6 + 0.2 * (
            sampleClamped(image, at + dir * -0.75, bounds) +
            sampleClamped(image, at + dir *  0.75, bounds)
        );
        float lumaC = luma(rgbaC.rgb);
        if (lumaC >= lumaMin && lumaC <= lumaMax) {
            return rgbaC;
        }
    }

    float lumaB = luma(rgbaB.rgb);
    return (lumaB < lumaMin || lumaB > lumaMax) ? rgbaA : rgbaB;
}

// a screen drawn bigger than the window shows it is averaged over every
// texel a window pixel covers, which smooths its edges the way drawing at a
// higher resolution should. one drawn smaller is filtered as asked. a
// little over a texel a pixel still counts as one, at 1:1 the derivatives
// land on either side of it.
vec4 shown(sampler2D image, vec4 area, vec4 bounds) {
    vec2 at = area.xy + uv * area.zw;
    vec2 size = vec2(textureSize(image, 0));
    int scaling = crop.mode % 3;
    int edges = crop.mode / 3;
    vec2 covered = fwidth(at) * size;
    bool grown = max(covered.x, covered.y) <= (scaling == 0 ? 1.25 : 1.001);
    if (grown) {
        vec2 texel = at * size;
        if (scaling == 1) {
            at = (floor(texel) + 0.5) / size;
        } else if (scaling == 2) {
            vec2 scale = 1.0 / max(covered, vec2(1e-6));
            vec2 centred = texel - 0.5;
            vec2 blend = clamp((fract(centred) - 0.5) * scale + 0.5, 0.0, 1.0);
            at = (floor(centred) + 0.5 + blend) / size;
        }
    }
    // averaging smooths the edges itself, and one sample a pixel would skip texels
    if (edges != 0 && grown) {
        return fxaa(image, at, 1.0 / max(size, vec2(1.0)), bounds, edges == 2);
    }
    if (grown) {
        return texture(image, clamp(at, bounds.xy, bounds.zw));
    }
    // each sample is bilinear, so it already averages its four texels
    ivec2 taps = ivec2(clamp(ceil(covered), 1.0, 4.0));
    vec4 sum = vec4(0.0);
    for (int y = 0; y < taps.y; y++) {
        for (int x = 0; x < taps.x; x++) {
            vec2 offset = ((vec2(x, y) + 0.5) / vec2(taps) - 0.5) * covered / size;
            sum += texture(image, clamp(at + offset, bounds.xy, bounds.zw));
        }
    }
    return sum / float(taps.x * taps.y);
}

void main() {
#ifdef STEREO
    vec3 left = shown(screen, crop.area, crop.bounds).rgb;
    vec3 right = shown(right_eye, crop.right_area, crop.right_bounds).rgb;
    if (crop.swap != 0) {
        vec3 other = left;
        left = right;
        right = other;
    }
    if (crop.stereo == 1) {
        vec3 red = vec3(dot(left, vec3(0.437, 0.449, 0.164)), dot(left, vec3(-0.062, -0.062, -0.024)), dot(left, vec3(-0.048, -0.050, -0.017)));
        vec3 cyan = vec3(dot(right, vec3(-0.011, -0.032, -0.007)), dot(right, vec3(0.377, 0.761, 0.009)), dot(right, vec3(-0.026, -0.093, 1.234)));
        colour = vec4(clamp(red + cyan, 0.0, 1.0), 1.0);
    } else {
        colour = vec4((int(gl_FragCoord.y) & 1) == 0 ? left : right, 1.0);
    }
#elif defined(PANEL)
    vec4 piece = shown(screen, crop.area, crop.bounds);
    colour = crop.veil > 0.0 ? vec4(0.0, 0.0, 0.0, crop.veil) : crop.veil < 0.0 ? vec4(piece.rgb, 1.0) * -crop.veil : piece;
#else
    colour = vec4(shown(screen, crop.area, crop.bounds).rgb, 1.0);
#endif
}
