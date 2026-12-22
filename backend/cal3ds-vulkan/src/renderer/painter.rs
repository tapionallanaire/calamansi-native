// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-renderer`: the pipelines that draw the screens, and what is recorded with them.

use super::compose::{DrawInfo, Plan, ScreenDraw, Vertex, pipeline};
use crate::buffers::{StreamBuffer, StreamKind};
use crate::descriptors::DescriptorHeap;
use crate::device::Image;
use crate::pipelines::{compile_glsl, shader_module};
use crate::present::{COLOUR, COLOUR_LAYER, Frame, Target};
use crate::rasterizer::ScreenImage;
use crate::scheduler::{Bound, GpuSpanMeter, SpanSum, fatal};
use crate::{Device, Gfx};
use ash::vk;
use cal3ds_api::Settings;
use cal3ds_video::frame_output::post_shader_source;
use std::path::Path;
use std::sync::Arc;

pub(super) const LOG: &str = "Render.Vulkan";
const VERTEX_BUFFER_SIZE: u64 = 16 * 8192;
const BOTH_STAGES: vk::ShaderStageFlags =
    vk::ShaderStageFlags::from_raw(vk::ShaderStageFlags::VERTEX.as_raw() | vk::ShaderStageFlags::FRAGMENT.as_raw());

/// What a post-processing shader is written against: the interface of the OpenGL renderer (after Dolphin's), here with the
/// screen's values from the push constants ([`DrawInfo`], under names of their own) and its picture from the array of
/// screens. Names of the OpenGL renderer that stand for something else here are macros.
const POST_PROCESSING_HEADER: &str = include_str!("../shaders/post_processing_header.glsl");

/// A shader in two variants: for GPUs that index an array of samplers by a value, and for the others.
macro_rules! variants {
    ($file:literal, $indexed:literal, $plain:literal) => {
        [
            include_bytes!(concat!("../shaders/", $file, ".", $indexed, ".spv")).as_slice(),
            include_bytes!(concat!("../shaders/", $file, ".", $plain, ".spv")).as_slice(),
        ]
    };
    ($file:literal) => {
        variants!($file, "indexed", "plain")
    };
}
/// By the number of the pipeline.
const FRAGMENT_SHADERS: [[&[u8]; 2]; pipeline::CUSTOM] = [
    variants!("vulkan_present.frag"),
    variants!("vulkan_present_anaglyph.frag"),
    variants!("vulkan_present_interlaced.frag"),
    variants!("vulkan_present_sgsr1.frag"),
    variants!("vulkan_present_sgsr1.frag", "edge_indexed", "edge_plain"),
    variants!("vulkan_present_light.frag"),
    variants!("vulkan_present_cubic.frag"),
    variants!("vulkan_present_area.frag"),
];

/// Something to draw the screens into.
pub(super) struct Canvas {
    pub target: CanvasTarget,
    /// Clears all of it first.
    pub pass: vk::RenderPass,
    pub pass_uncleared: vk::RenderPass,
    pub extent: vk::Extent2D,
    pub rotation: u32,
    /// The window whose drawing is measured by it.
    pub window: Option<usize>,
}
#[derive(Clone)]
pub(super) enum CanvasTarget {
    /// One that gets its image of the display on the render thread may come to have none.
    Frame(Target),
    Framebuffer(vk::Framebuffer),
}
impl CanvasTarget {
    /// For recorded commands.
    fn get(&self) -> Option<vk::Framebuffer> {
        match self {
            Self::Frame(target) => target.get().map(|picture| picture.framebuffer),
            Self::Framebuffer(framebuffer) => Some(*framebuffer),
        }
    }
}
impl Canvas {
    pub fn of(frame: &Frame, window: usize) -> Self {
        let Frame { pass, pass_uncleared, extent, pre_rotation: rotation, .. } = *frame;
        let target = CanvasTarget::Frame(frame.target());
        Self { target, pass, pass_uncleared, extent, rotation, window: Some(window) }
    }
}

