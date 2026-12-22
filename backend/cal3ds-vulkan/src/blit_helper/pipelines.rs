// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-blit-helper`: shaders, layouts and pipelines.

use super::pass_of;
use crate::scheduler::fatal;
use crate::{Device, Gfx};
use ash::vk;
use cal3ds_video::surface::PixelFormat;
use std::collections::HashMap;
use std::sync::Arc;
use vk::DescriptorType as Kind;

const fn binding(binding: u32, kind: Kind, stage: vk::ShaderStageFlags) -> vk::DescriptorSetLayoutBinding<'static> {
    vk::DescriptorSetLayoutBinding {
        binding,
        descriptor_type: kind,
        descriptor_count: 1,
        stage_flags: stage,
        p_immutable_samplers: std::ptr::null(),
        _marker: std::marker::PhantomData,
    }
}
type Binding = vk::DescriptorSetLayoutBinding<'static>;
const COMPUTE: vk::ShaderStageFlags = vk::ShaderStageFlags::COMPUTE;
const FRAGMENT: vk::ShaderStageFlags = vk::ShaderStageFlags::FRAGMENT;
pub const GRAPHICS_STAGES: vk::ShaderStageFlags =
    vk::ShaderStageFlags::from_raw(vk::ShaderStageFlags::VERTEX.as_raw() | FRAGMENT.as_raw());

// The last binding of the first three is the stencil in a buffer. The one that samples it stays for images with several
// samples, and for those that do not fit into the buffer.
pub const COMPUTE_BINDINGS: [Binding; 4] = [
    binding(0, Kind::SAMPLED_IMAGE, COMPUTE),
    binding(1, Kind::SAMPLED_IMAGE, COMPUTE),
    binding(2, Kind::STORAGE_IMAGE, COMPUTE),
    binding(3, Kind::UNIFORM_TEXEL_BUFFER, COMPUTE),
];
pub const TO_BUFFER_BINDINGS: [Binding; 4] = [
    binding(0, Kind::COMBINED_IMAGE_SAMPLER, COMPUTE),
    binding(1, Kind::COMBINED_IMAGE_SAMPLER, COMPUTE),
    binding(2, Kind::STORAGE_BUFFER, COMPUTE),
    binding(3, Kind::UNIFORM_TEXEL_BUFFER, COMPUTE),
];
pub const DEPTH_BLIT_BINDINGS: [Binding; 3] = [
    binding(0, Kind::COMBINED_IMAGE_SAMPLER, FRAGMENT),
    binding(1, Kind::COMBINED_IMAGE_SAMPLER, FRAGMENT),
    binding(2, Kind::UNIFORM_TEXEL_BUFFER, FRAGMENT),
];
/// Three textures, or the first of them.
pub const TEXTURE_BINDINGS: [Binding; 3] = [
    binding(0, Kind::COMBINED_IMAGE_SAMPLER, FRAGMENT),
    binding(1, Kind::COMBINED_IMAGE_SAMPLER, FRAGMENT),
    binding(2, Kind::COMBINED_IMAGE_SAMPLER, FRAGMENT),
];

macro_rules! spirv {
    ($name:literal) => {
        include_bytes!(concat!("../shaders/", $name, ".spv")).as_slice()
    };
}

