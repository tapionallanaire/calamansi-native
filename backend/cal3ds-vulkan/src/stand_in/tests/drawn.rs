// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-stand-in`: the shaders on the GPU of this computer, against those that are generated for the same draw.
//! Computers without Vulkan pass this.

use super::super::*;
use super::configure::{Random, no_options};
use crate::Gfx;
use crate::device::{Buffer, Features, Image};
use crate::disk_cache::FragmentOptions;
use crate::pipelines::{
    BuildFor, DynamicState, PipelineCache, Rasterization, SetKind, StaticPipelineState, VertexAttribute, VertexBinding,
    compile_glsl,
};
use crate::render_pass::{PassBegin, PassKey};
use crate::scheduler::tests::{assert_no_misuse, device};
use cal3ds_api::Settings;
use cal3ds_pica::fs_config::FsConfig;
use cal3ds_pica::regs::*;
use cal3ds_pica::shader_gen::VsUniforms;
use cal3ds_pica::{fs_spirv, glsl};
use cal3ds_video::surface::PixelFormat;
use std::path::PathBuf;

const SIDE: u32 = 16;
const PIXELS: usize = (SIDE * SIDE) as usize;
const FRAGMENT: vk::ShaderStageFlags = vk::ShaderStageFlags::FRAGMENT;
const COLOR: vk::ImageAspectFlags = vk::ImageAspectFlags::COLOR;
// Places in the buffer.
const VERTICES: usize = 0;
const VS_UNIFORMS: usize = 0x1000;
const FS_UNIFORMS: usize = 0x2000;
const TABLES: usize = 0x4000;
const TABLES_SIZE: usize = 0x4_0000;
const TEXELS: usize = TABLES + TABLES_SIZE;
const PICTURES: usize = TEXELS + 0x1_0000;
const SIZE: usize = PICTURES + 0x4000;

