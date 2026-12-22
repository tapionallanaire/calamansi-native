// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-pipelines`: the state's bits, and pipelines drawn with on the GPU of this computer. Computers without
//! Vulkan pass the latter.

use super::*;
use crate::device::{Buffer, Image};
use crate::disk_cache::VertexShader;
use crate::render_pass::PassBegin;
use crate::scheduler::tests::{assert_no_misuse, device};
use bytemuck::bytes_of;
use cal3ds_pica::shader_gen::VsUniforms;
use std::sync::atomic::AtomicU32;

/// Built with the bit fields of `vk_common.h`, by hand.
#[test]
fn bits_are_those_of_the_cpp() {
    let mut raster = Rasterization(0);
    raster.set_topology(2);
    raster.set_cull_mode(3);
    raster.set_flipped(1);
    assert_eq!(raster.0, 0b111_0010);
    let mut depth = DepthStencil(0);
    depth.set_depth_write(1);
    depth.set_depth_compare(7);
    depth.set_stencil_fail(1);
    depth.set_stencil_pass(2);
    depth.set_stencil_depth_fail(4);
    depth.set_stencil_compare(5);
    assert_eq!(depth.0, 0b101_100_010_001_111_010);
    let mut blend = Blend(0);
    blend.set_src_color(1);
    blend.set_dst_color(2);
    blend.set_color_equation(4);
    blend.set_src_alpha(8);
    blend.set_dst_alpha(1);
    blend.set_alpha_equation(3);
    blend.set_alpha_emulated(1);
    assert_eq!(blend.0, 1 | 2 << 4 | 4 << 8 | 8 << 11 | 1 << 15 | 3 << 19 | 1 << 23);
    let mut binding = VertexBinding(0);
    binding.set_binding(5);
    binding.set_fixed(1);
    binding.set_byte_count(2047);
    assert_eq!(binding.0, 0xFFF5);
    let mut attribute = VertexAttribute(0);
    attribute.set_binding(3);
    attribute.set_location(9);
    attribute.set_kind(3);
    attribute.set_size(4);
    attribute.set_offset(1);
    assert_eq!(attribute.0, 3 | 9 << 4 | 3 << 8 | 4 << 11 | 1 << 14);
}

#[test]
fn states_that_share_a_pipeline() {
    let state = StaticPipelineState::zeroed();
    let with = |change: fn(&mut StaticPipelineState)| {
        let mut state = state;
        change(&mut state);
        state
    };
    let depth = with(|state| state.depth_stencil = 1);
    let raster = with(|state| state.rasterization = 1);
    for other in [depth, raster] {
        assert_ne!(state.hash64(), other.hash64());
        assert_eq!(state.optimized_hash(true), other.optimized_hash(true));
        assert_ne!(state.optimized_hash(false), other.optimized_hash(false));
    }
    for other in [
        with(|state| state.shaders[1] = 1),
        with(|state| state.attachments[1] = 1),
        with(|state| state.blend = 1),
        with(|state| state.vertex.binding_count = 1),
        with(|state| state.samples = 1),
        with(|state| state.colour_input = 1),
    ] {
        assert_ne!(state.optimized_hash(true), other.optimized_hash(true));
    }
}

#[test]
fn what_a_draw_writes() {
    let mut state = StaticPipelineState { color_write_mask: 0xF, logic_op: 6, ..Zeroable::zeroed() };
    assert_eq!(build::final_color_write_mask(&state, false), 0);
    assert_eq!(build::final_color_write_mask(&state, true), 0xF);
    state.blend_enable = 1;
    assert_eq!(build::final_color_write_mask(&state, false), 0xF);
    (state.blend_enable, state.logic_op) = (0, 3);
    assert_eq!(build::final_color_write_mask(&state, false), 0xF);

    let mut dynamic = DynamicState::default();
    assert!(!state.writes_depth(&dynamic));
    state.depth_stencil = 0b10;
    assert!(!state.writes_depth(&dynamic), "written without the test");
    state.depth_stencil = 0b11;
    assert!(state.writes_depth(&dynamic));
    state.depth_stencil = 0b100;
    dynamic.stencil_write_mask = 1;
    state.attachments[1] = PixelFormat::D24 as u32;
    assert!(!state.writes_depth(&dynamic));
    state.attachments[1] = PixelFormat::D24S8 as u32;
    assert!(state.writes_depth(&dynamic));
    dynamic.stencil_write_mask = 0;
    assert!(!state.writes_depth(&dynamic));
}