/// An image of our own that screens can be drawn into, for pictures that no window shows. After the pass it is in the
/// layout `TRANSFER_SRC_OPTIMAL`.
pub(super) struct Offscreen {
    device: Arc<Device>,
    pub image: Image,
    view: vk::ImageView,
    framebuffer: vk::Framebuffer,
}
impl Drop for Offscreen {
    fn drop(&mut self) {
        // SAFETY: the owner has waited for the GPU. Null handles are fine.
        unsafe {
            self.device.raw.destroy_framebuffer(self.framebuffer, None);
            self.device.raw.destroy_image_view(self.view, None);
        }
        self.device.destroy_image(std::mem::take(&mut self.image));
    }
}

#[derive(Clone, Copy)]
struct Pair {
    blending: vk::Pipeline,
    opaque: vk::Pipeline,
}
/// The post-processing shader that was loaded, or not found, or failed. Empty for the built-in one.
#[derive(Default)]
struct Custom {
    name: String,
    text: Option<String>,
}

/// It has to be dropped after the `Gfx`, or once the GPU is done.
pub(super) struct Painter {
    device: Arc<Device>,
    /// Of what is drawn into.
    pub format: vk::Format,
    /// For images of our own. Those of the windows are compatible with them.
    pass: vk::RenderPass,
    pass_uncleared: vk::RenderPass,
    heap: DescriptorHeap,
    layout: vk::PipelineLayout,
    cursor_layout: vk::PipelineLayout,
    vertex_shader: vk::ShaderModule,
    linear: vk::Sampler,
    nearest: vk::Sampler,
    /// Whether an array of samplers is indexed by a value.
    indexed: bool,
    pipelines: [Option<Pair>; pipeline::COUNT],
    cursor: vk::Pipeline,
    custom: [Custom; 2],
    vertices: StreamBuffer,
    meter: Arc<GpuSpanMeter>,
}