/// A folder of a test, gone at its end.
struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("cal3ds-stand-in-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What one fragment shader made of a draw.
#[derive(PartialEq)]
struct Picture {
    colour: Vec<[u8; 4]>,
    depth: Vec<f32>,
    shadow: Vec<u32>,
}
/// Draws a rectangle with everything a fragment shader can read. The fields go in this order.
struct Bench {
    pipelines: PipelineCache,
    stand_in: StandIn,
    /// Colour, depth, target of shadow rendering, texture, cube, shadow map.
    images: Vec<(Image, vk::ImageView)>,
    /// Linear and nearest.
    samplers: [vk::Sampler; 2],
    texels: [vk::BufferView; 2],
    buffer: Buffer,
    device: Arc<Device>,
    gfx: Gfx,
    _folder: Folder,
}
impl Bench {
    fn new(name: &str, change: impl FnOnce(&mut Features), fast: bool) -> Option<Self> {
        let mut device = device()?;
        change(&mut Arc::get_mut(&mut device).expect("nobody else has it").features);
        let folder = Folder::new(name);
        let mut gfx = Gfx::new(&device);
        let dirs = Arc::new(UserDirs::new(folder.0.clone()));
        let settings = Arc::new(Settings { use_disk_shader_cache: false, ..Default::default() });
        let pipelines = PipelineCache::new(&mut gfx, dirs.clone(), &settings, 1);
        let stand_in = StandIn::with_builds(pipelines.builds(), &dirs, fast);

        use vk::BufferUsageFlags as Use;
        let info = vk::BufferCreateInfo::default().size(SIZE as u64).usage(
            Use::VERTEX_BUFFER
                | Use::UNIFORM_BUFFER
                | Use::UNIFORM_TEXEL_BUFFER
                | Use::TRANSFER_SRC
                | Use::TRANSFER_DST,
        );
        let mut buffer = device.create_buffer(&info, true).unwrap();
        fill(buffer.memory.as_mut().unwrap().mapped_slice_mut().unwrap());
        let texels = [vk::Format::R32G32_SFLOAT, vk::Format::R32G32B32A32_SFLOAT].map(|format| {
            let info = vk::BufferViewCreateInfo::default()
                .buffer(buffer.handle)
                .format(format)
                .offset(TABLES as u64)
                .range(TABLES_SIZE as u64);
            // SAFETY: destroyed with the bench, like all below.
            unsafe { device.raw.create_buffer_view(&info, None).unwrap() }
        });
        let samplers = [vk::Filter::LINEAR, vk::Filter::NEAREST].map(|filter| {
            let info = vk::SamplerCreateInfo::default()
                .mag_filter(filter)
                .min_filter(filter)
                .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                .max_lod(if filter == vk::Filter::LINEAR { 4.0 } else { 0.0 });
            // SAFETY: as above.
            unsafe { device.raw.create_sampler(&info, None).unwrap() }
        });
        use vk::ImageUsageFlags as Usage;
        let colour = device.format(PixelFormat::Rgba8).native;
        let depth = device.format(PixelFormat::D24S8).native;
        let targets = Usage::COLOR_ATTACHMENT | Usage::INPUT_ATTACHMENT;
        let images = [
            (colour, targets, 1, 1),
            (depth, Usage::DEPTH_STENCIL_ATTACHMENT, 1, 1),
            (vk::Format::R32_UINT, Usage::STORAGE, 1, 1),
            (vk::Format::R8G8B8A8_UNORM, Usage::SAMPLED, 5, 1),
            (vk::Format::R8G8B8A8_UNORM, Usage::SAMPLED, 1, 6),
            (vk::Format::R32_UINT, Usage::SAMPLED, 1, 1),
        ];
        let images = images.map(|image| new_image(&device, &mut gfx, buffer.handle, image)).into();
        Some(Self { pipelines, stand_in, images, samplers, texels, buffer, device, gfx, _folder: folder })
    }
    fn write(&mut self, at: usize, bytes: &[u8]) {
        self.buffer.memory.as_mut().unwrap().mapped_slice_mut().unwrap()[at..][..bytes.len()].copy_from_slice(bytes);
    }
    /// Clears the targets, draws all of them and reads them. With the colour the shader comes to, and nothing blended.
    fn draw(&mut self, shader: &Shader, config: &FsConfig, unit0: TextureType) -> Picture {
        let own_pixel = config.texture.own_pixel() != 0;
        let mut state = state_with(shader.hash);
        state.colour_input = own_pixel.into();
        state.color_write_mask =
            if config.framebuffer.shadow_rendering() || config.framebuffer.color_unused() { 0 } else { 0xF };
        let pass = PassKey { colour_input: own_pixel, ..PassKey::new(PixelFormat::Rgba8, PixelFormat::D24S8, 1) };
        let pipeline = self.pipelines.find(&mut self.gfx, &state, &pass, BuildFor::WaitingDraw).unwrap();
        let handles: Vec<_> = self.images.iter().map(|image| image.0.handle).collect();
        let views: Vec<_> = self.images.iter().map(|image| image.1).collect();

        let set = self.pipelines.acquire_set(SetKind::Buffer);
        let updates = &mut self.gfx.updates;
        for (binding, at) in [VS_UNIFORMS, VS_UNIFORMS, FS_UNIFORMS].into_iter().enumerate() {
            let range =
                at as u64..at as u64 + if at == FS_UNIFORMS { size_of::<StandInUniforms>() as u64 } else { 0x800 };
            let kind = vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC;
            updates.buffer(set, binding as u32, self.buffer.handle, range, kind);
        }
        let [rg, rgba] = self.texels;
        for (binding, view) in (3..).zip([rg, rg, rgba]) {
            updates.texel_buffer(set, binding, view);
        }
        let set = self.pipelines.acquire_set(SetKind::Texture);
        let [linear, nearest] = self.samplers;
        let first = match unit0 {
            TextureType::SHADOW_2D => (views[5], nearest),
            TextureType::TEXTURE_CUBE => (views[4], linear),
            _ => (views[3], linear),
        };
        for (binding, (view, sampler)) in
            (0..).zip([first, (views[3], linear), (views[3], linear), (views[3], nearest)])
        {
            updates.image(set, binding, 0, view, sampler);
        }
        let set = self.pipelines.acquire_set(SetKind::Utility);
        updates.storage_image(set, 0, views[2]);
        updates.image(set, 1, 0, views[3], linear);
        updates.input_attachment(set, 2, views[0]);

        let (buffer, clear) = (self.buffer.handle, handles.clone());
        self.gfx.scheduler.record(move |device, commands| {
            let general = vk::ImageLayout::GENERAL;
            let far = vk::ClearDepthStencilValue { depth: 1.0, stencil: 0 };
            let colour = vk::ClearColorValue { float32: [0.2, 0.4, 0.6, 0.8] };
            let shadow = vk::ClearColorValue { uint32: [u32::MAX; 4] };
            let depth = vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL;
            // SAFETY: the images live as long as the bench.
            unsafe {
                device.cmd_clear_color_image(commands, clear[0], general, &colour, &[all_of(COLOR)]);
                device.cmd_clear_color_image(commands, clear[2], general, &shadow, &[all_of(COLOR)]);
                device.cmd_clear_depth_stencil_image(commands, clear[1], general, &far, &[all_of(depth)]);
            }
            everything_waits(device, commands);
        });
        let raw_pass = self.gfx.passes.get(&pass);
        let info = vk::FramebufferCreateInfo::default()
            .render_pass(raw_pass)
            .attachments(&views[..2])
            .width(SIDE)
            .height(SIDE)
            .layers(1);
        // SAFETY: destroyed below, when the GPU is done.
        let framebuffer = unsafe { self.device.raw.create_framebuffer(&info, None).unwrap() };
        let area = vk::Rect2D::default().extent(vk::Extent2D { width: SIDE, height: SIDE });
        self.gfx.begin_raw_pass(&PassBegin {
            framebuffer,
            pass: raw_pass,
            area,
            clears: Default::default(),
            clear_count: 0,
        });
        let dynamic = DynamicState {
            viewport: [0.0, 0.0, SIDE as f32, SIDE as f32],
            scissor: [0, 0, SIDE as i32, SIDE as i32],
            ..Default::default()
        };
        self.gfx.bind_draw(&pipeline, &dynamic, &self.pipelines.bindings, 4);
        self.gfx.scheduler.record(move |device, commands| {
            // SAFETY: the buffer has the four vertices.
            unsafe {
                device.cmd_bind_vertex_buffers(commands, 0, &[buffer], &[VERTICES as u64]);
                device.cmd_draw(commands, 4, 1, 0, 0);
            }
        });
        self.gfx.end_pass();
        self.gfx.scheduler.record(move |device, commands| {
            everything_waits(device, commands);
            for (n, aspect) in [COLOR, vk::ImageAspectFlags::DEPTH, COLOR].into_iter().enumerate() {
                let region = region(PICTURES + n * 4 * PIXELS, aspect, 0, 0);
                let from = handles[n];
                // SAFETY: as above.
                unsafe {
                    device.cmd_copy_image_to_buffer(commands, from, vk::ImageLayout::GENERAL, buffer, &[region]);
                }
            }
            everything_waits(device, commands);
        });
        self.gfx.finish();
        // SAFETY: the GPU is done.
        unsafe { self.device.raw.destroy_framebuffer(framebuffer, None) };
        let mapped = &self.buffer.memory.as_ref().unwrap().mapped_slice().unwrap()[PICTURES..];
        let words = |n: usize| -> Vec<u32> { pod_collect_to_vec(&mapped[n * 4 * PIXELS..][..4 * PIXELS]) };
        let is_float = self.device.format(PixelFormat::D24S8).native == vk::Format::D32_SFLOAT_S8_UINT;
        let depth = |raw: u32| if is_float { f32::from_bits(raw) } else { (raw & 0xFF_FFFF) as f32 / 0xFF_FFFF as f32 };
        Picture {
            colour: words(0).into_iter().map(u32::to_le_bytes).collect(),
            depth: words(1).into_iter().map(depth).collect(),
            shadow: words(2),
        }
    }
}
impl Drop for Bench {
    fn drop(&mut self) {
        self.gfx.finish();
        // SAFETY: the GPU is done.
        unsafe {
            self.texels.iter().for_each(|view| self.device.raw.destroy_buffer_view(*view, None));
            self.samplers.iter().for_each(|sampler| self.device.raw.destroy_sampler(*sampler, None));
            for (image, view) in self.images.drain(..) {
                self.device.raw.destroy_image_view(view, None);
                self.device.destroy_image(image);
            }
        }
        self.device.destroy_buffer(std::mem::take(&mut self.buffer));
    }
}
fn everything_waits(device: &ash::Device, commands: vk::CommandBuffer) {
    let all = vk::PipelineStageFlags::ALL_COMMANDS;
    let barrier = vk::MemoryBarrier::default()
        .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
        .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE);
    // SAFETY: the commands are being recorded, outside a pass.
    unsafe { device.cmd_pipeline_barrier(commands, all, all, Default::default(), &[barrier], &[], &[]) };
}
fn all_of(aspect_mask: vk::ImageAspectFlags) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask,
        level_count: vk::REMAINING_MIP_LEVELS,
        layer_count: vk::REMAINING_ARRAY_LAYERS,
        ..Default::default()
    }
}
fn region(offset: usize, aspect: vk::ImageAspectFlags, mip_level: u32, layer: u32) -> vk::BufferImageCopy {
    let layers = vk::ImageSubresourceLayers { aspect_mask: aspect, mip_level, base_array_layer: layer, layer_count: 1 };
    let side = SIDE >> mip_level;
    vk::BufferImageCopy::default().buffer_offset(offset as u64).image_subresource(layers).image_extent(vk::Extent3D {
        width: side,
        height: side,
        depth: 1,
    })
}
/// In the layout `GENERAL`, a texture with what is at `TEXELS`.
fn new_image(
    device: &Device,
    gfx: &mut Gfx,
    texels: vk::Buffer,
    (format, usage, levels, layers): (vk::Format, vk::ImageUsageFlags, u32, u32),
) -> (Image, vk::ImageView) {
    let is_cube = layers == 6;
    let info = vk::ImageCreateInfo::default()
        .flags(if is_cube { vk::ImageCreateFlags::CUBE_COMPATIBLE } else { Default::default() })
        .image_type(vk::ImageType::TYPE_2D)
        .format(format)
        .extent(vk::Extent3D { width: SIDE, height: SIDE, depth: 1 })
        .mip_levels(levels)
        .array_layers(layers)
        .samples(vk::SampleCountFlags::TYPE_1)
        .usage(usage | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST);
    let image = device.create_image(&info).unwrap();
    let aspect = match usage.contains(vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT) {
        true => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        false => COLOR,
    };
    let view = vk::ImageViewCreateInfo::default()
        .image(image.handle)
        .view_type(if is_cube { vk::ImageViewType::CUBE } else { vk::ImageViewType::TYPE_2D })
        .format(format)
        .subresource_range(all_of(aspect));
    // SAFETY: destroyed with the bench.
    let view = unsafe { device.raw.create_image_view(&view, None).unwrap() };
    let handle = image.handle;
    gfx.scheduler.record(move |device, commands| {
        let barrier = vk::ImageMemoryBarrier::default()
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .new_layout(vk::ImageLayout::GENERAL)
            .image(handle)
            .subresource_range(all_of(aspect));
        let (top, transfer) = (vk::PipelineStageFlags::TOP_OF_PIPE, vk::PipelineStageFlags::TRANSFER);
        // SAFETY: the image and the buffer live as long as the bench.
        unsafe { device.cmd_pipeline_barrier(commands, top, transfer, Default::default(), &[], &[], &[barrier]) };
        if usage.contains(vk::ImageUsageFlags::SAMPLED) {
            let regions: Vec<_> = (0..layers)
                .flat_map(|layer| (0..levels).map(move |level| (layer, level)))
                .map(|(layer, level)| region(TEXELS + (layer * 0x400 + level * 0x1000) as usize, COLOR, level, layer))
                .collect();
            // SAFETY: as above.
            unsafe {
                device.cmd_copy_buffer_to_image(commands, texels, handle, vk::ImageLayout::GENERAL, &regions);
            }
        }
        everything_waits(device, commands);
    });
    (image, view)
}
fn state_with(fragment: u64) -> StaticPipelineState {
    let mut state = StaticPipelineState {
        shaders: [0, 0, fragment],
        attachments: [PixelFormat::Rgba8 as u32, PixelFormat::D24S8 as u32],
        logic_op: LogicOp::COPY.0,
        samples: 1,
        ..Zeroable::zeroed()
    };
    let mut raster = Rasterization(0);
    raster.set_topology(1);
    state.rasterization = raster.0;
    // Depth is always written.
    let mut depth = crate::pipelines::DepthStencil(0);
    depth.set_depth_test(1);
    depth.set_depth_write(1);
    depth.set_depth_compare(CompareFunc::ALWAYS.0);
    state.depth_stencil = depth.0;
    let mut binding = VertexBinding(0);
    binding.set_byte_count(88);
    (state.vertex.bindings[0], state.vertex.binding_count) = (binding.0, 1);
    let mut offset = 0;
    // Position, colour, three coordinates, the divisor of the first, quaternion, view.
    for (location, size) in [4, 4, 2, 2, 2, 1, 4, 3].into_iter().enumerate() {
        let mut attribute = VertexAttribute(0);
        attribute.set_location(location as u32);
        attribute.set_kind(3);
        attribute.set_size(size);
        attribute.set_offset(offset);
        state.vertex.attributes[location] = attribute.0;
        offset += size * 4;
    }
    state.vertex.attribute_count = 8;
    state
}
/// Tables and textures. They are smooth, so that what differs in the last bit of a coordinate stays small.
fn fill(buffer: &mut [u8]) {
    let wave = |n: usize, times: f32, phase: usize| (n as f32 * times + phase as f32).sin() * 0.5 + 0.5;
    buffer.fill(0);
    // Tables of 256 entries for each unit of four floats, all with the difference to the next.
    let floats: &mut [f32] = bytemuck::cast_slice_mut(&mut buffer[TABLES..][..TABLES_SIZE]);
    let entry = |n: usize| wave(n % 256, 0.02, n / 256);
    for (n, pair) in floats.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        *pair = [entry(n), entry(n + 1) - entry(n)];
    }
    let texels = &mut buffer[TEXELS..PICTURES];
    for (n, texel) in texels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (n % 16, n / 16 % 16);
        *texel = [0, 1, 2, 3].map(|c| (wave(x, 0.2, c + n / 256) * wave(y, 0.15, 2 * c) * 255.0) as u8);
    }
}

