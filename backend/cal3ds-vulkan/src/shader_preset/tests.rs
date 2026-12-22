// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-shader-preset`: a stand-in for librashader draws with the GPU of this computer, by way of the whole
//! renderer. Its one preset swaps the colours. Computers without Vulkan pass.

use super::librashader::LOADED;
use super::*;
use crate::VulkanRenderer;
use crate::pipelines::compile_glsl;
use crate::renderer::VulkanParts;
use crate::scheduler::tests::{ONE_BLIT_HELPER, assert_no_misuse, kept_device};
use cal3ds_api::gpu::Screenshot;
use cal3ds_api::settings::StandInShaders;
use cal3ds_api::{PAddr, Settings};
use cal3ds_common::files::UserDirs;
use cal3ds_mem::GuestMemory;
use cal3ds_pica::PicaCore;
use cal3ds_pica::regs::{FramebufferConfig, LcdRegs};
use cal3ds_video::renderer::{FrameSource, Renderer};
use parking_lot::Mutex;
use std::ffi::{CStr, CString, c_char, c_void};
use std::mem::{offset_of, size_of};
use std::path::PathBuf;

/// By `clang` for arm64, from the C header.
#[test]
fn structures_are_those_of_the_header() {
    assert_eq!((size_of::<DeviceHandles>(), offset_of!(DeviceHandles, entry)), (40, 32));
    assert_eq!(
        (size_of::<ImageHandle>(), offset_of!(ImageHandle, format), offset_of!(ImageHandle, height)),
        (24, 8, 16)
    );
    assert_eq!(size_of::<ChainOptions>(), 16);
    assert_eq!(offset_of!(ChainOptions, frames_in_flight), 8);
    assert_eq!(offset_of!(ChainOptions, use_dynamic_rendering), 13);
    assert_eq!(offset_of!(ChainOptions, disable_cache), 14);
    assert_eq!(size_of::<FrameOptions>(), 88);
    assert_eq!(offset_of!(FrameOptions, frame_direction), 12);
    assert_eq!(offset_of!(FrameOptions, current_subframe), 24);
    assert_eq!(offset_of!(FrameOptions, frames_per_second), 32);
    assert_eq!(offset_of!(FrameOptions, frametime_delta), 36);
    assert_eq!(offset_of!(FrameOptions, color_space), 40);
    assert_eq!(offset_of!(FrameOptions, gyroscope), 52);
    assert_eq!(offset_of!(FrameOptions, accelerometer_rest), 76);
}

#[test]
fn no_library_or_another_one() {
    let error = Library::open("no-librashader-of-this-name").err().unwrap();
    assert!(error.contains("could not be loaded"), "{error}");
    let another = if cfg!(windows) { "kernel32.dll" } else { "libc.so" };
    let error = Library::open(another).err().unwrap();
    assert!(error.contains("libra_instance_abi_version") || error.contains("could not be loaded"), "{error}");
}

/// What the stand-in was asked for, and what of its own is alive: presets, chains, errors and texts.
#[derive(Default)]
struct Seen {
    alive: i32,
    presets: u32,
    chains: u32,
    /// Chain, frame, input and output.
    frames: Vec<(usize, usize, ImageHandle, ImageHandle)>,
}
static SEEN: Mutex<Seen> = Mutex::new(Seen { alive: 0, presets: 0, chains: 0, frames: Vec::new() });

fn give<T>(value: T) -> Handle {
    SEEN.lock().alive += 1;
    // SAFETY: `Handle` is a pointer and nothing else.
    unsafe { std::mem::transmute::<*mut T, Handle>(Box::into_raw(Box::new(value))) }
}
fn pointer<T>(handle: Handle) -> *mut T {
    assert!(!handle.is_null());
    // SAFETY: as above.
    unsafe { std::mem::transmute(handle) }
}
/// # Safety
/// It must come from `give` with the same type.
unsafe fn take<T>(handle: *mut Handle) -> T {
    // SAFETY: promised by the caller.
    unsafe {
        SEEN.lock().alive -= 1;
        *Box::from_raw(pointer(std::mem::replace(&mut *handle, Handle::NULL)))
    }
}