/// Passes of compute shaders. Those with bytes read the stencil from the buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Compute {
    D24S8ToRgba8,
    D24S8ToRgba8Bytes,
    D24S8ToRgba8AllSamples,
    D16ToRg8,
    RelayoutColour,
    RelayoutRgb,
    RelayoutDepth,
    RelayoutDepthBytes,
    DepthToBuffer,
    DepthToBufferBytes,
}
impl Compute {
    const ALL: [(Self, &[u8]); 10] = [
        (Self::D24S8ToRgba8, spirv!("d24s8_to_rgba8.comp.sampled")),
        (Self::D24S8ToRgba8Bytes, spirv!("d24s8_to_rgba8.comp.bytes")),
        (Self::D24S8ToRgba8AllSamples, spirv!("d24s8_to_rgba8_ms.comp")),
        (Self::D16ToRg8, spirv!("d16_to_rg8.comp")),
        (Self::RelayoutColour, spirv!("relayout.comp.colour")),
        (Self::RelayoutRgb, spirv!("relayout.comp.rgb")),
        (Self::RelayoutDepth, spirv!("relayout.comp.sampled")),
        (Self::RelayoutDepthBytes, spirv!("relayout.comp.bytes")),
        (Self::DepthToBuffer, spirv!("depth_to_buffer.comp.sampled")),
        (Self::DepthToBufferBytes, spirv!("depth_to_buffer.comp.bytes")),
    ];
    fn layout(self) -> LayoutOf {
        use Compute::*;
        match self {
            D24S8ToRgba8 | D24S8ToRgba8Bytes | D24S8ToRgba8AllSamples | D16ToRg8 => LayoutOf::Compute,
            RelayoutColour | RelayoutRgb | RelayoutDepth | RelayoutDepthBytes => LayoutOf::Relayout,
            DepthToBuffer | DepthToBufferBytes => LayoutOf::ToBuffer,
        }
    }
}

/// Passes that draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fragment {
    DepthBlit,
    DepthBlitBytes,
    Rg8ToD16,
    Rgba8ToD24S8,
    Rgba4ToRgb5A1,
    Bicubic,
    ScaleForce,
    Xbrz,
    Mmpx,
    /// The last step of Anime4K, on the texture itself.
    Refine,
}
impl Fragment {
    fn code(self) -> (&'static [u8], LayoutOf) {
        match self {
            Self::DepthBlit => (spirv!("blit_depth_stencil.frag.sampled"), LayoutOf::DepthBlit),
            Self::DepthBlitBytes => (spirv!("blit_depth_stencil.frag.bytes"), LayoutOf::DepthBlit),
            Self::Rg8ToD16 => (spirv!("rg8_to_d16.frag"), LayoutOf::OneTexture),
            Self::Rgba8ToD24S8 => (spirv!("rgba8_to_d24s8.frag"), LayoutOf::OneTexture),
            Self::Rgba4ToRgb5A1 => (spirv!("rgba4_to_rgb5a1.frag"), LayoutOf::OneTexture),
            Self::Bicubic => (spirv!("bicubic.frag"), LayoutOf::OneTexture),
            Self::ScaleForce => (spirv!("scale_force.frag"), LayoutOf::OneTexture),
            Self::Xbrz => (spirv!("xbrz_freescale.frag"), LayoutOf::OneTexture),
            Self::Mmpx => (spirv!("mmpx.frag"), LayoutOf::OneTexture),
            Self::Refine => (spirv!("refine.frag"), LayoutOf::ThreeTextures),
        }
    }
}

#[derive(Clone, Copy)]
#[repr(usize)]
enum LayoutOf {
    Compute,
    ToBuffer,
    DepthBlit,
    OneTexture,
    ThreeTextures,
    /// Sets of `Compute`, more constants.
    Relayout,
}