/// A draw with all that a fragment shader can do, and what is in its uniforms.
struct Draw {
    config: FsConfig,
    options: FragmentOptions,
    unit0: TextureType,
    vertices: [[f32; 22]; 4],
    uniforms: FsUniforms,
}
fn unit(random: &mut Random) -> f32 {
    random.below(1025) as f32 / 1024.0
}
fn between(random: &mut Random, from: f32, to: f32) -> f32 {
    from + (to - from) * unit(random)
}
fn random_draw(seed: u64, profile: &cal3ds_pica::shader_gen::Profile) -> Draw {
    let random = &mut Random(seed);
    let mut regs = RegsInternal::default();
    regs.words_mut()[0x40..0x200].fill_with(|| random.next());
    let merger = regs.framebuffer.output_merger_mut();
    merger.alpha_test_mut().set_enable(random.chance(4));
    merger.alpha_test_mut().set_func(CompareFunc(1 + random.below(7)));
    merger.set_fragment_operation_mode(FragmentOperationMode(random.pick(&[0, 0, 0, 0, 0, 3])));
    merger.set_logic_op(LogicOp(random.pick(&[0, 3, 3, 3, 4, 5])));
    merger.set_alphablend_enable(random.chance(3));
    let blending = merger.alpha_blending_mut();
    blending.set_blend_equation_rgb(BlendEquation(random.pick(&[0, 1, 3, 4])));
    blending.set_blend_equation_a(BlendEquation(random.pick(&[0, 3, 4])));
    blending.set_factor_source_rgb(BlendFactor(random.below(14)));
    blending.set_factor_dest_rgb(BlendFactor(random.below(14)));
    blending.set_factor_source_a(BlendFactor(random.below(14)));
    blending.set_factor_dest_a(BlendFactor(random.below(14)));
    regs.rasterizer.scissor_test_mut().set_mode(ScissorMode(random.pick(&[0, 0, 1, 3])));

    let texturing = &mut regs.texturing;
    let unit0 = TextureType(random.pick(&[0, 0, 0, 0, 1, 2, 3, 5]));
    texturing.texture0_mut().set_texture_type(unit0);
    // Gas is not in the SPIR-V that is generated.
    texturing.set_fog_mode(FogMode(random.pick(&[0, 0, 5])));
    texturing.proctex_lut_mut().set_filter(ProcTexFilter(random.below(6)));
    let proctex = texturing.proctex_mut();
    proctex.set_u_clamp(ProcTexClamp(random.below(5)));
    proctex.set_v_clamp(ProcTexClamp(random.below(5)));
    proctex.set_color_combiner(ProcTexCombiner(random.below(10)));
    proctex.set_alpha_combiner(ProcTexCombiner(random.below(10)));
    proctex.set_u_shift(ProcTexShift(random.below(3)));
    proctex.set_v_shift(ProcTexShift(random.below(3)));
    texturing.proctex_lut_mut().set_width(random.pick(&[16, 64, 128]));
    texturing.proctex_lut_mut().set_lod_min(random.below(3));
    texturing.proctex_lut_mut().set_lod_max(2 + random.below(5));
    let with_proctex = random.chance(3);
    texturing.main_config_mut().set_texture3_enable(with_proctex);
    texturing.main_config_mut().set_texture3_coordinates(random.below(3));
    let used = random.below(7) as usize;
    let sources: &[u32] =
        if with_proctex { &[0, 1, 2, 3, 4, 5, 6, 6, 13, 14, 15] } else { &[0, 1, 2, 3, 4, 5, 13, 14, 15] };
    for index in 0..6 {
        let at = 0xC0 + [0, 8, 0x10, 0x18, 0x30, 0x38][index];
        let mut stage = [0x000F_000F, 0, 0, random.next(), 0];
        if index < used {
            let mut nibbles = |of: &[u32]| (0..3).fold(0, |word, n| word | random.pick(of) << (4 * n));
            stage[0] = nibbles(sources) | nibbles(sources) << 16;
            stage[1] = nibbles(&[0, 1, 2, 3, 4, 5, 8, 9, 12, 13]) | (nibbles(&[0, 1, 2, 3, 4, 5, 6, 7]) << 12);
            stage[2] = random.below(10) | random.pick(&[0, 1, 2, 3, 4, 5, 8, 9]) << 16;
            stage[4] = random.pick(&[0, 0, 1, 2]) | random.pick(&[0, 0, 1]) << 16;
        }
        regs.words_mut()[at..at + 5].copy_from_slice(&stage);
    }

    let lighting = &mut regs.lighting;
    lighting.set_disable(random.chance(2));
    lighting.config0_mut().set_config(LightingConfig(random.pick(&[0, 1, 2, 3, 4, 5, 6, 8])));
    lighting.set_max_light_index(random.below(4));
    let inputs = lighting.lut_input_mut();
    for set in [LutInput::set_d0, LutInput::set_d1, LutInput::set_sp, LutInput::set_fr] {
        set(inputs, LightingLutInput(random.below(6)));
    }
    for set in [LutInput::set_rb, LutInput::set_rg, LutInput::set_rr] {
        set(inputs, LightingLutInput(random.below(6)));
    }
    // The generated shaders look tables up by whether the light in the slot with the number of the light is two-sided, the
    // stand-in by whether the light itself is. That is so in the C++. So either each light is in its own slot, or none is
    // two-sided.
    let in_order = random.chance(2);
    for light in lighting.light_mut() {
        if !in_order {
            light.config_mut().set_two_sided_diffuse(false);
        }
        for color in &mut bytemuck::cast_mut::<_, [u32; 16]>(light)[..4] {
            if random.chance(3) {
                *color &= 0xF000_0000;
            }
        }
    }

    if in_order {
        regs.words_mut()[0x1D9] = 0x7654_3210;
    }

    let mut options = no_options();
    options.custom_normal = random.chance(8);
    // Nobody asks for a unit that is off.
    options.own_pixel = random.pick(&[0, 0, 0, 0, 0, 1, 2, 4]) & if unit0 == TextureType::DISABLED { 6 } else { 7 };
    let mut config = FsConfig::new(&regs);
    if random.chance(2) {
        config.lighting.fold_flat_tables(random.next() & random.next(), random.next() & random.next());
    }
    config.framebuffer.set_depth_from_viewport(random.chance(2));
    config.texture.set_hardware_lod(random.chance(2));
    config.texture.set_rows_from_top(random.below(8));
    if random.chance(16) {
        config.keep_depth_only();
    } else {
        config.texture.set_own_pixel(options.own_pixel);
    }
    config.apply_profile(profile);

    let mut spread = |from, to| between(random, from, to);
    let vertices = [[-1.0, -1.0], [1.0, -1.0], [-1.0, 1.0], [1.0, 1.0]].map(|[x, y]| {
        // Perspective, a little.
        let w = spread(1.0, 1.3);
        let mut vertex = [0.0; 22];
        vertex[..4].copy_from_slice(&[x * w, y * w, -spread(0.2, 0.8) * w, w]);
        vertex[4..8].fill_with(|| spread(0.0, 1.0));
        vertex[8..14].fill_with(|| spread(-0.6, 1.6));
        vertex[14] = spread(0.8, 1.4);
        // All in one half, or it depends on the signs how they are put together.
        vertex[15..19].fill_with(|| spread(0.1, 0.9));
        vertex[19..].fill_with(|| spread(-1.0, 1.0));
        vertex
    });

    let mut uniforms = FsUniforms::zeroed();
    uniforms.framebuffer_scale = 1;
    uniforms.alphatest_ref = 100;
    (uniforms.depth_scale, uniforms.depth_offset) = (-1.0, spread(0.0, 0.1));
    (uniforms.shadow_bias_constant, uniforms.shadow_bias_linear) = (spread(0.0, 0.1), spread(0.0, 0.1));
    uniforms.scissor = [2, 3, 13, 14];
    uniforms.lighting_lut_offset = std::array::from_fn(|n| std::array::from_fn(|m| (n * 4 + m) as i32 * 256));
    uniforms.fog_lut_offset = 25 * 256;
    uniforms.proctex_noise_lut_offset = 26 * 256;
    uniforms.proctex_color_map_offset = 27 * 256;
    uniforms.proctex_alpha_map_offset = 28 * 256;
    uniforms.proctex_lut_offset = 30 * 128;
    uniforms.proctex_diff_lut_offset = 32 * 128;
    uniforms.proctex_bias = spread(0.0, 1.0);
    uniforms.fog_color = std::array::from_fn(|_| spread(0.0, 1.0));
    uniforms.proctex_noise_f = [spread(0.1, 2.0), spread(0.1, 2.0)];
    uniforms.proctex_noise_a = [spread(0.0, 0.3), spread(0.0, 0.3)];
    uniforms.proctex_noise_p = [spread(0.0, 1.0), spread(0.0, 1.0)];
    uniforms.global_ambient = std::array::from_fn(|_| spread(0.0, 0.3));
    for light in &mut uniforms.lights {
        for colour in [&mut light.specular0, &mut light.specular1, &mut light.diffuse, &mut light.ambient] {
            colour.fill_with(|| spread(0.0, 0.7));
        }
        let to: [f32; 3] = std::array::from_fn(|_| spread(-1.0, 1.0));
        let length = to.iter().map(|value| value * value).sum::<f32>().sqrt();
        light.position = [to[0] / length, to[1] / length, to[2] / length, length];
        light.spot_direction = std::array::from_fn(|_| spread(-1.0, 1.0));
        (light.distance_bias, light.distance_scale) = (spread(0.0, 0.3), spread(0.0, 0.5));
    }
    // Black where the configuration says so: the generated shader leaves those terms out.
    for slot in 0..config.lighting.src_num() as usize {
        let light = config.lighting.light(slot);
        let to = &mut uniforms.lights[light.num() as usize];
        for (is_zero, colour) in [
            (light.specular_0_zero(), &mut to.specular0),
            (light.specular_1_zero(), &mut to.specular1),
            (light.diffuse_zero(), &mut to.diffuse),
            (light.ambient_zero(), &mut to.ambient),
        ] {
            if is_zero {
                *colour = [0.0; 4];
            }
        }
    }
    for colour in uniforms.const_color.iter_mut().chain(&mut uniforms.border_color) {
        colour.fill_with(|| spread(0.0, 1.0));
    }
    uniforms.combiner_buffer_color = std::array::from_fn(|_| spread(0.0, 1.0));
    uniforms.blend_color = std::array::from_fn(|_| spread(0.0, 1.0));
    uniforms.lod_bias = std::array::from_fn(|_| spread(-0.5, 1.0));
    uniforms.texture_size = [[SIDE as f32, SIDE as f32, 1.0 / SIDE as f32, 1.0 / SIDE as f32]; 3];
    Draw { config, options, unit0, vertices, uniforms }
}

