// Copyright 2026 Citra Emulator Project / Azahar Emulator Project
// Licensed under GPLv2 or any later version
// Refer to the misc/licenses/gplv2.txt file included.
// SPDX-License-Identifier: GPL-2.0-or-later
// Ported from azahar-rf src/video_core/host_shaders/vulkan_cursor.frag.

#version 450 core
#extension GL_ARB_separate_shader_objects : enable

layout (location = 0) out vec4 color;

void main() {
    color = vec4(1.0, 1.0, 1.0, 1.0);
}