unsafe extern "C" fn create_preset(path: *const c_char, out: *mut Handle) -> Handle {
    // SAFETY: arguments as in the header.
    unsafe {
        let path = CStr::from_ptr(path).to_str().unwrap().to_owned();
        let made = {
            let mut seen = SEEN.lock();
            seen.presets += 1;
            seen.presets
        };
        if path.ends_with("missing.slangp") || (path.ends_with("half.slangp") && made == 2) {
            return give(format!("nothing at {path}"));
        }
        *out = give(path);
    }
    Handle::NULL
}
unsafe extern "C" fn free_preset(preset: *mut Handle) -> Handle {
    // SAFETY: as in the header.
    unsafe { take::<String>(preset) };
    Handle::NULL
}
unsafe extern "C" fn write_error(error: Handle, out: *mut *mut c_char) -> i32 {
    // SAFETY: as in the header.
    unsafe {
        let text = &*pointer::<String>(error);
        SEEN.lock().alive += 1;
        *out = CString::new(text.as_str()).unwrap().into_raw();
    }
    0
}
unsafe extern "C" fn free_error(error: *mut Handle) -> i32 {
    // SAFETY: as in the header.
    unsafe { take::<String>(error) };
    0
}
unsafe extern "C" fn free_string(text: *mut *mut c_char) -> i32 {
    // SAFETY: as in the header.
    unsafe { drop(CString::from_raw(std::mem::replace(&mut *text, std::ptr::null_mut()))) };
    SEEN.lock().alive -= 1;
    0
}

const VERTEX: &str = "#version 450
layout(location = 0) out vec2 at;
void main() {
    at = vec2(float((gl_VertexIndex & 1) * 2), float((gl_VertexIndex >> 1) * 2));
    gl_Position = vec4(at * 2.0 - 1.0, 0.0, 1.0);
}";
const FRAGMENT: &str = "#version 450
layout(location = 0) in vec2 at;
layout(location = 0) out vec4 colour;
layout(set = 0, binding = 0) uniform sampler2D picture;
void main() { colour = vec4(texture(picture, at).brg, 1.0); }";

/// Works with nothing but the handles that it is given.
struct Chain {
    device: ash::Device,
    pass: vk::RenderPass,
    sampler: vk::Sampler,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    pool: vk::DescriptorPool,
    views: Vec<vk::ImageView>,
    framebuffers: Vec<vk::Framebuffer>,
}
unsafe extern "C" fn create_chain(
    preset: *mut Handle,
    handles: DeviceHandles,
    commands: vk::CommandBuffer,
    options: *const ChainOptions,
    out: *mut Handle,
) -> Handle {
    // SAFETY: arguments as in the header.
    unsafe {
        let path = take::<String>(preset);
        let made = {
            let mut seen = SEEN.lock();
            seen.chains += 1;
            seen.chains
        };
        if path.ends_with("broken.slangp") && made == 2 {
            return give("it does not compile".to_owned());
        }
        let options = &*options;
        assert_eq!((options.version, options.frames_in_flight), (5, 6));
        assert!(!options.force_no_mipmaps && !options.use_dynamic_rendering && options.disable_cache);
        assert!(commands != vk::CommandBuffer::null() && handles.queue != vk::Queue::null());

        let functions = ash::StaticFn { get_instance_proc_addr: handles.entry };
        let instance = ash::Instance::load(&functions, handles.instance);
        assert!(instance.enumerate_physical_devices().unwrap().contains(&handles.physical));
        let device = ash::Device::load(instance.fp_v1_0(), handles.device);
        *out = give(Chain::new(device));
    }
    Handle::NULL
}
impl Chain {
    unsafe fn new(device: ash::Device) -> Self {
        // SAFETY: valid descriptions.
        unsafe {
            let attachment = [vk::AttachmentDescription::default()
                .format(OUTPUT_FORMAT)
                .samples(vk::SampleCountFlags::TYPE_1)
                .load_op(vk::AttachmentLoadOp::DONT_CARE)
                .initial_layout(Layout::COLOR_ATTACHMENT_OPTIMAL)
                .final_layout(Layout::COLOR_ATTACHMENT_OPTIMAL)];
            let colour = [vk::AttachmentReference { attachment: 0, layout: Layout::COLOR_ATTACHMENT_OPTIMAL }];
            let subpass = [vk::SubpassDescription::default().color_attachments(&colour)];
            let info = vk::RenderPassCreateInfo::default().attachments(&attachment).subpasses(&subpass);
            let pass = device.create_render_pass(&info, None).unwrap();
            let sampler = device.create_sampler(&vk::SamplerCreateInfo::default(), None).unwrap();
            let binding = [vk::DescriptorSetLayoutBinding::default()
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT)];
            let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&binding);
            let set_layout = device.create_descriptor_set_layout(&info, None).unwrap();
            let layouts = [set_layout];
            let info = vk::PipelineLayoutCreateInfo::default().set_layouts(&layouts);
            let layout = device.create_pipeline_layout(&info, None).unwrap();
            let size =
                [vk::DescriptorPoolSize { ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER, descriptor_count: 64 }];
            let info = vk::DescriptorPoolCreateInfo::default().max_sets(64).pool_sizes(&size);
            let pool = device.create_descriptor_pool(&info, None).unwrap();