/// The pixels that differ by more than what rounding explains: one step of a colour, in a stage that multiplies by four.
/// Several such stages one after the other, and edges like that of the alpha test, make more of it at single pixels.
fn pixels_that_differ(a: &Picture, b: &Picture) -> Vec<usize> {
    let colour = |n: usize| (0..4).any(|c| a.colour[n][c].abs_diff(b.colour[n][c]) > 4);
    let depth = |n: usize| (a.depth[n] - b.depth[n]).abs() > 1e-5;
    // Depth in the upper 24 bits, intensity in the lower 8.
    let shadow = |n: usize| {
        (a.shadow[n] >> 8).abs_diff(b.shadow[n] >> 8) > 16 || { (a.shadow[n] & 0xFF).abs_diff(b.shadow[n] & 0xFF) > 16 }
    };
    (0..PIXELS).filter(|n| colour(*n) || depth(*n) || shadow(*n)).collect()
}
fn compare(name: &str, change: impl FnOnce(&mut Features), seeds: std::ops::Range<u64>) {
    let Some(mut bench) = Bench::new(name, change, false) else { return };
    let mut uniforms = VsUniforms::zeroed();
    (0..4).for_each(|n| uniforms.free_camera[n][n] = 1.0);
    (uniforms.depth_scale, uniforms.depth_offset) = (-1.0, 0.0);
    bench.write(VS_UNIFORMS, bytes_of(&uniforms));
    let mut drawn = [0; VARIANTS as usize];
    let mut wrong = Vec::new();
    for seed in seeds.clone() {
        let mut profile = bench.pipelines.builds().profile();
        (profile.blend_minmax_factor, profile.logic_op, profile.custom_border_color) = (false, false, seed % 2 == 0);
        let draw = random_draw(seed, &profile);
        let Draw { config, options, unit0, .. } = &draw;
        let Ok((numbers, variant)) = configure(config, options, unit0.0, 0) else { continue };
        let own = if options.custom_normal || config.needs_glsl() {
            compile_glsl(&glsl::fragment(config, options.custom_normal, &profile), FRAGMENT, &[]).unwrap()
        } else {
            fs_spirv::fragment(config, &profile, false, true)
        };
        let own = bench.pipelines.shader(seed + 1, FRAGMENT, own);
        bench.write(VERTICES, bytes_of(&draw.vertices));
        bench.write(FS_UNIFORMS, bytes_of(&StandInUniforms { fs: draw.uniforms, config: numbers }));
        let mut theirs = bench.draw(&own, config, *unit0);
        if config.framebuffer.logic_op() == LogicOp::COPY_INVERTED && !config.framebuffer.shadow_rendering() {
            // The generated shaders do not know it. Where nothing was drawn the depth is that of the clear.
            let drawn = theirs.colour.iter_mut().zip(&theirs.depth).filter(|(_, depth)| **depth != 1.0);
            drawn.for_each(|(colour, _)| *colour = colour.map(|value| !value));
        }
        let ours = bench.draw(&bench.stand_in.shader(variant), config, *unit0);
        drawn[variant as usize] += 1;
        let differ = pixels_that_differ(&theirs, &ours);
        if differ.len() > PIXELS / 20 {
            let (at, differ) = (differ[0], differ.len());
            eprintln!(
                "{name} {seed}: variant {variant}, {differ} pixels, at {at} {:?} {:?}, depth {} {}, shadow {:X} {:X}",
                theirs.colour[at],
                ours.colour[at],
                theirs.depth[at],
                ours.depth[at],
                theirs.shadow[at],
                ours.shadow[at]
            );
            wrong.push(seed);
        }
    }
    eprintln!("{name}: {drawn:?}");
    drop(bench);
    assert_no_misuse();
    assert!(wrong.is_empty(), "{name}: {wrong:?} of {seeds:?}");
    assert!(drawn.iter().all(|count| *count != 0), "{name}: a variant was not drawn: {drawn:?}");
}

