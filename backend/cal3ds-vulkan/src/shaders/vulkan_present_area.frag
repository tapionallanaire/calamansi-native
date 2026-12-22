// Copyright 2026 Azahar Emulator Project
// Licensed under GPLv2 or any later version
// Refer to the license.txt file included.

// A screen shown smaller than its image (the resolution it is rendered at is above the display's):
// each pixel of the display gets the average of all of the image's pixels it covers, each by the
// part of it that is covered, so that what was rendered beyond the display's pixels smooths the
// picture (supersampling). One filtered sample, as the screen is drawn otherwise, takes four of the
// image's pixels with weights that change from one pixel of the display to the next, and from twice
// the display's size on leaves pixels of the image out altogether.
//
// The pixels covered are taken two at a time along each side: one filtered sample between two of
// them, nearer the one more of which is covered, is their weighted sum. Up to six a side (three
// samples, nine in all; four for an image up to three times the display's size); of a larger image
// the middle five pixels' width is averaged. Needs a sampler that filters.
//
// The average is of the pixels' values, as the console's own filter takes it where a game has its
// picture halved on the way to the screen (and as a filtered sample mixes two pixels: an average
// of the light they give would need every pixel read by itself, four times the samples).
// SPDX-License-Identifier: GPL-2.0-or-later
// Ported from azahar-rf src/video_core/host_shaders/vulkan_present_area.frag.
//@variant plain
//@variant indexed ARRAY_DYNAMIC_INDEX

#version 450 core
#extension GL_ARB_separate_shader_objects : enable

layout (location = 0) in highp vec2 frag_tex_coord;
layout (location = 0) out mediump vec4 color_out;

layout (push_constant, std140) uniform DrawInfo {
    mat4 modelview_matrix;
    // The part of the image that is the screen: its lowest and highest coordinates
    vec4 screen_area;
    // Its size in pixels, and that of a pixel
    vec4 image_size;
    int screen_id_l;
    int screen_id_r;
    float output_rows;
    int reverse_interlaced;
};

layout (set = 0, binding = 0) uniform mediump sampler2D screen_textures[3];

mediump vec3 SampleScreen(highp vec2 coord) {
#ifdef ARRAY_DYNAMIC_INDEX
    return textureLod(screen_textures[screen_id_l], coord, 0.0).rgb;
#else
    switch (screen_id_l) {
    case 0:
        return textureLod(screen_textures[0], coord, 0.0).rgb;
    case 1:
        return textureLod(screen_textures[1], coord, 0.0).rgb;
    default:
        return textureLod(screen_textures[2], coord, 0.0).rgb;
    }
#endif
}

// How much of the two pixels from `first` on lies between `low` and `high` (x: both together),
// and where between their centres a filtered sample is their sum by those parts (y, in pixels)
highp vec2 Pair(highp float first, highp float low, highp float high) {
    highp float one = clamp(min(first + 1.0, high) - max(first, low), 0.0, 1.0);
    highp float other = clamp(min(first + 2.0, high) - max(first + 1.0, low), 0.0, 1.0);
    highp float both = one + other;
    return vec2(both, first + 0.5 + other / max(both, 1e-6));
}

void main() {
    // Where the pixel of the display lies in the image, in the image's pixels, and how many of
    // them it covers along each of the image's sides (the screens lie on their side in the image,
    // so of the two derivatives of a coordinate one is zero). Not less than one: an image shown
    // larger along a side is filtered along it as one sample would.
    highp vec2 at = frag_tex_coord * image_size.xy;
    highp vec2 span = clamp(abs(dFdx(at)) + abs(dFdy(at)), vec2(1.0), vec2(5.0));
    highp vec2 low = at - 0.5 * span;
    highp vec2 high = at + 0.5 * span;
    // Nothing of what lies beside the screen in a larger image, nor past the image's edge
    highp vec2 area_low = vec2(0.0);
    highp vec2 area_high = image_size.xy;
    if (screen_area.z > screen_area.x && screen_area.w > screen_area.y) {
        area_low = screen_area.xy * image_size.xy;
        area_high = screen_area.zw * image_size.xy;
    }
    low = clamp(low, area_low, area_high - 1.0);
    high = clamp(high, low + 1.0, area_high);

    highp vec2 first = floor(low);
    mediump vec3 sum = vec3(0.0);
    highp float covered = 0.0;
    for (int row = 0; row < 3; row++) {
        highp vec2 along = Pair(first.y + 2.0 * float(row), low.y, high.y);
        if (along.x <= 0.0) {
            continue;
        }
        for (int column = 0; column < 3; column++) {
            highp vec2 across = Pair(first.x + 2.0 * float(column), low.x, high.x);
            if (across.x <= 0.0) {
                continue;
            }
            highp float part = across.x * along.x;
            sum += SampleScreen(vec2(across.y, along.y) * image_size.zw) * part;
            covered += part;
        }
    }
    color_out = vec4(sum / max(covered, 1e-6), 1.0);
}
