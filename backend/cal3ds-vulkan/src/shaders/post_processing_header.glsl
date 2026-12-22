#version 450 core

// hlsl to glsl types
#define float2 vec2
#define float3 vec3
#define float4 vec4
#define uint2 uvec2
#define uint3 uvec3
#define uint4 uvec4
#define int2 ivec2
#define int3 ivec3
#define int4 ivec4

// hlsl to glsl function translation
#define frac fract
#define lerp mix

// Output variable
layout (location = 0) out float4 color;
// Input coordinates
layout (location = 0) in float2 frag_tex_coord;

layout (push_constant, std140) uniform PostProcessingInfo {
    mat4 pp_modelview_matrix;
    vec4 pp_screen_area;
    // Resolution: of the image the screen is in, and of one of its pixels
    vec4 i_resolution;
    int pp_screen_id_l;
    int pp_screen_id_r;
    float pp_output_rows;
    int pp_reverse_interlaced;
    float pp_edge_sharpness;
    float pp_output_columns;
    // Layer
    int layer;
};

// Resolution the screen is drawn at, and of one of its pixels
#define o_resolution float4(pp_output_rows, pp_output_columns, \
                            1.0 / pp_output_rows, 1.0 / pp_output_columns)

layout (set = 0, binding = 0) uniform sampler2D pp_screens[3];

#ifdef ARRAY_DYNAMIC_INDEX
#define color_texture pp_screens[pp_screen_id_l]
#define color_texture_r pp_screens[pp_screen_id_r]

float4 PPSample(int screen_id, float2 location)
{
    return texture(pp_screens[screen_id], location);
}

#define SampleOffset(offset) textureOffset(color_texture, frag_tex_coord, offset)
#else
// Without indexing by a value, color_texture and color_texture_r cannot be had: a shader that uses
// them fails to compile with these names in the log, and the built-in one is drawn with
#define color_texture color_texture_needs_a_gpu_that_indexes_sampler_arrays_use_Sample
#define color_texture_r color_texture_r_needs_a_gpu_that_indexes_sampler_arrays_use_SampleLayer
float4 PPSample(int screen_id, float2 location)
{
    switch (screen_id) {
    case 0:
        return texture(pp_screens[0], location);
    case 1:
        return texture(pp_screens[1], location);
    default:
        return texture(pp_screens[2], location);
    }
}

#define SampleOffset(offset)                                         \
    (pp_screen_id_l == 0 ? textureOffset(pp_screens[0], frag_tex_coord, offset) : \
     pp_screen_id_l == 1 ? textureOffset(pp_screens[1], frag_tex_coord, offset) : \
                           textureOffset(pp_screens[2], frag_tex_coord, offset))
#endif

// Interfacing functions
float4 Sample()
{
    return PPSample(pp_screen_id_l, frag_tex_coord);
}

float4 SampleLocation(float2 location)
{
    return PPSample(pp_screen_id_l, location);
}

float4 SampleLayer(int layer)
{
    return PPSample(layer == 0 ? pp_screen_id_l : pp_screen_id_r, frag_tex_coord);
}

float2 GetResolution()
{
    return i_resolution.xy;
}

float2 GetInvResolution()
{
    return i_resolution.zw;
}

float2 GetIResolution()
{
    return i_resolution.xy;
}

float2 GetIInvResolution()
{
    return i_resolution.zw;
}

float2 GetWindowResolution()
{
  return o_resolution.xy;
}

float2 GetInvWindowResolution()
{
  return o_resolution.zw;
}

float2 GetOResolution()
{
    return o_resolution.xy;
}

float2 GetOInvResolution()
{
    return o_resolution.zw;
}

float2 GetCoordinates()
{
    return frag_tex_coord;
}

void SetOutput(float4 color_in)
{
    color = color_in;
}

#line 1