impl Painter {
    pub fn new(gfx: &Gfx, format: vk::Format, indexed: bool) -> Self {
        let device = &gfx.device;
        let raw = &device.raw;
        let bindings = [vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(3)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)];
        let heap = DescriptorHeap::with_count(device, gfx.scheduler.ticks(), &bindings, 32);
        let made = || -> Result<Self, vk::Result> {
            let sets = [heap.layout()];
            let constants =
                [vk::PushConstantRange { stage_flags: BOTH_STAGES, offset: 0, size: size_of::<DrawInfo>() as u32 }];
            let info = vk::PipelineLayoutCreateInfo::default().set_layouts(&sets).push_constant_ranges(&constants);
            let sampler = |filter, mipmaps| {
                let edge = vk::SamplerAddressMode::CLAMP_TO_EDGE;
                let info = vk::SamplerCreateInfo::default()
                    .mag_filter(filter)
                    .min_filter(filter)
                    .mipmap_mode(mipmaps)
                    .address_mode_u(edge)
                    .address_mode_v(edge)
                    .max_anisotropy(1.0);
                // SAFETY: a plain sampler.
                unsafe { raw.create_sampler(&info, None) }
            };
            // A device that cannot make one of these ends the program, so nothing is given back on the way.
            // SAFETY: complete descriptions.
            let (layout, cursor_layout) = unsafe {
                (
                    raw.create_pipeline_layout(&info, None)?,
                    raw.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default(), None)?,
                )
            };
            let mut painter = Self {
                device: device.clone(),
                format,
                pass: create_pass(device, format, vk::AttachmentLoadOp::CLEAR)?,
                pass_uncleared: create_pass(device, format, vk::AttachmentLoadOp::DONT_CARE)?,
                layout,
                cursor_layout,
                vertex_shader: built_in(device, include_bytes!("../shaders/vulkan_present.vert.spv"))?,
                linear: sampler(vk::Filter::LINEAR, vk::SamplerMipmapMode::LINEAR)?,
                nearest: sampler(vk::Filter::NEAREST, vk::SamplerMipmapMode::NEAREST)?,
                indexed,
                pipelines: [None; pipeline::COUNT],
                cursor: vk::Pipeline::null(),
                custom: Default::default(),
                vertices: StreamBuffer::new(
                    device,
                    vk::BufferUsageFlags::VERTEX_BUFFER,
                    VERTEX_BUFFER_SIZE,
                    StreamKind::Stream,
                ),
                meter: Arc::new(GpuSpanMeter::new(device)),
                heap,
            };
            // Those of the post-processing shaders are made when they are loaded.
            for (number, variants) in FRAGMENT_SHADERS.into_iter().enumerate() {
                let shader = built_in(device, variants[usize::from(!indexed)])?;
                let pair = painter.screen_pipelines(shader);
                // SAFETY: the pipelines have what they need of it.
                unsafe { raw.destroy_shader_module(shader, None) };
                painter.pipelines[number] = Some(pair?);
            }
            painter.cursor = painter.cursor_pipeline()?;
            Ok(painter)
        }();
        made.unwrap_or_else(|error| fatal("Unable to build present pipelines", error))
    }

    fn screen_pipelines(&self, fragment: vk::ShaderModule) -> Result<Pair, vk::Result> {
        let make = |blends| {
            let (constant, rest) = (vk::BlendFactor::CONSTANT_ALPHA, vk::BlendFactor::ONE_MINUS_CONSTANT_ALPHA);
            let blend = vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(blends)
                .src_color_blend_factor(constant)
                .dst_color_blend_factor(rest)
                .src_alpha_blend_factor(constant)
                .dst_alpha_blend_factor(rest);
            let modules = [self.vertex_shader, fragment];
            self.pipeline(modules, self.layout, vk::PrimitiveTopology::TRIANGLE_STRIP, 2, blend)
        };
        let blending = make(true)?;
        // SAFETY: just made, and nobody has it.
        let opaque = make(false).inspect_err(|_| unsafe { self.device.raw.destroy_pipeline(blending, None) })?;
        Ok(Pair { blending, opaque })
    }
    /// Only a position, and it inverts the colours below it.
    fn cursor_pipeline(&self) -> Result<vk::Pipeline, vk::Result> {
        let vertex = built_in(&self.device, include_bytes!("../shaders/vulkan_cursor.vert.spv"))?;
        let fragment = built_in(&self.device, include_bytes!("../shaders/vulkan_cursor.frag.spv"))?;
        let blend = vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(true)
            .src_color_blend_factor(vk::BlendFactor::ONE_MINUS_DST_COLOR)
            .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_COLOR)
            .src_alpha_blend_factor(vk::BlendFactor::ONE)
            .dst_alpha_blend_factor(vk::BlendFactor::ZERO);
        let list = vk::PrimitiveTopology::TRIANGLE_LIST;
        let made = self.pipeline([vertex, fragment], self.cursor_layout, list, 1, blend);
        // SAFETY: the pipeline has what it needs of them.
        unsafe {
            self.device.raw.destroy_shader_module(vertex, None);
            self.device.raw.destroy_shader_module(fragment, None);
        }
        made
    }
    /// The vertices are `pairs` pairs of floats, each an input of the vertex shader.
    fn pipeline(
        &self,
        [vertex, fragment]: [vk::ShaderModule; 2],
        layout: vk::PipelineLayout,
        topology: vk::PrimitiveTopology,
        pairs: u32,
        blend: vk::PipelineColorBlendAttachmentState,
    ) -> Result<vk::Pipeline, vk::Result> {
        let stage =
            |stage, module| vk::PipelineShaderStageCreateInfo::default().stage(stage).module(module).name(c"main");
        let stages = [stage(vk::ShaderStageFlags::VERTEX, vertex), stage(vk::ShaderStageFlags::FRAGMENT, fragment)];
        let binding = [vk::VertexInputBindingDescription {
            binding: 0,
            stride: 8 * pairs,
            input_rate: vk::VertexInputRate::VERTEX,
        }];
        let attributes: Vec<_> = (0..pairs)
            .map(|location| vk::VertexInputAttributeDescription {
                location,
                binding: 0,
                format: vk::Format::R32G32_SFLOAT,
                offset: 8 * location,
            })
            .collect();
        let input = vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&binding)
            .vertex_attribute_descriptions(&attributes);
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(topology);
        let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default()
            .cull_mode(vk::CullModeFlags::NONE)
            .front_face(vk::FrontFace::CLOCKWISE)
            .line_width(1.0);
        let samples =
            vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let blend = [blend.color_write_mask(vk::ColorComponentFlags::RGBA)];
        let blending = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend);
        let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR, vk::DynamicState::BLEND_CONSTANTS];
        // The cursor blends with no constants. What a pipeline names as dynamic has to be set before it draws.
        let dynamic = &dynamic[..if pairs == 2 { 3 } else { 2 }];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(dynamic);
        let info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&input)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&samples)
            .color_blend_state(&blending)
            .dynamic_state(&dynamic)
            .layout(layout)
            .render_pass(self.pass);
        // SAFETY: a complete description, whose parts live through the call.
        let made = unsafe { self.device.raw.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None) };
        made.map(|pipelines| pipelines[0]).map_err(|(_, error)| {
            log::error!(target: LOG, "A present pipeline could not be made: {error}");
            error
        })
    }

    /// Which of the two post-processing shaders are there.
    pub fn custom(&self) -> [bool; 2] {
        [pipeline::CUSTOM, pipeline::CUSTOM_ANAGLYPH].map(|number| self.pipelines[number].is_some())
    }
    /// Compiles the post-processing shaders that the settings name, where they changed. `folder` is the user's.
    pub fn load_custom(&mut self, gfx: &mut Gfx, settings: &Settings, folder: &Path) {
        for (k, name) in [&settings.pp_shader_name, &settings.anaglyph_shader_name].into_iter().enumerate() {
            let (number, anaglyph) = (pipeline::CUSTOM + k, k == 1);
            // "None (builtin)", "Dubois (builtin)", and on Android "Horizontal (builtin)" where the one without 3D is
            // read while a 3D mode is set.
            let name = if name.ends_with("(builtin)") { "" } else { name };
            // Read again each time: a shader that is being written is taken anew once it is saved.
            let text = (!name.is_empty()).then(|| post_shader_source(folder, name, anaglyph)).flatten();
            if self.custom[k].name == name && self.custom[k].text == text {
                continue;
            }
            if let Some(before) = self.pipelines[number].take() {
                // It may still be drawn with by what is on its way to the GPU.
                gfx.finish();
                self.destroy(before);
            }
            if !name.is_empty() {
                self.pipelines[number] = match &text {
                    Some(text) => self.compile_custom(name, text),
                    None => {
                        log::error!(
                            target: LOG,
                            "Post-processing shader {name}.glsl not found in {}, the built-in one is used",
                            if anaglyph { "shaders/anaglyph" } else { "shaders" }
                        );
                        None
                    }
                };
                if self.pipelines[number].is_some() {
                    let what = if anaglyph { " for anaglyph 3D" } else { "" };
                    log::info!(target: LOG, "Post-processing shader {name} loaded{what}");
                }
            }
            self.custom[k] = Custom { name: name.to_owned(), text };
        }
    }
    fn compile_custom(&self, name: &str, text: &str) -> Option<Pair> {
        let defines: &[_] = if self.indexed { &[("ARRAY_DYNAMIC_INDEX", "")] } else { &[] };
        let code = format!("{POST_PROCESSING_HEADER}{text}");
        let words = compile_glsl(&code, vk::ShaderStageFlags::FRAGMENT, defines);
        let Some(shader) = words.ok().and_then(|words| shader_module(&self.device, &with_uniform_index(&words)).ok())
        else {
            log::error!(
                target: LOG,
                "Post-processing shader {name} could not be compiled (see the shader's log above), the built-in one is used"
            );
            return None;
        };
        let pair = self.screen_pipelines(shader);
        // SAFETY: the pipelines have what they need of it.
        unsafe { self.device.raw.destroy_shader_module(shader, None) };
        if pair.is_err() {
            log::error!(
                target: LOG,
                "Post-processing shader {name} cannot be drawn with, the built-in one is used"
            );
        }
        pair.ok()
    }
    fn destroy(&self, pair: Pair) {
        // SAFETY: the GPU is done with them.
        unsafe {
            self.device.raw.destroy_pipeline(pair.blending, None);
            self.device.raw.destroy_pipeline(pair.opaque, None);
        }
    }

    pub fn offscreen(&self, extent: vk::Extent2D) -> Result<(Offscreen, Canvas), vk::Result> {
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(self.format)
            .extent(extent.into())
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC);
        // From here on `drop` cleans up.
        let mut made = Offscreen {
            device: self.device.clone(),
            image: self.device.create_image(&info)?,
            view: vk::ImageView::null(),
            framebuffer: vk::Framebuffer::null(),
        };
        made.view = colour_view(&self.device, made.image.handle, self.format)?;
        let views = [made.view];
        let info = vk::FramebufferCreateInfo::default()
            .render_pass(self.pass)
            .attachments(&views)
            .width(extent.width)
            .height(extent.height)
            .layers(1);
        // SAFETY: a view of that size, and a pass with one attachment of its format.
        made.framebuffer = unsafe { self.device.raw.create_framebuffer(&info, None) }?;
        let canvas = Canvas {
            target: CanvasTarget::Framebuffer(made.framebuffer),
            pass: self.pass,
            pass_uncleared: self.pass_uncleared,
            extent,
            rotation: 0,
            window: None,
        };
        Ok((made, canvas))
    }

    /// Time that the GPU took to draw the frames of each window since the last call.
    pub fn take_times(&self) -> [SpanSum; 2] {
        let [main, second, ..] = self.meter.take();
        [main, second]
    }

    /// Records all of it as one command. A submission has to follow before other draws: nobody knows of the pipeline and
    /// the vertex buffer that are bound then.
    pub fn paint(
        &mut self,
        gfx: &mut Gfx,
        canvas: &Canvas,
        plan: Plan,
        screens: &[ScreenImage; 3],
        background: [f32; 4],
    ) {
        // First, as this may submit: what is committed below is for the submission that has these draws.
        gfx.end_pass();
        let Plan { clears, draws, cursor } = plan;

        let mut bytes: Vec<u8> = Vec::new();
        draws.iter().for_each(|draw| bytes.extend_from_slice(bytemuck::bytes_of(&draw.vertices)));
        let cursor_at = bytes.len() as u64;
        cursor.iter().for_each(|corners| bytes.extend_from_slice(bytemuck::bytes_of(corners)));
        let size = bytes.len() as u32;
        let (offset, _) = self.vertices.map(gfx, size, size_of::<Vertex>() as u64);
        self.vertices.data(offset, size).copy_from_slice(&bytes);
        self.vertices.commit(&gfx.scheduler, size);
        // Of the two ways to read the images, those that are used.
        let sets = [self.nearest, self.linear].map(|sampler| {
            let used = draws.iter().any(|draw| draw.filtered == (sampler == self.linear));
            used.then(|| {
                let set = self.heap.commit();
                for (index, screen) in (0..).zip(screens) {
                    gfx.updates.image(set, 0, index, screen.view, sampler);
                }
                set
            })
        });

        let draws: Vec<_> = draws
            .into_iter()
            .map(|ScreenDraw { pipeline, info, filtered, opacity, .. }| {
                let pair = self.pipelines[pipeline].expect("only those that are there are chosen");
                let set = sets[usize::from(filtered)].expect("made for the draws that there are");
                (if opacity < 1.0 { pair.blending } else { pair.opaque }, set, info, opacity)
            })
            .collect();
        let pass = if clears.is_some() { canvas.pass_uncleared } else { canvas.pass };
        let (target, extent, window) = (canvas.target.clone(), canvas.extent, canvas.window);
        let (buffer, offset) = (self.vertices.handle(), u64::from(offset));
        let (layout, cursor_pipeline, meter) = (self.layout, self.cursor, self.meter.clone());
        gfx.scheduler.record(move |raw, commands| {
            // It was to get its image of the display here, and there was none to be had: nothing is drawn.
            let Some(framebuffer) = target.get() else { return };
            if window.is_some() {
                meter.begin(commands);
            }
            let clear = vk::ClearValue { color: vk::ClearColorValue { float32: background } };
            let values = [clear];
            let begin = vk::RenderPassBeginInfo::default()
                .render_pass(pass)
                .framebuffer(framebuffer)
                .render_area(extent.into())
                .clear_values(&values);
            let viewport = vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: extent.width as f32,
                height: extent.height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            };
            let graphics = vk::PipelineBindPoint::GRAPHICS;
            // SAFETY: a framebuffer of that size for the pass, pipelines that are compatible with it, and vertices that
            // were written for these draws.
            unsafe {
                raw.cmd_set_viewport(commands, 0, &[viewport]);
                raw.cmd_set_scissor(commands, 0, &[extent.into()]);
                raw.cmd_begin_render_pass(commands, &begin, vk::SubpassContents::INLINE);
                if let Some(parts) = clears.filter(|parts| !parts.is_empty()) {
                    let part = |rect| vk::ClearRect { rect, base_array_layer: 0, layer_count: 1 };
                    let parts: Vec<_> = parts.into_iter().map(part).collect();
                    let fill = vk::ClearAttachment {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        color_attachment: 0,
                        clear_value: clear,
                    };
                    raw.cmd_clear_attachments(commands, &[fill], &parts);
                }
                raw.cmd_bind_vertex_buffers(commands, 0, &[buffer], &[offset]);
                for (index, (pipeline, set, info, opacity)) in draws.iter().enumerate() {
                    raw.cmd_bind_descriptor_sets(commands, graphics, layout, 0, &[*set], &[]);
                    raw.cmd_bind_pipeline(commands, graphics, *pipeline);
                    raw.cmd_set_blend_constants(commands, &[0.0, 0.0, 0.0, *opacity]);
                    raw.cmd_push_constants(commands, layout, BOTH_STAGES, 0, bytemuck::bytes_of(info));
                    raw.cmd_draw(commands, 4, 1, index as u32 * 4, 0);
                }
                if cursor.is_some() {
                    raw.cmd_bind_pipeline(commands, graphics, cursor_pipeline);
                    raw.cmd_bind_vertex_buffers(commands, 0, &[buffer], &[offset + cursor_at]);
                    raw.cmd_draw(commands, 12, 1, 0, 0);
                }
                raw.cmd_end_render_pass(commands);
            }
            if let Some(window) = window {
                meter.end(commands, window);
            }
        });
        gfx.scheduler.mark_dirty(Bound::Pipeline);
        gfx.scheduler.mark_dirty(Bound::DescriptorSets);
    }
}
impl Drop for Painter {
    fn drop(&mut self) {
        self.pipelines.into_iter().flatten().for_each(|pair| self.destroy(pair));
        let raw = &self.device.raw;
        // SAFETY: the GPU is done with all of them.
        unsafe {
            raw.destroy_pipeline(self.cursor, None);
            raw.destroy_pipeline_layout(self.layout, None);
            raw.destroy_pipeline_layout(self.cursor_layout, None);
            raw.destroy_shader_module(self.vertex_shader, None);
            raw.destroy_sampler(self.linear, None);
            raw.destroy_sampler(self.nearest, None);
            raw.destroy_render_pass(self.pass, None);
            raw.destroy_render_pass(self.pass_uncleared, None);
        }
    }
}