pub struct Pipelines {
    device: Arc<Device>,
    /// By `LayoutOf`.
    layouts: [vk::PipelineLayout; 6],
    /// By `Compute`. Null where the device cannot do it.
    compute: [vk::Pipeline; Compute::ALL.len()],
    /// Made when they are first used. The format is that of the image that is drawn to.
    graphics: HashMap<(Fragment, PixelFormat), vk::Pipeline>,
}
impl Pipelines {
    /// `sets` in the order of `LayoutOf`.
    pub fn new(gfx: &Gfx, sets: [vk::DescriptorSetLayout; 5]) -> Self {
        let device = &gfx.device;
        let [compute, to_buffer, depth_blit, one, three] = sets;
        let layouts = [
            (compute, COMPUTE, 32, "compute"),
            (to_buffer, COMPUTE, 32, "compute_buffer"),
            (depth_blit, GRAPHICS_STAGES, 24, "two_textures"),
            (one, GRAPHICS_STAGES, 20, "single_texture"),
            (three, GRAPHICS_STAGES, 20, "three_textures"),
            (compute, COMPUTE, 72, "relayout"),
        ];
        let layouts = layouts.map(|(set, stages, size, name)| {
            let sets = [set];
            let constants = [vk::PushConstantRange { stage_flags: stages, offset: 0, size }];
            let info = vk::PipelineLayoutCreateInfo::default().set_layouts(&sets).push_constant_ranges(&constants);
            // SAFETY: the layouts of the sets are of this device.
            let layout = unsafe { device.raw.create_pipeline_layout(&info, None) };
            let layout = layout.unwrap_or_else(|error| fatal("No pipeline layout for a blit", error));
            device.set_name(layout, &format!("BlitHelper: {name}_pipeline_layout"));
            layout
        });
        let mut made = Self { device: device.clone(), layouts, compute: Default::default(), graphics: HashMap::new() };
        for (compute, code) in Compute::ALL {
            if compute != Compute::D24S8ToRgba8AllSamples || device.features.multisample {
                made.compute[compute as usize] = made.make_compute(compute, code);
            }
        }
        // The ones that a game needs in the middle of a frame are made here. The filters are a setting, and the rest is
        // rare.
        if device.features.shader_stencil_export {
            made.graphics(gfx, Fragment::DepthBlit, PixelFormat::D24S8);
            made.graphics(gfx, Fragment::DepthBlitBytes, PixelFormat::D24S8);
        }
        made
    }
    pub fn raw(&self) -> &ash::Device {
        &self.device.raw
    }
    pub fn compute(&self, compute: Compute) -> (vk::Pipeline, vk::PipelineLayout) {
        (self.compute[compute as usize], self.layouts[compute.layout() as usize])
    }
    pub fn graphics(
        &mut self,
        gfx: &Gfx,
        fragment: Fragment,
        format: PixelFormat,
    ) -> (vk::Pipeline, vk::PipelineLayout) {
        let (code, layout) = fragment.code();
        let layout = self.layouts[layout as usize];
        let device = &self.device;
        let make = || {
            let pass = pass_of(format);
            let pipeline = draws(device, code, layout, gfx.passes.get(&pass), &pass);
            let pipeline = pipeline.unwrap_or_else(|error| fatal("Pipeline creation for a blit failed", error));
            device.set_name(pipeline, &format!("BlitHelper: {fragment:?} {}", format.name()));
            pipeline
        };
        (*self.graphics.entry((fragment, format)).or_insert_with(make), layout)
    }
    fn make_compute(&self, compute: Compute, code: &[u8]) -> vk::Pipeline {
        let shader = Shader::new(&self.device, code);
        let stage = shader.stage(COMPUTE);
        let info =
            vk::ComputePipelineCreateInfo::default().stage(stage).layout(self.layouts[compute.layout() as usize]);
        // SAFETY: the module lives until after the call.
        let made = unsafe { self.device.raw.create_compute_pipelines(vk::PipelineCache::null(), &[info], None) };
        let pipeline = made.map(|made| made[0]);
        let pipeline =
            pipeline.unwrap_or_else(|(_, error)| fatal("Compute pipeline creation for a blit failed", error));
        self.device.set_name(pipeline, &format!("BlitHelper: {compute:?}"));
        pipeline
    }
}
impl Drop for Pipelines {
    fn drop(&mut self) {
        let raw = &self.device.raw;
        // SAFETY: the owner has waited for the GPU. Null handles are ignored.
        unsafe {
            for pipeline in self.compute.iter().chain(self.graphics.values()) {
                raw.destroy_pipeline(*pipeline, None);
            }
            for layout in self.layouts {
                raw.destroy_pipeline_layout(layout, None);
            }
        }
    }
}