#[test]
fn it_draws_what_the_generated_shader_draws() {
    compare("as it is", |_| {}, 0..600);
}
#[test]
fn it_draws_the_same_with_quaternions() {
    compare("quaternions", |features| features.fragment_shader_barycentric = false, 600..1200);
}
#[test]
fn it_draws_the_same_with_tangents() {
    let change = |features: &mut Features| {
        (features.fragment_shader_barycentric, features.geometry_shader) = (false, false);
    };
    compare("tangents", change, 1200..1800);
}

/// A draw of one colour, in every way there is a shader for it.
#[test]
fn all_that_can_shade_coarsely_give_the_colour() {
    for fast in [false, true] {
        let Some(mut bench) = Bench::new("coarse", |_| {}, fast) else { return };
        let coarsest = bench.device.features.shading_rate_log2.min(2);
        assert_eq!(bench.stand_in.shaders.len() as u32, VARIANTS + coarsest * variant::COARSE);
        let mut uniforms = VsUniforms::zeroed();
        (0..4).for_each(|n| uniforms.free_camera[n][n] = 1.0);
        bench.write(VS_UNIFORMS, bytes_of(&uniforms));
        let profile = bench.pipelines.builds().profile();
        bench.write(VERTICES, bytes_of(&random_draw(1, &profile).vertices));

        let mut regs = RegsInternal::default();
        regs.lighting.set_disable(true);
        for at in [0xC0, 0xC8, 0xD0, 0xD8, 0xF0, 0xF8] {
            regs.words_mut()[at] = 0x000F_000F;
        }
        regs.words_mut()[0xC0] = 0x000E_000E;
        let mut config = FsConfig::new(&regs);
        config.framebuffer.set_depth_from_viewport(true);
        let mut fs = FsUniforms::zeroed();
        fs.const_color[0] = [1.0, 0.4, 0.2, 0.6];
        let shaders = bench.stand_in.shaders.clone();
        for (n, shader) in shaders.iter().enumerate() {
            let number = (shader.hash - STAND_IN_SHADER) as u32;
            let (number, rate) = (number % STAND_IN_STRIDE as u32, number / STAND_IN_STRIDE as u32);
            if number >= variant::COARSE {
                continue;
            }
            assert_eq!(n as u32, if rate == 0 { number } else { VARIANTS + (rate - 1) * variant::COARSE + number });
            let kind = [TextureType::TEXTURE_2D, TextureType::SHADOW_2D, TextureType::TEXTURE_CUBE][match number {
                0..12 => number % 6 / 2,
                12..15 => number - 12,
                _ => 0,
            }
                as usize];
            let (numbers, _) = configure(&config, &no_options(), kind.0, rate).unwrap();
            assert_eq!(numbers.stage_count[1], rate as i32);
            bench.write(FS_UNIFORMS, bytes_of(&StandInUniforms { fs, config: numbers }));
            let picture = bench.draw(shader, &config, kind);
            assert!(picture.colour.iter().all(|pixel| *pixel == [255, 102, 51, 153]), "{number} at {rate}, {fast}");
        }
        drop(bench);
        assert_no_misuse();
    }
}

