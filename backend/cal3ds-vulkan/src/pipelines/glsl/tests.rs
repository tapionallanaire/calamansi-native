// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-pipelines`: GLSL as the C++ generator and post-processing presets have it. `spirv-val`, which comes with
//! the NDK, looks at each result if it is in the `PATH`.

use super::*;
use std::process::{Command, Stdio};

/// Whether the module is one that Vulkan takes. True without the tool.
fn is_valid(words: &[u32]) -> bool {
    let run = Command::new("spirv-val")
        .args(["--target-env", "vulkan1.1", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(mut run) = run else {
        eprintln!("not validated, there is no spirv-val");
        return true;
    };
    std::io::Write::write_all(&mut run.stdin.take().unwrap(), bytemuck::cast_slice(words)).unwrap();
    let output = run.wait_with_output().unwrap();
    let text = [output.stdout, output.stderr].concat();
    eprint!("{}", String::from_utf8_lossy(&text));
    output.status.success()
}
fn fragment(source: &str, defines: &[(&str, &str)]) -> Vec<u32> {
    let words = compile(source, vk::ShaderStageFlags::FRAGMENT, defines).unwrap_or_else(|error| panic!("{error}"));
    assert!(is_valid(&words), "{source}");
    words
}
/// The instructions of a kind, without their first word.
fn all(words: &[u32], code: u32) -> Vec<&[u32]> {
    let mut found = Vec::new();
    let mut rest = &words[5..];
    while let [first, ..] = *rest {
        let (instruction, after) = rest.split_at((first >> 16) as usize);
        if first & 0xFFFF == code {
            found.push(&instruction[1..]);
        }
        rest = after;
    }
    found
}
/// `(set, binding)` of all resources.
fn places(words: &[u32]) -> Vec<(u32, u32)> {
    let decorations = all(words, 71);
    let of = |what| decorations.iter().filter(move |decoration| decoration[1] == what);
    let mut places: Vec<_> =
        of(33).map(|binding| (of(34).find(|set| set[0] == binding[0]).map_or(0, |set| set[2]), binding[2])).collect();
    places.sort();
    places
}

const HEAD: &str = "#version 450 core
#extension GL_ARB_separate_shader_objects : enable
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 color;
";

#[test]
fn a_sampler_is_a_texture_and_a_sampler_at_one_binding() {
    let words = fragment(
        &format!(
            "{HEAD}layout(set = 1, binding = 2) uniform sampler2D tex; // sampler2D tex;
             #define FETCH(at) textureLod(tex, at, 0.0)
             void main() {{ color = texture(tex, uv) + FETCH(uv) + vec4(textureSize(tex, 0), texelFetch(tex, ivec2(uv), 0).xy); }}"
        ),
        &[],
    );
    assert_eq!(places(&words), [(1, 2), (1, 2)]);
    assert_eq!(all(&words, 86).len(), 2, "OpSampledImage");
}

#[test]
fn defines_come_after_the_version() {
    let source =
        format!("{HEAD}#ifndef VALUE\n#error it is not defined\n#endif\nvoid main() {{ color = vec4(VALUE); }}");
    fragment(&source, &[("VALUE", "0.25"), ("OTHER", "1")]);
    assert!(compile(&source, vk::ShaderStageFlags::FRAGMENT, &[]).is_err());
    fragment("layout(location = 0) out vec4 c; void main() { c = vec4(1.0); }", &[]);
}

#[test]
fn faults_are_errors() {
    let compile = |source, stage| compile(source, stage, &[]);
    assert!(compile("void main() { x }", vk::ShaderStageFlags::FRAGMENT).is_err());
    assert!(compile("void main() { (", vk::ShaderStageFlags::FRAGMENT).is_err());
    assert!(compile("", vk::ShaderStageFlags::FRAGMENT).is_err());
    assert!(compile("void main() {}", vk::ShaderStageFlags::GEOMETRY).is_err());
    assert!(is_valid(&compile("void main() { gl_Position = vec4(0.0); }", vk::ShaderStageFlags::VERTEX).unwrap()));
}

/// The header of post-processing shaders in the C++, `pp_screens` indexed as `ARRAY_DYNAMIC_INDEX` has it or not.
#[test]
fn arrays_of_samplers() {
    let source = format!(
        "{HEAD}layout(push_constant, std140) uniform DrawInfo {{
             mat4 modelview_matrix; vec4 i_resolution; int screen_id_l; int screen_id_r; int layer;
         }};
         layout(set = 0, binding = 0) uniform sampler2D screens[3];
         vec4 GetScreen(int id, vec2 at) {{
         #ifdef ARRAY_DYNAMIC_INDEX
             return texture(screens[id], at);
         #else
             switch (id) {{
             case 0: return texture(screens[0], at);
             case 1: return texture(screens[1], at);
             case 2: return texture(screens[2], at);
             }}
             return vec4(0.0);
         #endif
         }}
         #define float2 vec2
         #define lerp mix
         void main() {{ color = lerp(GetScreen(screen_id_l, uv), GetScreen(screen_id_r, uv), float2(0.5).x); }}"
    );
    for defines in [&[][..], &[("ARRAY_DYNAMIC_INDEX", "1")]] {
        let words = fragment(&source, defines);
        assert_eq!(places(&words), [(0, 0), (0, 0)]);
        assert_eq!(all(&words, 28).len(), 2, "an array of textures and one of samplers");
    }
}