            let modules = [(VERTEX, vk::ShaderStageFlags::VERTEX), (FRAGMENT, vk::ShaderStageFlags::FRAGMENT)].map(
                |(text, stage)| {
                    let words = compile_glsl(text, stage, &[]).unwrap();
                    let info = vk::ShaderModuleCreateInfo::default().code(&words);
                    (device.create_shader_module(&info, None).unwrap(), stage)
                },
            );
            let stages = modules.map(|(module, stage)| {
                vk::PipelineShaderStageCreateInfo::default().module(module).stage(stage).name(c"main")
            });
            let vertices = vk::PipelineVertexInputStateCreateInfo::default();
            let assembly =
                vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
            let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
            let raster = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0);
            let samples =
                vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
            let blend =
                [vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA)];
            let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend);
            let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
            let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
            let info = vk::GraphicsPipelineCreateInfo::default()
                .stages(&stages)
                .vertex_input_state(&vertices)
                .input_assembly_state(&assembly)
                .viewport_state(&viewport)
                .rasterization_state(&raster)
                .multisample_state(&samples)
                .color_blend_state(&blend)
                .dynamic_state(&dynamic)
                .layout(layout)
                .render_pass(pass);
            let pipeline = device.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None).unwrap()[0];
            for (module, _) in modules {
                device.destroy_shader_module(module, None);
            }
            let (views, framebuffers) = Default::default();
            Self { device, pass, sampler, set_layout, layout, pipeline, pool, views, framebuffers }
        }
    }
}
unsafe extern "C" fn frame(
    chain: *mut Handle,
    commands: vk::CommandBuffer,
    count: usize,
    image: ImageHandle,
    out: ImageHandle,
    viewport: *const c_void,
    mvp: *const f32,
    options: *const FrameOptions,
) -> Handle {
    // SAFETY: arguments as in the header.
    unsafe {
        let chain = &mut *pointer::<Chain>(*chain);
        SEEN.lock().frames.push((std::ptr::from_mut(chain) as usize, count, image, out));
        assert!(viewport.is_null() && mvp.is_null());
        let wanted = FrameOptions {
            version: 5,
            frame_direction: 1,
            total_subframes: 1,
            current_subframe: 1,
            frames_per_second: 60.0,
            frametime_delta: 17,
            ..Default::default()
        };
        assert_eq!(*options, wanted);

        let device = &chain.device;
        let view = |image: ImageHandle| {
            let info = vk::ImageViewCreateInfo::default()
                .image(image.handle)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(image.format)
                .subresource_range(COLOUR);
            device.create_image_view(&info, None).unwrap()
        };
        let views = [view(image), view(out)];
        let info = vk::FramebufferCreateInfo::default()
            .render_pass(chain.pass)
            .attachments(&views[1..])
            .width(out.width)
            .height(out.height)
            .layers(1);
        let framebuffer = device.create_framebuffer(&info, None).unwrap();
        chain.views.extend(views);
        chain.framebuffers.push(framebuffer);

        let layouts = [chain.set_layout];
        let info = vk::DescriptorSetAllocateInfo::default().descriptor_pool(chain.pool).set_layouts(&layouts);
        let sets = device.allocate_descriptor_sets(&info).unwrap();
        let picture = [vk::DescriptorImageInfo {
            sampler: chain.sampler,
            image_view: views[0],
            image_layout: Layout::SHADER_READ_ONLY_OPTIMAL,
        }];
        let write = vk::WriteDescriptorSet::default()
            .dst_set(sets[0])
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(&picture);
        device.update_descriptor_sets(&[write], &[]);

        let area = vk::Rect2D { extent: vk::Extent2D { width: out.width, height: out.height }, ..Default::default() };
        let whole =
            vk::Viewport { width: out.width as f32, height: out.height as f32, max_depth: 1.0, ..Default::default() };
        let info =
            vk::RenderPassBeginInfo::default().render_pass(chain.pass).framebuffer(framebuffer).render_area(area);
        let graphics = vk::PipelineBindPoint::GRAPHICS;
        device.cmd_begin_render_pass(commands, &info, vk::SubpassContents::INLINE);
        device.cmd_bind_pipeline(commands, graphics, chain.pipeline);
        device.cmd_bind_descriptor_sets(commands, graphics, chain.layout, 0, &sets, &[]);
        device.cmd_set_viewport(commands, 0, &[whole]);
        device.cmd_set_scissor(commands, 0, &[area]);
        device.cmd_draw(commands, 3, 1, 0, 0);
        device.cmd_end_render_pass(commands);
    }
    // Told once, and the picture is there all the same.
    give("not a mistake: every frame of the stand-in says this".to_owned())
}
unsafe extern "C" fn free_chain(chain: *mut Handle) -> Handle {
    // SAFETY: as in the header, and the GPU is done with it.
    unsafe {
        let chain = take::<Chain>(chain);
        let device = &chain.device;
        chain.framebuffers.iter().for_each(|&framebuffer| device.destroy_framebuffer(framebuffer, None));
        chain.views.iter().for_each(|&view| device.destroy_image_view(view, None));
        device.destroy_pipeline(chain.pipeline, None);
        device.destroy_descriptor_pool(chain.pool, None);
        device.destroy_pipeline_layout(chain.layout, None);
        device.destroy_descriptor_set_layout(chain.set_layout, None);
        device.destroy_sampler(chain.sampler, None);
        device.destroy_render_pass(chain.pass, None);
    }
    Handle::NULL
}
fn use_stand_in() {
    let _ = LOADED.set(Library {
        create_preset,
        free_preset,
        create_chain,
        frame,
        free_chain,
        write_error,
        free_error,
        free_string,
    });
    *SEEN.lock() = Seen::default();
}