/// `naga` takes every index into an array of samplers for one that differs between pixels, which needs an extension that
/// the device is not asked for. Here the index is a push constant. That it is one is not declared either, as by glslang for
/// the shaders of our own: the device has the feature, but `Device` does not turn it on, as in the C++.
fn with_uniform_index(spirv: &[u32]) -> Vec<u32> {
    const EXTENSION: u32 = 10;
    const CAPABILITY: u32 = 17;
    const DECORATE: u32 = 71;
    const NON_UNIFORM: u32 = 5300;
    const SHADER_NON_UNIFORM: u32 = 5301;
    const NON_UNIFORM_INDEX: u32 = 5307;
    let name = b"SPV_EXT_descriptor_indexing\0".as_slice();
    let (header, mut rest) = spirv.split_at(5);
    let mut words = header.to_vec();
    while let [first, ..] = rest {
        let (instruction, after) = rest.split_at((first >> 16) as usize);
        rest = after;
        match (first & 0xFFFF, &instruction[1..]) {
            (CAPABILITY, [SHADER_NON_UNIFORM | NON_UNIFORM_INDEX]) | (DECORATE, [_, NON_UNIFORM]) => {}
            (EXTENSION, text) if bytemuck::cast_slice::<_, u8>(text) == name => {}
            _ => words.extend(instruction),
        }
    }
    words
}