fn put_a_pipeline_into(device: &Device, cache: vk::PipelineCache) {
    let source = "layout(local_size_x = 1) in; void main() {}";
    let spirv = compile_glsl(source, vk::ShaderStageFlags::COMPUTE, &[]).unwrap();
    let module = crate::pipelines::shader_module(device, &spirv).unwrap();
    // SAFETY: nothing uses them when they are destroyed.
    unsafe {
        let layout = device.raw.create_pipeline_layout(&Default::default(), None).unwrap();
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(module)
            .name(c"main");
        let info = vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout);
        let pipelines = device.raw.create_compute_pipelines(cache, &[info], None).unwrap();
        device.raw.destroy_pipeline(pipelines[0], None);
        device.raw.destroy_pipeline_layout(layout, None);
        device.raw.destroy_shader_module(module, None);
    }
}
#[test]
fn what_the_driver_made_is_kept() {
    let Some(mut bench) = Bench::new("kept", |_| {}, false) else { return };
    let driver = bench.stand_in.driver.clone();
    assert!(!driver.path.exists());
    let empty = driver.stored.load(Relaxed);
    if bench.device.features.pipeline_library {
        let profile = bench.pipelines.builds().profile();
        let known = |draw: Draw| Some((configure(&draw.config, &draw.options, draw.unit0.0, 0).ok()?.1, draw));
        let (variant, draw) = (0..).find_map(|seed| known(random_draw(seed, &profile))).unwrap();
        bench.draw(&bench.stand_in.shader(variant), &draw.config, draw.unit0);
    } else {
        // Pipelines in one piece go into the cache of the title, so this one gets something else.
        put_a_pipeline_into(&bench.device, driver.cache);
    }
    // Not before the 512th frame.
    (0..511).for_each(|_| bench.stand_in.end_frame());
    bench.stand_in.worker.wait_idle();
    assert!(!driver.path.exists());
    bench.stand_in.end_frame();
    bench.stand_in.worker.wait_idle();
    let stored = driver.stored.load(Relaxed);
    assert!(stored > empty, "the pipeline was not built with this cache");
    let file = std::fs::read(&driver.path).unwrap();
    assert_eq!(file.len(), stored);
    assert!(is_of_driver(&file, &bench.device) && !is_of_driver(&file[..31], &bench.device));

    // The next start has it, unless it is of another driver.
    let dirs = UserDirs::new(bench._folder.0.clone());
    let load = || DriverData::load(&bench.device, &dirs, Pack::of(&bench.device, false)).stored.load(Relaxed);
    assert_eq!(load(), stored);
    for at in [8, 12, 31] {
        let mut other = file.clone();
        other[at] ^= 1;
        assert!(!is_of_driver(&other, &bench.device));
        std::fs::write(&driver.path, &other).unwrap();
        assert_eq!(load(), empty);
    }
    let fast = DriverData::load(&bench.device, &dirs, Pack::of(&bench.device, true));
    assert_ne!(fast.path, driver.path, "each pack has its own file");
    drop((fast, driver, bench));
    assert_no_misuse();
}