/// A folder, gone at the end.
struct Folder(PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
/// The fields go in this order.
struct Bench {
    renderer: VulkanRenderer,
    memory: Arc<GuestMemory>,
    source: FrameSource,
    folder: Folder,
    _alone: parking_lot::MutexGuard<'static, ()>,
}
type Rgb = [u8; 3];
fn drawn(screen: u8, x: u32, y: u32) -> Rgb {
    [(x * 7 + y * 3) as u8, ((y * 5) ^ x) as u8, 40 + 80 * screen]
}
fn swapped([r, g, b]: Rgb) -> Rgb {
    [b, r, g]
}
impl Bench {
    fn new() -> Option<Self> {
        let alone = ONE_BLIT_HELPER.lock();
        kept_device()?;
        let folder = Folder(std::env::temp_dir().join(format!("cal3ds-shader-preset-{}", std::process::id())));
        std::fs::create_dir_all(&folder.0).unwrap();
        let memory = GuestMemory::new(false).unwrap();
        let mut screens = [FramebufferConfig::default(); 2];
        for (screen, (addr, length)) in [(PAddr(0x1800_0000), 400), (PAddr(0x1810_0000), 320)].into_iter().enumerate() {
            screens[screen].set_width(240);
            screens[screen].set_height(length);
            screens[screen].set_stride(240 * 4);
            screens[screen].set_address_left1(addr);
            // The console keeps its pictures turned: a row of memory goes up the screen.
            let pixel = |at: u32| {
                let [r, g, b] = drawn(screen as u8, at / 240, 239 - at % 240);
                [255, b, g, r]
            };
            let bytes: Vec<u8> = (0..length * 240).flat_map(pixel).collect();
            assert!(memory.write_phys(addr, &bytes));
        }
        let parts = VulkanParts {
            memory: memory.clone(),
            settings: Self::settings("", false),
            pacing: Arc::default(),
            liveness: Arc::default(),
            dirs: Arc::new(UserDirs::new(folder.0.clone())),
            title_id: 1,
            window: None,
            driver: None,
        };
        let renderer = VulkanRenderer::new(parts).unwrap();
        let source = FrameSource { screens, lcd: LcdRegs::default(), vblank: 1 };
        Some(Self { renderer, memory, source, folder, _alone: alone })
    }
    fn settings(preset: &str, upright: bool) -> Arc<Settings> {
        Arc::new(Settings {
            shader_preset: preset.into(),
            upright_screen: upright,
            filter_mode: false,
            stand_in_shaders: StandInShaders::Off,
            use_disk_shader_cache: false,
            renderer_debug: true,
            ..Default::default()
        })
    }
    fn set(&mut self, preset: &str, upright: bool) {
        self.renderer.apply_settings(&Self::settings(preset, upright));
    }
    fn shot(&mut self, width: u32, height: u32) -> Screenshot {
        let (send, shot) = mpsc::channel();
        self.renderer.screenshot(width, height, Box::new(move |shot| send.send(shot).unwrap()));
        let pica = PicaCore::new(self.memory.clone());
        self.renderer.present(&self.memory, &pica.state, &self.source);
        shot.recv().unwrap()
    }
    fn finish(self) {
        drop(self);
        assert_no_misuse();
    }
}
fn at(shot: &Screenshot, x: u32, y: u32) -> Rgb {
    let at = (y * shot.width + x) as usize * 4;
    shot.rgba[at..at + 3].try_into().unwrap()
}
/// The usual layout, `scale` times 400x480, with every colour of a screen changed.
fn check(shot: &Screenshot, scale: u32, change: fn(Rgb) -> Rgb) {
    assert_eq!((shot.width, shot.height), (400 * scale, 480 * scale));
    for (x, y) in (0..shot.height).flat_map(|y| (0..shot.width).map(move |x| (x, y))) {
        let wanted = match (x / scale, y / scale) {
            (x, y @ 0..240) => change(drawn(0, x, y)),
            (x @ 40..360, y) => change(drawn(1, x - 40, y - 240)),
            _ => [0; 3],
        };
        assert_eq!(at(shot, x, y), wanted, "{x} {y}");
    }
}

#[test]
fn a_preset_goes_over_both_screens() {
    let Some(mut bench) = Bench::new() else { return };
    use_stand_in();
    check(&bench.shot(400, 480), 1, |rgb| rgb);
    assert_eq!(SEEN.lock().presets, 0);

    bench.set("swap.slangp", false);
    let shot = bench.shot(400, 480);
    check(&shot, 1, swapped);
    bench.shot(400, 480);
    // At the size that the screens are shown at, from their own.
    check(&bench.shot(800, 960), 2, swapped);
    {
        let seen = SEEN.lock();
        assert_eq!((seen.presets, seen.chains), (2, 2));
        let sizes = |image: ImageHandle| (image.width, image.height);
        let frames: Vec<_> =
            seen.frames.iter().map(|&(_, frame, image, out)| (frame, sizes(image), sizes(out))).collect();
        let (top, bottom) = ((400, 240), (320, 240));
        let wanted = [
            [(0, top, top), (0, bottom, bottom)],
            [(1, top, top), (1, bottom, bottom)],
            [(2, top, (800, 480)), (2, bottom, (640, 480))],
        ];
        assert_eq!(frames, wanted.concat());
        // Each screen keeps its chain and its images for as long as the size is the same.
        assert_ne!(seen.frames[0].0, seen.frames[1].0);
        assert_eq!((seen.frames[0].0, seen.frames[1].0), (seen.frames[4].0, seen.frames[5].0));
        assert_eq!((seen.frames[0].2, seen.frames[0].3), (seen.frames[2].2, seen.frames[2].3));
        assert_eq!(seen.frames[0].2, seen.frames[4].2);
        assert_eq!(seen.frames[0].3.format, OUTPUT_FORMAT);
    }

    // On a device that is held upright, the preset reads the screen as it lies on the display.
    bench.set("swap.slangp", true);
    let upright = bench.shot(480, 400);
    for (x, y) in (0..400).flat_map(|y| (0..480).map(move |x| (x, y))) {
        assert_eq!(at(&upright, x, y), at(&shot, 399 - y, x), "{x} {y}");
    }
    {
        let seen = SEEN.lock();
        let (_, frame, image, _) = seen.frames[6];
        assert_eq!((frame, image.width, image.height), (3, 240, 400));
        // The same preset is not loaded again.
        assert_eq!((seen.chains, seen.alive), (2, 2));
    }

    bench.set("", false);
    check(&bench.shot(400, 480), 1, |rgb| rgb);
    assert_eq!(SEEN.lock().alive, 0);
    bench.set("swap.slangp", false);
    bench.shot(400, 480);
    // A new one begins with the first frame.
    assert_eq!(SEEN.lock().frames.last().unwrap().1, 0);
    bench.finish();
    assert_eq!(SEEN.lock().alive, 0);
}

#[test]
fn a_preset_that_fails_leaves_the_screens_alone() {
    let Some(mut bench) = Bench::new() else { return };
    use_stand_in();
    // Not there, gone at the second look, and a mistake in the shaders of the second chain.
    for (name, presets, chains) in [("missing.slangp", 1, 0), ("half.slangp", 2, 0), ("broken.slangp", 2, 2)] {
        *SEEN.lock() = Seen::default();
        bench.set(name, false);
        check(&bench.shot(400, 480), 1, |rgb| rgb);
        let seen = SEEN.lock();
        assert_eq!((seen.presets, seen.chains, seen.frames.len(), seen.alive), (presets, chains, 0, 0), "{name}");
    }
    bench.finish();
}

#[test]
fn what_cannot_run() {
    let _alone = ONE_BLIT_HELPER.lock();
    let Some(device) = kept_device() else { return };
    use_stand_in();
    let mut gfx = Gfx::new(device);
    let format = vk::Format::B8G8R8A8_UNORM;
    let error = ShaderPreset::load(&mut gfx, Path::new("missing.slangp"), format).err();
    assert_eq!(error.as_deref(), Some("nothing at missing.slangp"));
    assert!(ShaderPreset::load(&mut gfx, Path::new("a\0b"), format).is_err());

    let mut preset = ShaderPreset::load(&mut gfx, Path::new("swap.slangp"), format).unwrap();
    assert_eq!(preset.run(&mut gfx, 0, 8, 8), None, "nothing was drawn for it");
    let (_, first) = preset.source(&mut gfx, 0, 4, 4);
    assert_eq!(preset.source(&mut gfx, 0, 4, 4).1, first);
    assert_eq!(preset.run(&mut gfx, 0, 0, 8), None);
    assert_eq!(preset.run(&mut gfx, 0, 8, 0), None);
    assert_eq!(preset.run(&mut gfx, 1, 8, 8), None);
    assert_eq!(preset.run(&mut gfx, 2, 8, 8), None);
    gfx.finish();
    drop(preset);
    assert!(SEEN.lock().frames.is_empty());
    assert_eq!(SEEN.lock().alive, 0);
    assert_no_misuse();
}

/// With librashader itself, where the system finds it. By itself, as the other tests put the stand-in in its place:
/// `cargo test -p cal3ds-vulkan librashader_itself -- --ignored`
#[test]
#[ignore = "needs librashader, which is no part of this repository"]
fn librashader_itself() {
    let Some(mut bench) = Bench::new() else { return };
    let folder = bench.folder.0.clone();
    let shader = "#version 450
layout(push_constant) uniform Push { vec4 SourceSize; } params;
layout(std140, set = 0, binding = 0) uniform UBO { mat4 MVP; } global;
#pragma stage vertex
layout(location = 0) in vec4 Position;
layout(location = 1) in vec2 TexCoord;
layout(location = 0) out vec2 vTexCoord;
void main() { gl_Position = global.MVP * Position; vTexCoord = TexCoord; }
#pragma stage fragment
layout(location = 0) in vec2 vTexCoord;
layout(location = 0) out vec4 FragColor;
layout(set = 0, binding = 2) uniform sampler2D Source;
void main() { FragColor = vec4(texture(Source, vTexCoord).brg, params.SourceSize.x > 0.0 ? 1.0 : 0.0); }
";
    std::fs::write(folder.join("swap.slang"), shader).unwrap();
    std::fs::write(folder.join("swap.slangp"), "shaders = 1\nshader0 = swap.slang\nfilter_linear0 = false\n").unwrap();
    let preset = |name: &str| folder.join(name).to_str().unwrap().to_owned();
    assert_eq!(Library::get().err(), None);
    bench.set(&preset("missing.slangp"), false);
    check(&bench.shot(400, 480), 1, |rgb| rgb);
    bench.set(&preset("swap.slangp"), false);
    // More frames than there may be in flight.
    for _ in 0..8 {
        check(&bench.shot(400, 480), 1, swapped);
    }
    check(&bench.shot(800, 960), 2, swapped);
    bench.finish();
}