fn built_in(device: &Device, spirv: &[u8]) -> Result<vk::ShaderModule, vk::Result> {
    shader_module(device, &bytemuck::pod_collect_to_vec(spirv))
}

/// A view of the whole of a colour image with one level.
pub(super) fn colour_view(device: &Device, image: vk::Image, format: vk::Format) -> Result<vk::ImageView, vk::Result> {
    let info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(format)
        .subresource_range(COLOUR);
    // SAFETY: an image with this format.
    unsafe { device.raw.create_image_view(&info, None) }
}

/// Like the passes of the windows (`present::picture`): pipelines made with one are used with the other, and passes that
/// differ in their dependencies are not compatible.
fn create_pass(device: &Device, format: vk::Format, load: vk::AttachmentLoadOp) -> Result<vk::RenderPass, vk::Result> {
    let colour = [vk::AttachmentReference { attachment: 0, layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL }];
    let subpass = [vk::SubpassDescription::default()
        .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
        .color_attachments(&colour)];
    let attachment = [vk::AttachmentDescription::default()
        .format(format)
        .samples(vk::SampleCountFlags::TYPE_1)
        .load_op(load)
        .store_op(vk::AttachmentStoreOp::STORE)
        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .final_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)];
    let stage = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
    let dependency = [vk::SubpassDependency::default()
        .src_subpass(vk::SUBPASS_EXTERNAL)
        .src_stage_mask(stage)
        .dst_stage_mask(stage)
        .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE | vk::AccessFlags::COLOR_ATTACHMENT_READ)];
    let info =
        vk::RenderPassCreateInfo::default().attachments(&attachment).subpasses(&subpass).dependencies(&dependency);
    // SAFETY: a valid description.
    unsafe { device.raw.create_render_pass(&info, None) }
}