#[test]
fn samplers_as_parameters_and_gathers() {
    let words = fragment(
        &format!(
            "{HEAD}layout(set = 0, binding = 0) uniform sampler2D screens[3];
             layout(set = 0, binding = 1) uniform sampler2D tex;
             #define COMPONENT 1
             #define LOOK(t, at) texture(t, at)
             vec4 other(in sampler2D t, vec2 at);
             vec4 look(const vec2 at, sampler2D t) {{ return LOOK(t, at) + textureLod(t, at, 0.0); }}
             vec4 all_of(sampler2D t, vec2 at) {{ return look(at, t) + textureGather(t, at); }}
             void main() {{
                 color = all_of(tex, uv) + all_of(screens[int(uv.x)], uv) + LOOK(tex, uv)
                     + textureGather(screens[2], uv, COMPONENT) + textureGatherOffset(tex, max(uv, uv.yx), ivec2(1, 0), 2);
             }}"
        ),
        &[],
    );
    let gathers = all(&words, 96);
    let component = |gather: &&[u32]| all(&words, 43).iter().find(|constant| constant[1] == gather[4]).unwrap()[2];
    let mut components: Vec<_> = gathers.iter().map(component).collect();
    components.sort();
    assert_eq!(components, [0, 1, 2], "OpImageGather");
    assert!(all(&words, 88).iter().all(|sample| sample[4] & 4 == 0), "OpImageSampleExplicitLod with a gradient");
}

/// A component that is not understood would leave a `textureGrad` with the gradient that marks it.
#[test]
fn the_component_of_a_gather() {
    let gather = |component: &str| {
        format!(
            "{HEAD}layout(set = 0, binding = 0) uniform sampler2D tex; const int GREEN = 1;
             void main() {{ color = textureGather(tex, uv, {component}); }}"
        )
    };
    for (component, number) in [("GREEN", 1), ("GREEN + 1", 2), ("3", 3), ("int(2)", 2)] {
        let words = fragment(&gather(component), &[]);
        let gathers = all(&words, 96);
        assert_eq!(gathers.len(), 1, "{component}");
        let used = all(&words, 43).into_iter().find(|constant| constant[1] == gathers[0][4]).unwrap()[2];
        assert_eq!(used, number, "{component}");
    }
    for faulty in ["4", "-1", "int(uv.x)"] {
        assert!(compile(&gather(faulty), vk::ShaderStageFlags::FRAGMENT, &[]).is_err(), "{faulty}");
    }
}

#[test]
fn comments() {
    assert_eq!(tokens("a/*/ b /*/c//d\ne").concat(), "a c\ne");
    assert_eq!(tokens("a/**/b/* c").concat(), "a b ");
}

#[test]
fn a_function_may_end_without_a_value() {
    fragment(
        &format!(
            "{HEAD}vec4 f(int a) {{ switch (a) {{ case 0: return vec4(uv, uv); default: return vec4(1.0); }} }} void main() {{ color = f(int(uv.x)); }}"
        ),
        &[],
    );
}