#[test]
fn copying_is_no_blending() {
    let blending =
        |blend: Blend| build::blending(&StaticPipelineState { blend_enable: 1, blend: blend.0, ..Zeroable::zeroed() });
    let mut copy = Blend(0);
    copy.set_src_color(1);
    copy.set_src_alpha(1);
    assert_eq!(blending(copy).blend_enable, vk::FALSE);
    let mut add = copy;
    add.set_dst_alpha(1);
    assert_eq!(blending(add).blend_enable, vk::TRUE);
    let mut subtract = copy;
    subtract.set_color_equation(2);
    assert_eq!(blending(subtract).blend_enable, vk::TRUE);
    // The shader does it: what it puts out is copied.
    let mut emulated = add;
    emulated.set_color_equation(3);
    emulated.set_color_emulated(1);
    let attachment = blending(emulated);
    assert_eq!(attachment.color_blend_op, vk::BlendOp::ADD);
    assert_eq!(attachment.blend_enable, vk::TRUE);
    emulated.set_alpha_emulated(1);
    assert_eq!(blending(emulated).blend_enable, vk::FALSE);
    assert_eq!(build::blending(&StaticPipelineState { blend: add.0, ..Zeroable::zeroed() }).blend_enable, vk::FALSE);
}

#[test]
fn numbers_of_the_stand_in() {
    assert_eq!(STAND_IN_SHADER.to_be_bytes(), *b"STANDIN\0");
    assert!(is_stand_in(STAND_IN_SHADER) && is_stand_in(STAND_IN_SHADER + 127));
    assert!(!is_stand_in(STAND_IN_SHADER - 1) && !is_stand_in(STAND_IN_SHADER + 128) && !is_stand_in(0));
    assert_eq!([0, 31, 32, 95].map(|number| stand_in_rate(STAND_IN_SHADER + number)), [0, 0, 1, 2]);
    assert_eq!(stand_in_rate(77), 0);
}

#[test]
fn titles_that_are_kept() {
    const APPLET: u64 = 0x0004_0030 << 32;
    let mut titles = Titles { first: 1, others: Vec::new() };
    let kept = |titles: &Titles<()>| titles.others.iter().map(|(title, _)| *title).collect::<Vec<_>>();
    titles.keep((1, ()), APPLET);
    assert_eq!(kept(&titles), [1]);
    // From one applet to another: the one before goes.
    titles.keep((APPLET, ()), APPLET + 1);
    assert_eq!(kept(&titles), [1]);
    assert!(titles.take(1).is_some() && titles.take(1).is_none());
    titles.keep((APPLET + 1, ()), 1);
    assert!(kept(&titles).is_empty());
    // The first title stays whatever comes.
    titles.keep((1, ()), 2);
    titles.keep((2, ()), 3);
    assert_eq!(kept(&titles), [1]);
    titles.keep((3, ()), APPLET);
    assert_eq!(kept(&titles), [1, 3]);
}

#[test]
fn switches_by_what_changed() {
    let state = StaticPipelineState { shaders: [1, 0, 2], ..Zeroable::zeroed() };
    let mut counts = SwitchCounts::default();
    counts.note(&state, &StaticPipelineState { shaders: [1, 0, 3], blend: 1, ..state });
    counts.note(&state, &StaticPipelineState { shaders: [1, 5, 2], ..state });
    counts.note(&state, &StaticPipelineState { shaders: [2, 0, 3], ..state });
    counts.note(&state, &StaticPipelineState { blend: 1, samples: 4, ..state });
    let expected = SwitchCounts {
        switches: 4,
        same_shaders: 1,
        new_fragment: 1,
        new_vertex: 1,
        both_new: 1,
        state_differs: [1, 1, 0, 0, 0],
        ..Default::default()
    };
    assert_eq!(counts, expected);
}