/// A module, which is needed only while a pipeline is made from it.
struct Shader<'a>(&'a Device, vk::ShaderModule);
impl<'a> Shader<'a> {
    fn new(device: &'a Device, code: &[u8]) -> Self {
        // The bytes need not be aligned in the program.
        let words: Vec<u32> = bytemuck::pod_collect_to_vec(code);
        let info = vk::ShaderModuleCreateInfo::default().code(&words);
        // SAFETY: code from our own compiler.
        let module = unsafe { device.raw.create_shader_module(&info, None) };
        Self(device, module.unwrap_or_else(|error| fatal("A shader for blits was refused", error)))
    }
    fn stage(&self, stage: vk::ShaderStageFlags) -> vk::PipelineShaderStageCreateInfo<'static> {
        vk::PipelineShaderStageCreateInfo::default().stage(stage).module(self.1).name(c"main")
    }
}
impl Drop for Shader<'_> {
    fn drop(&mut self) {
        // SAFETY: the pipeline is made.
        unsafe { self.0.raw.destroy_shader_module(self.1, None) };
    }
}

/// A pipeline that draws one triangle over the viewport and overwrites what is there.
fn draws(
    device: &Device,
    fragment: &[u8],
    layout: vk::PipelineLayout,
    pass: vk::RenderPass,
    attached: &crate::render_pass::PassKey,
) -> Result<vk::Pipeline, vk::Result> {
    let (vertex, fragment) = (Shader::new(device, spirv!("full_screen_triangle.vert")), Shader::new(device, fragment));
    let stages = [vertex.stage(vk::ShaderStageFlags::VERTEX), fragment.stage(FRAGMENT)];
    let vertices = vk::PipelineVertexInputStateCreateInfo::default();
    let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
    let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::BACK)
        .front_face(vk::FrontFace::CLOCKWISE)
        .line_width(1.0);
    let samples = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let colour = [vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA)];
    let has_colour = attached.colour != PixelFormat::Invalid;
    let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&colour[..has_colour as usize]);
    let replace = vk::StencilOpState {
        fail_op: vk::StencilOp::REPLACE,
        pass_op: vk::StencilOp::REPLACE,
        depth_fail_op: vk::StencilOp::REPLACE,
        compare_op: vk::CompareOp::ALWAYS,
        compare_mask: 0xFF,
        write_mask: 0xFF,
        reference: 0,
    };
    let depth = vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(true)
        .depth_write_enable(true)
        .depth_compare_op(vk::CompareOp::ALWAYS)
        .stencil_test_enable(attached.depth == PixelFormat::D24S8)
        .front(replace)
        .back(replace);
    let dynamic = vk::PipelineDynamicStateCreateInfo::default()
        .dynamic_states(&[vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR]);
    let mut info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vertices)
        .input_assembly_state(&assembly)
        .viewport_state(&viewport)
        .rasterization_state(&rasterization)
        .multisample_state(&samples)
        .color_blend_state(&blend)
        .dynamic_state(&dynamic)
        .layout(layout)
        .render_pass(pass);
    if attached.depth != PixelFormat::Invalid {
        info = info.depth_stencil_state(&depth);
    }
    // SAFETY: what it points to lives until the call is over.
    let made = unsafe { device.raw.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None) };
    made.map(|made| made[0]).map_err(|(_, error)| error)
}

pub fn sampler(device: &Device, filter: vk::Filter, name: &str) -> vk::Sampler {
    let edge = vk::SamplerAddressMode::CLAMP_TO_EDGE;
    let info = vk::SamplerCreateInfo::default()
        .mag_filter(filter)
        .min_filter(filter)
        .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
        .address_mode_u(edge)
        .address_mode_v(edge)
        .address_mode_w(edge);
    // SAFETY: a plain description.
    let sampler = unsafe { device.raw.create_sampler(&info, None) };
    let sampler = sampler.unwrap_or_else(|error| fatal("No sampler for blits", error));
    device.set_name(sampler, name);
    sampler
}