/// `DefineLookupFunctions` of the generator.
#[test]
fn texel_buffers() {
    let words = fragment(
        &format!(
            "{HEAD}precision highp samplerBuffer;
             layout(set = 0, binding = 3) uniform samplerBuffer lf;
             layout(set = 0, binding = 5) uniform highp samplerBuffer rgba;
             float look(int offset, int index) {{ return texelFetch(lf, offset + (index << 1)).r; }}
             void main() {{ color = texelFetch(rgba, int(uv.x)) * look(3, int(uv.y)); }}"
        ),
        &[],
    );
    assert_eq!(places(&words), [(0, 3), (0, 5)]);
    assert_eq!(all(&words, 95).len(), 2, "OpImageFetch");
    // Dimension Buffer, sampled. One type for both.
    let images = all(&words, 25);
    assert_eq!(images.len(), 1);
    assert_eq!((images[0][2], images[0][6]), (5, 1));
}

#[test]
fn shadow_rendering() {
    let body = |swap: &str| {
        format!(
            "{HEAD}layout(set = 2, binding = 0, r32ui) uniform uimage2D shadow_buffer;
             #define beginInvocationInterlock beginInvocationInterlockARB
             #define endInvocationInterlock endInvocationInterlockARB
             void main() {{
                 ivec2 image_coord = ivec2(gl_FragCoord.xy);
                 {swap}
             }}"
        )
    };
    let words = fragment(
        &body(
            "uint old = imageLoad(shadow_buffer, image_coord).x; uint new1; uint old2;
             do {
                 old2 = old;
                 new1 = min(old, 5u);
             } while ((old = imageAtomicCompSwap(shadow_buffer, image_coord, old, new1)) != old2);",
        ),
        &[],
    );
    let swaps = all(&words, 230);
    assert_eq!(swaps.len(), 1);
    // The value goes before what it is compared with, unlike in GLSL.
    let parameters: Vec<_> = all(&words, 55).iter().map(|parameter| parameter[1]).collect();
    assert_eq!(swaps[0][6..], [parameters[2], parameters[1]]);

    let words = fragment(
        &body(
            "beginInvocationInterlock();
             uint old_shadow = imageLoad(shadow_buffer, image_coord).x;
             imageStore(shadow_buffer, image_coord, uvec4(old_shadow + 1u));
             endInvocationInterlock();",
        ),
        &[],
    );
    assert_eq!((all(&words, 5364).len(), all(&words, 5365).len()), (1, 1));
    assert!(all(&words, 16).iter().any(|mode| mode[1] == 5366), "PixelInterlockOrderedEXT");
}

#[test]
fn the_pixel_that_is_drawn_to() {
    let words = fragment(
        &format!(
            "{HEAD}layout(input_attachment_index = 0, set = 2, binding = 2) uniform subpassInput own_color;
             vec4 destination() {{ return subpassLoad(own_color); }}
             void main() {{ color = min(destination(), vec4(uv, 0.0, 1.0)); }}"
        ),
        &[],
    );
    assert_eq!(places(&words), [(2, 2)]);
    assert_eq!(all(&words, 98).len(), 1, "OpImageRead");
    assert!(all(&words, 71).iter().any(|decoration| decoration[1..] == [43, 0]), "InputAttachmentIndex");
}

#[test]
fn barycentric_coordinates() {
    for suffix in ["EXT", "NV"] {
        let words = fragment(
            &format!(
                "{HEAD}#define pervertex pervertex{suffix}
                 #define gl_BaryCoord gl_BaryCoord{suffix}
                 layout(location = 6) in pervertex vec4 normquats[];
                 void main() {{
                     vec4 q0 = normquats[0]; vec4 q1 = normquats[1]; vec4 q2 = normquats[2];
                     if (dot(q0, q1) < 0.0) {{ q1 = -q1; }}
                     color = gl_BaryCoord.x * q0 + gl_BaryCoord.y * q1 + gl_BaryCoord.z * q2 + vec4(uv, uv);
                 }}"
            ),
            &[],
        );
        assert!(all(&words, 71).iter().any(|decoration| decoration[1..] == [30, 6]), "Location");
        assert_eq!(all(&words, 71).iter().filter(|decoration| decoration[1] == 5285).count(), 1, "PerVertexKHR");
    }
}