/// A folder of a test, gone at its end.
pub(super) struct Folder(pub PathBuf);
impl Folder {
    pub fn new(name: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("cal3ds-pipelines-{}-{number}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    pub fn dirs(&self) -> UserDirs {
        UserDirs::new(self.0.clone())
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
pub(super) fn gpu() -> Option<Arc<Device>> {
    device()
}

const SIDE: u32 = 8;
const FRAGMENT: vk::ShaderStageFlags = vk::ShaderStageFlags::FRAGMENT;
/// Draws rectangles into an image with depth and stencil, as the rasterizer does it.
struct Scene {
    cache: Cache,
    pass: PassKey,
    framebuffer: vk::Framebuffer,
    images: [(Image, vk::ImageView); 2],
    buffer: Buffer,
    /// Rectangles in the buffer.
    drawn: usize,
    bindings: Bindings,
    gfx: Gfx,
    folder: Folder,
}
const UNIFORMS: usize = 0x8000;
const READ_BACK: usize = 0x1_0000;
impl Scene {
    fn new(change: impl FnOnce(&mut crate::device::Features)) -> Option<Self> {
        let mut device = gpu()?;
        change(&mut Arc::get_mut(&mut device).expect("nobody else has it").features);
        let mut gfx = Gfx::new(&device);
        let folder = Folder::new("scene");
        let mut cache = Cache::new(&gfx, &folder.dirs(), &Settings::default());
        let pass = PassKey::new(PixelFormat::Rgba8, PixelFormat::D24S8, 1);
        use vk::ImageUsageFlags as Usage;
        let images = [(pass.colour, Usage::COLOR_ATTACHMENT), (pass.depth, Usage::DEPTH_STENCIL_ATTACHMENT)];
        let images = images.map(|(format, usage)| {
            let format = device.format(format);
            let info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(format.native)
                .extent(vk::Extent3D { width: SIDE, height: SIDE, depth: 1 })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .usage(usage | Usage::TRANSFER_SRC | Usage::TRANSFER_DST);
            let image = device.create_image(&info).unwrap();
            let range = vk::ImageSubresourceRange {
                aspect_mask: format.aspect,
                level_count: 1,
                layer_count: 1,
                ..Default::default()
            };
            let view = vk::ImageViewCreateInfo::default()
                .image(image.handle)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(format.native)
                .subresource_range(range);
            // SAFETY: destroyed with the scene.
            let view = unsafe { device.raw.create_image_view(&view, None).unwrap() };
            let handle = image.handle;
            gfx.scheduler.record(move |device, commands| {
                let barrier = vk::ImageMemoryBarrier::default()
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .image(handle)
                    .subresource_range(range);
                let (top, general) = (vk::PipelineStageFlags::TOP_OF_PIPE, vk::ImageLayout::GENERAL);
                let transfer = vk::PipelineStageFlags::TRANSFER;
                let far = vk::ClearDepthStencilValue { depth: 1.0, stencil: 0 };
                // SAFETY: the image lives as long as the scene.
                unsafe {
                    device.cmd_pipeline_barrier(commands, top, transfer, Default::default(), &[], &[], &[barrier]);
                    if range.aspect_mask.contains(vk::ImageAspectFlags::COLOR) {
                        device.cmd_clear_color_image(commands, handle, general, &Default::default(), &[range]);
                    } else {
                        device.cmd_clear_depth_stencil_image(commands, handle, general, &far, &[range]);
                    }
                }
                everything_waits(device, commands);
            });
            (image, view)
        });
        let views = images.each_ref().map(|image| image.1);
        let info = vk::FramebufferCreateInfo::default()
            .render_pass(gfx.passes.get(&pass))
            .attachments(&views)
            .width(SIDE)
            .height(SIDE)
            .layers(1);
        // SAFETY: as above.
        let framebuffer = unsafe { device.raw.create_framebuffer(&info, None).unwrap() };
        use vk::BufferUsageFlags as Use;
        let info = vk::BufferCreateInfo::default()
            .size(2 * READ_BACK as u64)
            .usage(Use::VERTEX_BUFFER | Use::UNIFORM_BUFFER | Use::TRANSFER_DST);
        let mut buffer = device.create_buffer(&info, true).unwrap();
        // The camera stays where it is. The rest is 0.
        let mut uniforms = VsUniforms::zeroed();
        (0..4).for_each(|n| uniforms.free_camera[n][n] = 1.0);
        let mapped = buffer.memory.as_mut().unwrap().mapped_slice_mut().unwrap();
        mapped.fill(0);
        mapped[UNIFORMS..][..size_of::<VsUniforms>()].copy_from_slice(bytes_of(&uniforms));
        let mut bindings = Bindings::default();
        for (set, heap) in bindings.sets.iter_mut().zip(&mut cache.heaps) {
            *set = heap.commit();
        }
        for binding in 0..3 {
            let range = UNIFORMS as u64..UNIFORMS as u64 + 0x4000;
            let kind = vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC;
            gfx.updates.buffer(bindings.sets[0], binding, buffer.handle, range, kind);
        }
        Some(Self { cache, pass, framebuffer, images, buffer, drawn: 0, bindings, gfx, folder })
    }
    fn builds(&self) -> &Arc<Builds> {
        &self.cache.builds
    }
    /// A fragment shader that puts out one colour.
    fn colour(&self, hash: u64, colour: &str) -> Arc<Shader> {
        let source = format!("layout(location = 0) out vec4 c; void main() {{ c = vec4({colour}); }}");
        self.builds().shader(hash, FRAGMENT, compile_glsl(&source, FRAGMENT, &[]).unwrap())
    }
    /// Rectangles that write colour, with that fragment shader.
    fn state(&self, fragment: u64) -> StaticPipelineState {
        let mut vertex = VertexLayout { binding_count: 2, attribute_count: 8, ..Zeroable::zeroed() };
        let mut bindings = [VertexBinding(0); 2];
        bindings[0].set_byte_count(16);
        bindings[1].set_binding(1);
        bindings[1].set_byte_count(16);
        bindings[1].set_fixed(1);
        vertex.bindings[..2].copy_from_slice(&bindings.map(|binding| binding.0));
        for location in 0..8 {
            let mut attribute = VertexAttribute(0);
            attribute.set_location(location);
            attribute.set_binding(u32::from(location != 0));
            attribute.set_kind(3);
            attribute.set_size(4);
            vertex.attributes[location as usize] = attribute.0;
        }
        let mut raster = Rasterization(0);
        raster.set_topology(1);
        StaticPipelineState {
            shaders: [0, 0, fragment],
            attachments: [PixelFormat::Rgba8 as u32, PixelFormat::D24S8 as u32],
            rasterization: raster.0,
            color_write_mask: 0xF,
            logic_op: 3,
            vertex,
            samples: 1,
            ..Zeroable::zeroed()
        }
    }
    fn dynamic(&self) -> DynamicState {
        let side = SIDE as f32;
        DynamicState {
            viewport: [0.0, 0.0, side, side],
            scissor: [0, 0, SIDE as i32, SIDE as i32],
            stencil_compare_mask: 0xFF,
            stencil_write_mask: 0xFF,
            ..Default::default()
        }
    }
    /// All of the target at this depth. False if there is no pipeline.
    fn draw(&mut self, state: &StaticPipelineState, dynamic: &DynamicState, depth: f32, build: BuildFor) -> bool {
        let Some((pipeline, _)) = self.cache.find(&self.gfx, state, build) else { return false };
        if build != BuildFor::WaitingDraw && !pipeline.is_ready() {
            return false;
        }
        // The vertex shader turns depth around.
        let corners = [[-1.0, -1.0], [1.0, -1.0], [-1.0, 1.0], [1.0, 1.0]].map(|[x, y]| [x, y, -depth, 1.0f32]);
        let offset = 0x100 + self.drawn * size_of_val(&corners);
        self.drawn += 1;
        let mapped = self.buffer.memory.as_mut().unwrap().mapped_slice_mut().unwrap();
        mapped[offset..][..size_of_val(&corners)].copy_from_slice(bytes_of(&corners));
        let area = vk::Rect2D::default().extent(vk::Extent2D { width: SIDE, height: SIDE });
        let pass = self.gfx.passes.get(&self.pass);
        let framebuffer = self.framebuffer;
        self.gfx.begin_raw_pass(&PassBegin { framebuffer, pass, area, clears: Default::default(), clear_count: 0 });
        self.gfx.bind_draw(&pipeline, dynamic, &self.bindings, 4);
        let buffer = self.buffer.handle;
        self.gfx.scheduler.record(move |device, commands| {
            // SAFETY: the buffer lives as long as the scene, and has the vertices. Its first bytes are 0.
            unsafe {
                device.cmd_bind_vertex_buffers(commands, 0, &[buffer, buffer], &[offset as u64, 0]);
                device.cmd_draw(commands, 4, 1, 0, 0);
            }
        });
        true
    }
    fn picture(&mut self) -> Vec<[u8; 4]> {
        self.gfx.end_pass();
        let (to, from) = (self.buffer.handle, self.images[0].0.handle);
        self.gfx.scheduler.record(move |device, commands| {
            everything_waits(device, commands);
            let layer = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
            let region = vk::BufferImageCopy::default()
                .buffer_offset(READ_BACK as u64)
                .image_subresource(layer)
                .image_extent(vk::Extent3D { width: SIDE, height: SIDE, depth: 1 });
            // SAFETY: both live until the wait below.
            unsafe { device.cmd_copy_image_to_buffer(commands, from, vk::ImageLayout::GENERAL, to, &[region]) };
            everything_waits(device, commands);
        });
        self.gfx.finish();
        let mapped = self.buffer.memory.as_ref().unwrap().mapped_slice().unwrap();
        mapped[READ_BACK..][..(SIDE * SIDE * 4) as usize].as_chunks().0.to_vec()
    }
    /// The colour, if all of the target has one.
    fn pixel(&mut self) -> [u8; 4] {
        let picture = self.picture();
        assert!(picture.iter().all(|pixel| *pixel == picture[0]), "{picture:?}");
        picture[0]
    }
}
impl Drop for Scene {
    fn drop(&mut self) {
        self.gfx.finish();
        self.cache.finish_builds();
        let device = self.gfx.device.clone();
        // SAFETY: the GPU is done.
        unsafe {
            device.raw.destroy_framebuffer(self.framebuffer, None);
            for (image, view) in &mut self.images {
                device.raw.destroy_image_view(*view, None);
                device.destroy_image(std::mem::take(image));
            }
        }
        device.destroy_buffer(std::mem::take(&mut self.buffer));
    }
}
fn everything_waits(device: &ash::Device, commands: vk::CommandBuffer) {
    let all = vk::PipelineStageFlags::ALL_COMMANDS;
    let access = vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE;
    let barrier = [vk::MemoryBarrier::default().src_access_mask(access).dst_access_mask(access)];
    // SAFETY: outside of a pass.
    unsafe { device.cmd_pipeline_barrier(commands, all, all, Default::default(), &barrier, &[], &[]) };
}

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const DRAW: BuildFor = BuildFor::WaitingDraw;

/// The same pictures whatever the driver can do: in parts or in one piece, with state in the command buffer or not.
#[test]
fn pictures_are_right_with_all_ways_to_build() {
    for (parts, dynamic_state, control) in
        [(true, true, true), (true, false, true), (true, true, false), (false, true, true), (false, false, false)]
    {
        let scene = Scene::new(|features| {
            features.pipeline_library &= parts;
            features.extended_dynamic_state &= dynamic_state;
            features.pipeline_cache_control &= control;
        });
        let Some(mut scene) = scene else { return };
        let _shaders = [scene.colour(2, "1, 0, 0, 1"), scene.colour(3, "0, 1, 0, 1"), scene.colour(4, "0, 0.2, 0, 0")];
        let (red, green, dark) = (scene.state(2), scene.state(3), scene.state(4));
        let all = scene.dynamic();
        assert!(scene.draw(&red, &all, 0.5, DRAW));
        assert_eq!(scene.pixel(), RED);

        // A part of it.
        scene.draw(&green, &DynamicState { scissor: [0, 2, SIDE as i32, 1], ..all }, 0.5, DRAW);
        let picture = scene.picture();
        let green_ones: Vec<_> = (0..picture.len()).filter(|at| picture[*at] == GREEN).collect();
        assert_eq!(green_ones, (16..24).collect::<Vec<_>>());

        // Not all of its channels.
        scene.draw(&StaticPipelineState { color_write_mask: 0b1000, ..red }, &all, 0.5, DRAW);
        scene.draw(&green, &all, 0.5, DRAW);
        scene.draw(&StaticPipelineState { color_write_mask: 0b0001, ..red }, &all, 0.5, DRAW);
        assert_eq!(scene.pixel(), [255, 255, 0, 255]);

        // Blending: added, and with the constant colour as factor.
        let mut add = Blend(0);
        add.set_src_color(1);
        add.set_dst_color(1);
        add.set_src_alpha(1);
        add.set_dst_alpha(1);
        scene.draw(&red, &all, 0.5, DRAW);
        let blended = StaticPipelineState { blend_enable: 1, blend: add.0, ..dark };
        scene.draw(&blended, &all, 0.5, DRAW);
        scene.draw(&blended, &all, 0.5, DRAW);
        assert_eq!(scene.pixel(), [255, 102, 0, 255]);

        // Depth: written, then compared with. Less is nearer.
        const LESS: u32 = 4;
        let mut depth = DepthStencil(0);
        depth.set_depth_test(1);
        depth.set_depth_write(1);
        depth.set_depth_compare(LESS);
        let tested = |state: StaticPipelineState| StaticPipelineState { depth_stencil: depth.0, ..state };
        scene.draw(&tested(red), &all, 0.5, DRAW);
        scene.draw(&tested(green), &all, 0.7, DRAW);
        assert_eq!(scene.pixel(), RED);
        scene.draw(&tested(green), &all, 0.3, DRAW);
        assert_eq!(scene.pixel(), GREEN);

        // Stencil: replaced where it is drawn, then drawn where it is equal.
        const ALWAYS: u32 = 1;
        const EQUAL: u32 = 2;
        const REPLACE: u32 = 2;
        let mut write = DepthStencil(0);
        write.set_stencil_test(1);
        write.set_stencil_compare(ALWAYS);
        write.set_stencil_pass(REPLACE);
        let left = DynamicState { scissor: [0, 0, 1, SIDE as i32], stencil_reference: 7, ..all };
        scene.draw(&StaticPipelineState { depth_stencil: write.0, ..green }, &left, 0.5, DRAW);
        let mut equal = DepthStencil(0);
        equal.set_stencil_test(1);
        equal.set_stencil_compare(EQUAL);
        let seven = DynamicState { stencil_reference: 7, ..all };
        scene.draw(&StaticPipelineState { depth_stencil: equal.0, ..red }, &seven, 0.5, DRAW);
        let picture = scene.picture();
        assert!((0..picture.len()).all(|at| picture[at] == if at % SIDE as usize == 0 { RED } else { GREEN }));

        // Culled, one way and the other.
        scene.draw(&green, &all, 0.5, DRAW);
        let culled = |mode, flipped| {
            let mut raster = red.raster();
            raster.set_cull_mode(mode);
            raster.set_flipped(flipped);
            StaticPipelineState { rasterization: raster.0, ..red }
        };
        let mut seen = [[1, 0], [2, 0], [1, 1], [2, 1]].map(|[mode, flipped]| {
            scene.draw(&green, &all, 0.5, DRAW);
            scene.draw(&culled(mode, flipped), &all, 0.5, DRAW);
            scene.pixel() == RED
        });
        assert_eq!(seen[0], !seen[1]);
        seen.swap(0, 1);
        assert_eq!(seen[..2], seen[2..], "upside down the other side is culled");

        assert!(!scene.gfx.device.features.extended_dynamic_state || scene.builds().pipelines.lock().built.len() < 9);
        let pipelines = scene.builds().pipelines.lock().built.values().cloned().collect::<Vec<_>>();
        pipelines.iter().for_each(|built| built.build_in_one_piece());
        scene.draw(&red, &all, 0.5, DRAW);
        // What was bound as it was made from parts is not bound again: that is the C++'s way as well.
        assert_eq!(scene.pixel(), RED);
        assert_no_misuse();
    }
}

#[test]
fn a_draw_that_cannot_wait_is_left_out_until_it_is_built() {
    let Some(mut scene) = Scene::new(|_| {}) else { return };
    let (go, gate) = std::sync::mpsc::channel::<()>();
    let spirv = compile_glsl("layout(location = 0) out vec4 c; void main() { c = vec4(1); }", FRAGMENT, &[]).unwrap();
    let shader = scene.builds().shader_in_background(9, FRAGMENT, move || gate.recv().ok().map(|_| spirv));
    let again = scene.builds().shader_in_background(9, FRAGMENT, || panic!("there is one"));
    assert!(Arc::ptr_eq(&shader, &again));
    let (state, all) = (scene.state(9), scene.dynamic());
    let found = scene.cache.find(&scene.gfx, &state, BuildFor::Draw).unwrap();
    assert!(found.1 && !found.0.is_ready(), "new, and not built");
    assert!(scene.cache.find(&scene.gfx, &state, BuildFor::Draw).is_none());
    assert!(!scene.draw(&state, &all, 0.5, BuildFor::Draw));
    assert_eq!(scene.pixel(), [0; 4]);
    go.send(()).unwrap();
    scene.builds().workers.wait_idle();
    assert!(shader.is_usable());
    assert!(scene.draw(&state, &all, 0.5, BuildFor::Draw));
    assert_eq!(scene.pixel(), [255; 4]);
    assert_no_misuse();
}

#[test]
fn a_shader_that_is_missing_draws_nothing() {
    let Some(mut scene) = Scene::new(|_| {}) else { return };
    let _red = scene.colour(2, "1, 0, 0, 1");
    let faulty = [
        scene.builds().shader_in_background(10, FRAGMENT, || None),
        scene.builds().shader_in_background(11, FRAGMENT, || panic!("on purpose")),
    ];
    let all = scene.dynamic();
    scene.draw(&scene.state(2), &all, 0.5, DRAW);
    for shader in faulty {
        assert!(scene.draw(&scene.state(shader.hash), &all, 0.5, DRAW));
        assert_eq!(scene.pixel(), RED);
        assert!(shader.is_ready() && !shader.is_usable());
    }
    // One asked for ahead of any draw is noted for the disk, once.
    let ahead = StaticPipelineState { color_write_mask: 1, ..scene.state(2) };
    assert!(scene.cache.find(&scene.gfx, &ahead, BuildFor::Background).unwrap().1);
    scene.builds().workers.wait_idle();
    assert!(!scene.cache.find(&scene.gfx, &ahead, BuildFor::Draw).unwrap().1);
    // One that nobody ever made.
    assert!(!scene.draw(&scene.state(12), &all, 0.5, DRAW));
    assert_eq!(scene.builds().build_stored(&scene.state(12)), Err(MissingShader(FRAGMENT)));
    assert_no_misuse();
}

/// A session after another finds what that built. `load` stands for the disk cache.
#[test]
fn pipelines_of_the_session_before() {
    let Some(mut scene) = Scene::new(|_| {}) else { return };
    let dirs = scene.folder.dirs();
    let progress = |_: LoadStage, _: usize, _: usize, _: &str| {};
    assert!(!scene.cache.load_crashed(5));
    let _red = scene.colour(2, "1, 0, 0, 1");
    let (state, all) = (scene.state(2), scene.dynamic());
    let flag = driver_cache::folder(&dirs).join("0000000000000005-loading.flag");
    scene.cache.load(5, &progress, |cache| {
        assert!(flag.exists());
        cache.builds.build_stored(&state).unwrap();
    });
    scene.cache.finish_builds();
    assert!(!flag.exists());
    let (pipeline, is_new) = scene.cache.find(&scene.gfx, &state, BuildFor::Draw).unwrap();
    assert!(pipeline.is_ready() && !is_new, "it came from the disk");
    assert!(scene.draw(&state, &all, 0.5, BuildFor::Draw));
    assert_eq!(scene.pixel(), RED);
    scene.cache.builds.core.driver.save();
    // SAFETY: nothing builds with it now.
    let size = |cache: &Cache| unsafe {
        let handle = cache.builds.core.driver.handle();
        scene.gfx.device.raw.get_pipeline_cache_data(handle.handle).unwrap().len()
    };

    // The next session. The flag of one that crashed is seen, that of this process is not.
    std::fs::write(&flag, []).unwrap();
    let mut next = Cache::new(&scene.gfx, &dirs, &Settings::default());
    assert!(next.load_crashed(5) && !scene.cache.load_crashed(5));
    next.load(5, &progress, |_| {});
    assert!(!next.load_crashed(5));
    // Only a header with drivers that keep nothing, as lavapipe.
    assert!(size(&next) >= size(&scene.cache), "the driver was not given what the session before had");
    let files = std::fs::read_dir(driver_cache::folder(&dirs)).unwrap();
    let names: Vec<_> = files.map(|file| file.unwrap().file_name().into_string().unwrap()).collect();
    assert!(names.iter().any(|name| name.starts_with("0000000000000005-") && name.ends_with(".bin")), "{names:?}");
    // Another title has none of its pipelines.
    next.finish_builds();
    let _before = next.replace_builds(&mut scene.gfx, None);
    assert!(next.builds.pipelines.lock().built.is_empty());
    assert_no_misuse();
}

#[test]
fn what_vertex_shaders_do_for_the_device() {
    let Some(scene) = Scene::new(|_| {}) else { return };
    let builds = scene.builds();
    let mut config = VsConfig { used_attributes: 2, lighting_disable: 0, ..Default::default() };
    config.attributes[0] = [3, 3, 4, 0];
    config.attributes[1] = [1, 0, 3, 0];
    let extra = builds.vs_extra(&config);
    assert_eq!(extra.geometry_shader, builds.uses_geometry_shaders());
    let format = |kind, size| scene.gfx.device.vertex_format(kind, size);
    assert_eq!(extra.load_flags[3], load::FLOAT);
    let bytes = if format(0, 3).needs_conversion { load::SIGNED } else { load::FLOAT };
    let zero = if format(0, 3).needs_emulation { load::ZERO_W } else { 0 };
    assert_eq!(extra.load_flags[1], bytes | zero);
    config.lighting_disable = 1;
    assert!(!builds.vs_extra(&config).geometry_shader);
}

/// Everything together: shaders and pipelines of one session are there in the next, and each title has its own.
#[test]
fn the_disk_cache_and_the_pipelines_go_together() {
    const OTHER: u64 = 6;
    let Some(device) = gpu() else { return };
    let (folder, mut gfx, settings) = (Folder::new("together"), Gfx::new(&device), Arc::new(Settings::default()));
    let mut pica = crate::disk_cache::tests::pica(1);
    let (stop, progress) = (AtomicBool::new(false), |_: LoadStage, _: usize, _: usize, _: &str| {});
    let pass = PassKey::new(PixelFormat::Rgba8, PixelFormat::D24S8, 1);
    let mut layout = crate::disk_cache::tests::layout();
    layout.binding_count = 1;
    let mut binding = VertexBinding(0);
    binding.set_byte_count(16);
    layout.bindings[0] = binding.0;
    let mut shaders_of = |cache: &mut PipelineCache| {
        let VertexShader::Ready(vertex) = cache.disk.vertex_shader(&mut pica.state, &layout, false, false) else {
            panic!("no vertex shader");
        };
        let regs = &pica.state.regs.internal;
        let (geometry, _) = cache.disk.geometry_shader(regs).unwrap();
        let fragment = cache.disk.fragment_shader(regs, &Default::default());
        let state = StaticPipelineState {
            shaders: [vertex.hash, geometry, fragment.hash],
            attachments: [pass.colour as u32, pass.depth as u32],
            color_write_mask: 15,
            vertex: layout,
            samples: 1,
            ..Zeroable::zeroed()
        };
        (vertex, fragment, state)
    };
    for session in 0..2 {
        let mut cache = PipelineCache::new(&mut gfx, Arc::new(folder.dirs()), &settings, 5);
        cache.set_accurate_mul(true);
        cache.load(&mut gfx, &stop, &progress);
        cache.builds().workers.wait_idle();
        assert_eq!(cache.builds().pipelines.lock().by_state.len(), session);
        let (vertex, fragment, state) = shaders_of(&mut cache);
        if session == 0 {
            let pipeline = cache.find(&mut gfx, &state, &pass, BuildFor::WaitingDraw).unwrap();
            cache.builds().workers.wait_idle();
            assert!(pipeline.is_ready() && fragment.is_usable());
        }
        assert!(cache.find(&mut gfx, &state, &pass, BuildFor::Draw).is_some());

        // The same draws in a title that multiplies in another way.
        cache.set_accurate_mul(false);
        cache.switch_title(&mut gfx, OTHER, &stop, &progress);
        assert_eq!(cache.builds().pipelines.lock().by_state.len(), session);
        let (others, _, same) = shaders_of(&mut cache);
        assert!(same == state && !Arc::ptr_eq(&vertex, &others));
        assert!(cache.find(&mut gfx, &state, &pass, BuildFor::WaitingDraw).is_some());

        // Back again nothing is made.
        cache.set_accurate_mul(true);
        cache.switch_title(&mut gfx, 5, &stop, &progress);
        assert!(Arc::ptr_eq(&vertex, &shaders_of(&mut cache).0));
        assert!(cache.find(&mut gfx, &state, &pass, BuildFor::Draw).is_some());
        gfx.finish();
    }
    // With the setting off nothing is read, and nothing written.
    let off = Arc::new(Settings { use_disk_shader_cache: false, ..Settings::default() });
    let mut cache = PipelineCache::new(&mut gfx, Arc::new(folder.dirs()), &off, 5);
    cache.load(&mut gfx, &stop, &progress);
    assert!(cache.builds().pipelines.lock().by_state.is_empty());
    assert_no_misuse();
}