/// Copies the picture into `buffer`, for the CPU to read once the GPU is done.
pub(super) fn copy_to_host(gfx: &mut Gfx, image: vk::Image, extent: vk::Extent2D, buffer: vk::Buffer) {
    gfx.end_pass();
    gfx.scheduler.record(move |raw, commands| {
        let layout = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
        let drawn = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
            .old_layout(layout)
            .new_layout(layout)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(image)
            .subresource_range(COLOUR);
        let copied = vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::HOST_READ);
        let region = vk::BufferImageCopy::default().image_subresource(COLOUR_LAYER).image_extent(extent.into());
        let (all, transfer) = (vk::PipelineStageFlags::ALL_COMMANDS, vk::PipelineStageFlags::TRANSFER);
        let none = vk::DependencyFlags::empty();
        // SAFETY: the pass has left the image in that layout, and the buffer has room for it.
        unsafe {
            raw.cmd_pipeline_barrier(commands, all, transfer, none, &[], &[], &[drawn]);
            raw.cmd_copy_image_to_buffer(commands, image, layout, buffer, &[region]);
            raw.cmd_pipeline_barrier(commands, transfer, vk::PipelineStageFlags::HOST, none, &[copied], &[], &[]);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shaders_of_the_user_need_no_extension() {
        let text =
            format!("{POST_PROCESSING_HEADER}void main() {{ SetOutput(texture(color_texture, frag_tex_coord)); }}");
        let defines = [("ARRAY_DYNAMIC_INDEX", "")];
        let words = compile_glsl(&text, vk::ShaderStageFlags::FRAGMENT, &defines).unwrap();
        let has = |words: &[u32], instruction: [u32; 2]| words.windows(2).any(|pair| pair == instruction);
        // OpCapability ShaderNonUniform and SampledImageArrayNonUniformIndexing.
        let [non_uniform, non_uniform_index] = [5301, 5307].map(|number| [2 << 16 | 17, number]);
        assert!(has(&words, non_uniform), "naga has changed: with_uniform_index may go");
        let words = with_uniform_index(&words);
        assert!(!has(&words, non_uniform) && !has(&words, non_uniform_index));
        assert!(!bytemuck::cast_slice::<_, u8>(&words).windows(7).any(|text| text == b"SPV_EXT"));
    }
}