/// The shaders of the C++ renderer, where its checkout is.
#[test]
fn shaders_of_the_cpp() {
    let Some(folder) = std::env::var_os("CAL3DS_CPP_SHADERS").map(std::path::PathBuf::from) else {
        return eprintln!("not tested, CAL3DS_CPP_SHADERS is not set");
    };
    let mut count = 0;
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let stage = match path.extension().and_then(|end| end.to_str()) {
            Some("frag") => vk::ShaderStageFlags::FRAGMENT,
            Some("vert") => vk::ShaderStageFlags::VERTEX,
            _ => continue,
        };
        let name = path.file_name().unwrap().to_str().unwrap();
        // Compiled before the build: one writes gl_FragStencilRefARB, one has a sampler of several types.
        let left_out = ["vulkan_blit_depth_stencil.frag", "vulkan_stand_in.frag"];
        if !name.starts_with("vulkan_") || left_out.contains(&name) {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        for defines in [&[][..], &[("ARRAY_DYNAMIC_INDEX", "1")]] {
            match compile(&source, stage, defines) {
                Ok(words) => assert!(is_valid(&words), "{}", path.display()),
                Err(error) => panic!("{} does not compile: {error}", path.display()),
            }
            count += 1;
        }
    }
    assert!(count > 10);
}

/// What the generators write: fragment shaders of draws that only GLSL has, and vertex shaders of a game's program.
#[test]
fn shaders_of_the_generators() {
    use cal3ds_pica::regs::{BlendEquation, FragmentOperationMode, ProcTexFilter, RegsInternal, TextureType};
    use cal3ds_pica::{fs_config::FsConfig, glsl, shader_gen::Profile, shader_gen::VsConfig, shader_gen::VsExtra};
    type Set = fn(&mut RegsInternal);
    let draws: [(Set, u32); 5] = [
        (|regs| regs.framebuffer.output_merger_mut().set_fragment_operation_mode(FragmentOperationMode::SHADOW), 0),
        (|regs| regs.texturing.texture0_mut().set_texture_type(TextureType::SHADOW_CUBE), 0),
        (
            |regs| {
                let merger = regs.framebuffer.output_merger_mut();
                merger.set_alphablend_enable(true);
                merger.alpha_blending_mut().set_blend_equation_rgb(BlendEquation::MIN);
            },
            95, // OpImageFetch, of what is behind
        ),
        (
            |regs| {
                regs.texturing.main_config_mut().set_texture3_enable(true);
                regs.texturing.proctex_mut().set_noise_enable(true);
                regs.texturing.proctex_lut_mut().set_filter(ProcTexFilter::LINEAR);
            },
            0,
        ),
        (|regs| regs.lighting.set_disable(false), 0),
    ];
    for shader_interlock in [false, true] {
        for (set, code) in draws {
            let mut regs = RegsInternal::default();
            set(&mut regs);
            let profile = Profile { shader_interlock, geometry_shader: true, ..Default::default() };
            let mut config = FsConfig::new(&regs);
            config.apply_profile(&profile);
            let words = fragment(&glsl::fragment(&config, false, &profile), &[]);
            assert!(code == 0 || !all(&words, code).is_empty());
        }
    }
    let mut game = crate::disk_cache::tests::pica(2);
    for n in 0..8 {
        let mut config = VsConfig::new(&mut game.state);
        config.used_attributes = 1;
        config.attributes[0] = [0, 3, 4, 0];
        let [clip_planes, geometry_shader, accurate_mul] = [1, 2, 4].map(|bit| n & bit != 0);
        let extra = VsExtra { clip_planes, geometry_shader, accurate_mul, ..Default::default() };
        let source = glsl::vertex(&game.state.vs, &config, &extra).unwrap();
        let words = compile(&source, vk::ShaderStageFlags::VERTEX, &[]).unwrap();
        assert!(is_valid(&words), "{source}");
        // The renderer draws the depth of some draws first, and compares with it.
        let decorated = |what: &[u32]| all(&words, 71).iter().any(|decoration| decoration[1..] == *what);
        assert_eq!((decorated(&[18]), decorated(&[11, 3])), (!geometry_shader, clip_planes && !geometry_shader));
    }
}
