// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-renderer`: RendererVulkan: screen composition, upscalers, layouts, screenshots.
//!
//! Composes the two screens into the windows, and into pictures for screenshots and videos.
//!
//! - `compose` works out what is drawn where, and with which pipeline: layouts, 3D modes, scaling, the cursor. It calls
//!   no Vulkan.
//! - `painter` has the pipelines, the user's post-processing shaders among them, and records what `compose` says as one
//!   command.
//! - `report` is for the log.
//!
//! The shaders are `vulkan_present*` and `vulkan_cursor*` in `shaders/`. How wide the picture for the top screen is drawn
//! (`UpdateWideFactor`) is up to `Gpu`.

mod compose;
mod painter;
mod report;

use crate::device::Image;
use crate::present::{COLOUR, PresentWindow};
use crate::rasterizer::{ScreenImage, VulkanRasterizer};
use crate::shader_preset::ShaderPreset;
use crate::{Device, Gfx, TextureRuntime};
use ash::vk;
use cal3ds_api::Settings;
use cal3ds_api::gpu::Screenshot;
use cal3ds_api::host::{Display, NativeWindow};
use cal3ds_api::pacing::Pacing;
use cal3ds_api::settings::StereoRenderOption;
use cal3ds_common::files::{UserDirs, UserPath};
use cal3ds_common::hitch_tracker;
use cal3ds_common::math::Rect;
use cal3ds_mem::GuestMemory;
use cal3ds_pica::regs::{FramebufferConfig, PixelFormat as GpuFormat};
use cal3ds_pica::{PicaState, Rasterizer};
use cal3ds_video::custom_textures::TexturePack;
use cal3ds_video::frame_liveness::FrameLiveness;
use cal3ds_video::frame_output::{EmulationTimes, FrameState, shader_preset_folder};
use cal3ds_video::layout::FramebufferLayout;
use cal3ds_video::renderer::{FrameSource, Renderer};
use cal3ds_video::surface::PixelFormat;
use compose::{DrawInfo, Plan, Scene, ScreenDraw, pipeline};
use painter::{Canvas, CanvasTarget, LOG, Painter, colour_view, copy_to_host};
use report::{Report, WindowFigures};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

type FrameSink = Box<dyn FnMut(Screenshot) + Send>;

/// `drop` waits for the GPU and lets the windows go. The rasterizer is the next one, as it has the `Gfx`.
pub struct VulkanRenderer {
    rasterizer: VulkanRasterizer,
    windows: [Option<PresentWindow>; 2],
    second_visible: bool,
    preset: Option<ShaderPreset>,
    /// The one that was loaded, or failed.
    preset_name: String,
    state: FrameState,

    painter: Painter,
    /// Left and right eye of the top screen, and the bottom screen, as they are drawn now.
    screens: [ScreenImage; 3],
    textures: [Option<OwnTexture>; 3],
    /// Screens whose picture nobody has, for saying so once.
    missing: [bool; 3],

    settings: Arc<Settings>,
    pacing: Arc<Pacing>,
    dirs: Arc<UserDirs>,
    title_id: u64,
    /// The last frame, for showing it again.
    source: Option<FrameSource>,
    /// Frame of the game that was shown last, for [`Settings::use_skip_duplicate_frames`].
    shown_game_frame: Option<u64>,
    image_period: Duration,
    cursor: Option<[f32; 2]>,
    /// A video keeps the size that it began with.
    sink: Option<(FramebufferLayout, FrameSink)>,
    /// The last submission before the game's last frame.
    previous_game_frame_tick: u64,
    report: Report,
}

/// What the renderer is made from.
pub struct VulkanParts {
    pub memory: Arc<GuestMemory>,
    pub settings: Arc<Settings>,
    pub pacing: Arc<Pacing>,
    pub liveness: Arc<FrameLiveness>,
    pub dirs: Arc<UserDirs>,
    pub title_id: u64,
    /// `None` draws without showing anything.
    pub window: Option<NativeWindow>,
    pub driver: Option<Arc<libloading::Library>>,
}

/// A screen's own image, for a colour that fills it and for a picture that nobody has.
struct OwnTexture {
    device: Arc<Device>,
    image: Image,
    view: vk::ImageView,
    /// As the registers say.
    size: [u32; 2],
    format: GpuFormat,
}
impl Drop for OwnTexture {
    fn drop(&mut self) {
        // SAFETY: the owner has waited for the GPU.
        unsafe { self.device.raw.destroy_image_view(self.view, None) };
        self.device.destroy_image(std::mem::take(&mut self.image));
    }
}

impl VulkanRenderer {
    /// The window has the size of the first [`Renderer::resize`].
    pub fn new(parts: VulkanParts) -> Result<Self, String> {
        let device = Device::new(parts.window.as_ref(), parts.driver.clone(), &parts.settings)?;
        Self::with_device(&device, parts)
    }
    fn with_device(device: &Arc<Device>, parts: VulkanParts) -> Result<Self, String> {
        let VulkanParts { memory, settings, pacing, liveness, dirs, title_id, window, driver: _ } = parts;
        let mut gfx = Gfx::new(device);
        let window = window
            .map(|window| PresentWindow::new(&mut gfx, Display::Primary, window, &settings, pacing.clone()))
            .transpose()
            .map_err(|error| format!("The window cannot be drawn into: {error}"))?;
        let format = window.as_ref().map_or(vk::Format::R8G8B8A8_UNORM, PresentWindow::format);
        let frames = window.as_ref().map_or(2, PresentWindow::image_count);
        let painter = Painter::new(&gfx, format, device.features.dynamic_image_index);
        // The rasterizer gives the driver guest memory, which that takes only without an open descriptor.
        memory.close_backing_descriptor();
        let runtime = TextureRuntime::new(gfx, &settings, frames);
        let rasterizer = VulkanRasterizer::new(runtime, memory, liveness, dirs.clone(), &settings, title_id);
        let mut new = Self {
            rasterizer,
            windows: [window, None],
            second_visible: true,
            preset: None,
            preset_name: String::new(),
            state: FrameState::new(),
            painter,
            screens: Default::default(),
            textures: Default::default(),
            missing: [false; 3],
            settings,
            pacing,
            dirs,
            title_id,
            source: None,
            shown_game_frame: None,
            image_period: Duration::ZERO,
            cursor: None,
            sink: None,
            previous_game_frame_tick: 0,
            report: Report::default(),
        };
        new.load_shaders();
        if new.settings.custom_textures || new.settings.dump_textures {
            new.load_texture_pack(new.settings.preload_textures);
        }
        Ok(new)
    }

    /// Where the pointer is on the bottom screen, in pixels of the main window from that screen's corner. `None` hides it.
    pub fn set_cursor(&mut self, at: Option<[f32; 2]>) {
        self.cursor = at;
    }

    fn load_texture_pack(&mut self, preload: bool) {
        let settings = &self.settings;
        let pack = (settings.custom_textures || settings.dump_textures).then(|| {
            let pack = TexturePack::load(&self.dirs, self.title_id, settings);
            if settings.custom_textures && preload {
                pack.preload(&AtomicBool::new(false), &|_, _, _, _| {});
            }
            Arc::new(pack)
        });
        self.rasterizer.cache.set_texture_pack(pack);
    }
    /// The user's post-processing shaders and the shader preset, where the settings name others.
    fn load_shaders(&mut self) {
        let gfx = &mut self.rasterizer.runtime.gfx;
        let folder = self.dirs.path(UserPath::Shader);
        self.painter.load_custom(gfx, &self.settings, &folder);
        let name = &self.settings.shader_preset;
        if *name == self.preset_name {
            return;
        }
        self.preset_name.clone_from(name);
        // What is on its way to the GPU may still run the one before.
        gfx.finish();
        self.preset = None;
        if !name.is_empty() {
            let path = shader_preset_folder(&folder).join(name);
            self.preset = ShaderPreset::load(gfx, &path, self.painter.format)
                .inspect_err(|error| log::error!(target: LOG, "Shader preset {}: {error}", path.display()))
                .ok();
        }
    }

    /// The images of the screens for this frame.
    fn prepare_screens(&mut self, source: &FrameSource) {
        for index in 0..3 {
            let which = usize::from(index == 2);
            let config = &source.screens[which];
            let fill = [source.lcd.color_fill_top(), source.lcd.color_fill_bottom()][which];
            if fill.is_enabled() {
                // In the C++ there may be no image yet, when some 3GX plugins fill the screens, and nothing is drawn then.
                if self.textures[index].is_none() {
                    self.make_texture(index, config);
                }
                let texture = self.textures[index].as_ref().expect("just made");
                // The rest stays as it was: the game's picture comes back in the same place.
                (self.screens[index].view, self.screens[index].image) = (texture.view, vk::Image::null());
                let [r, g, b] = fill.to_rgb().map(|value| f32::from(value) / 255.0);
                let image = texture.image.handle;
                clear_image(&mut self.rasterizer.runtime.gfx, image, vk::ImageLayout::GENERAL, [r, g, b, 1.0]);
                continue;
            }
            let size = [config.width(), config.height()];
            let is_like = |own: &OwnTexture| own.size == size && own.format == config.color_format();
            if !self.textures[index].as_ref().is_some_and(is_like) {
                self.make_texture(index, config);
            }
            self.load_screen(index, config);
        }
    }
    fn load_screen(&mut self, index: usize, config: &FramebufferConfig) {
        // The other eye's picture only if there are two of them.
        let right = index == 1 && !config.address_right1().is_null() && !config.address_right2().is_null();
        let addr = match (config.active_fb() == 0, right) {
            (true, false) => config.address_left1(),
            (true, true) => config.address_right1(),
            (false, false) => config.address_left2(),
            (false, true) => config.address_right2(),
        };
        let format = PixelFormat::of_gpu(config.color_format().0);
        // The C++ stops where these do not hold.
        let stride = (format != PixelFormat::Invalid)
            .then(|| (config.stride(), config.color_format().bytes_per_pixel()))
            .filter(|(stride, bytes)| stride.is_multiple_of(4 * bytes))
            .map(|(stride, bytes)| stride / bytes);
        let image = stride.and_then(|stride| self.rasterizer.screen_image(config, addr, stride));
        let missing = image.is_none();
        if missing && !self.missing[index] {
            log::error!(
                target: LOG,
                "Nothing to show on screen {index}: {}x{} at {:08X}, format {:#X}, {} bytes a row",
                config.width(),
                config.height(),
                addr.0,
                config.format(),
                config.stride()
            );
        }
        self.missing[index] = missing;
        self.screens[index] = image.unwrap_or_else(|| {
            let texture = self.textures[index].as_ref().expect("made before");
            ScreenImage {
                view: texture.view,
                width: texture.size[0],
                height: texture.size[1],
                texcoords: Rect { left: 0.0, top: 0.0, right: 1.0, bottom: 1.0 },
                ..Default::default()
            }
        });
    }
    /// A black image as large as the registers say.
    fn make_texture(&mut self, index: usize, config: &FramebufferConfig) {
        let gfx = &mut self.rasterizer.runtime.gfx;
        if self.textures[index].is_some() {
            gfx.finish();
            self.textures[index] = None;
        }
        let device = gfx.device.clone();
        let size = [config.width(), config.height()];
        let guest = match PixelFormat::of_gpu(config.color_format().0) {
            PixelFormat::Invalid => PixelFormat::Rgba8,
            format => format,
        };
        let format = device.format(guest).native;
        // Registers that are not set up yet say anything.
        let [width, height] = size.map(|side| side.clamp(1, 4096));
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D { width, height, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST);
        let made = device.create_image(&info).and_then(|image| {
            let view = colour_view(&device, image.handle, format)?;
            Ok(OwnTexture { device: device.clone(), image, view, size, format: config.color_format() })
        });
        let texture =
            made.unwrap_or_else(|error| crate::scheduler::fatal("Failed allocating a screen's texture", error));
        clear_image(gfx, texture.image.handle, vk::ImageLayout::UNDEFINED, [0.0, 0.0, 0.0, 1.0]);
        self.textures[index] = Some(texture);
    }

    /// Composes the frame for those windows, and for whoever wants a picture of it. Whether any window got one.
    fn compose(&mut self, source: &FrameSource, displays: &[Display], again: bool) -> bool {
        self.state.requests.background = false;
        if std::mem::take(&mut self.state.requests.shaders) {
            self.load_shaders();
        }
        self.prepare_screens(source);
        if let Some(request) = self.state.requests.screenshot.take()
            && let Some(shot) = self.capture(&request.layout)
        {
            (request.done)(shot);
        }
        // A frame that is only shown again is none of the video.
        if !again && let Some((layout, mut sink)) = self.sink.take() {
            // ponytail: waits for the GPU at each frame of a video. A ring of buffers would not have to.
            if let Some(frame) = self.capture(&layout) {
                sink(frame);
            }
            self.sink = Some((layout, sink));
        }

        let game_frame = self.pacing.game_frames.load(Relaxed);
        if self.settings.use_skip_duplicate_frames && !again && self.shown_game_frame == Some(game_frame) {
            return false;
        }
        // What was drawn for the game is not to wait for an image of the display's.
        self.rasterizer.runtime.gfx.flush(None, None);
        let mut shown = false;
        for &display in displays {
            shown |= self.show(display, source.vblank);
        }
        if shown {
            self.shown_game_frame = Some(game_frame);
        }
        shown
    }
    fn show(&mut self, display: Display, vblank: u64) -> bool {
        let index = display as usize;
        let Some(layout) = self.state.layouts[index] else { return false };
        let Some(window) = &mut self.windows[index] else { return false };
        if cfg!(target_os = "android") {
            let (custom, presets) = (self.painter.custom(), self.preset.is_some());
            window.set_native_scale(compose::native_scale(&self.settings, &layout, &self.screens, custom, presets));
        }
        let Some(frame) = window.acquire(&mut self.rasterizer.runtime.gfx) else { return false };
        self.draw(&Canvas::of(&frame, index), &layout);
        let window = self.windows[index].as_mut().expect("it was there before");
        window.present(&mut self.rasterizer.runtime.gfx, frame, vblank);
        true
    }
    fn draw(&mut self, canvas: &Canvas, layout: &FramebufferLayout) {
        let presets = self.preset.is_some() && layout.render_3d == StereoRenderOption::Off;
        let of_game = self.screens;
        if presets {
            self.run_presets(canvas.extent, layout);
        }
        let settings = &self.settings;
        let scene = Scene {
            settings,
            layout,
            screens: &self.screens,
            extent: canvas.extent,
            rotation: canvas.rotation,
            custom: self.painter.custom(),
            presets,
            cursor: self.cursor,
        };
        let background = [settings.bg_red, settings.bg_green, settings.bg_blue, 1.0];
        self.painter.paint(&mut self.rasterizer.runtime.gfx, canvas, scene.plan(), &self.screens, background);
        // For the next window and frame.
        self.screens = of_game;
        if presets && let Some(preset) = &mut self.preset {
            preset.end_frame();
        }
    }

    /// Runs the shader preset over the screens that the layout shows, into images of the size they are drawn at, and puts
    /// those in the screens' place.
    fn run_presets(&mut self, frame: vk::Extent2D, layout: &FramebufferLayout) {
        let Some(preset) = &mut self.preset else { return };
        let gfx = &mut self.rasterizer.runtime.gfx;
        // The passes of the preset are render passes of their own.
        gfx.end_pass();
        let scale = compose::output_scale(frame, layout);
        let of_game = self.screens;
        let eye = self.settings.mono_render_option as usize;
        for (number, screen, place) in [(0, eye, layout.top), (1, 2, layout.bottom)] {
            let (Some(place), image) = (place, &of_game[screen]) else { continue };
            if image.image == vk::Image::null() {
                continue;
            }
            // The screen's own pixels, upright: the image's width lies along the shown screen's height where the console's
            // image lies on its side.
            let [rows, columns] = compose::own_pixels(image).map(|side| side.round() as u32);
            let (width, height) = if layout.is_rotated { (columns, rows) } else { (rows, columns) };
            if width == 0 || height == 0 {
                continue;
            }
            let (pass, framebuffer) = preset.source(gfx, number, width, height);
            // Drawn as the screen is drawn into the frame, at its own pixels.
            let canvas = Canvas {
                target: CanvasTarget::Framebuffer(framebuffer),
                pass,
                pass_uncleared: pass,
                extent: vk::Extent2D { width, height },
                rotation: 0,
                window: None,
            };
            let whole = [0.0, 0.0, width as f32, height as f32];
            let draw = ScreenDraw {
                vertices: compose::screen_vertices(&image.texcoords, whole, layout.is_rotated),
                pipeline: pipeline::PLAIN,
                info: DrawInfo {
                    modelview: compose::orthographic(width, height, 0),
                    screen_left: screen as i32,
                    screen_right: screen as i32,
                    ..Default::default()
                },
                filtered: false,
                opacity: 1.0,
            };
            let plan = Plan { clears: Some(Vec::new()), draws: vec![draw], ..Default::default() };
            self.painter.paint(gfx, &canvas, plan, &of_game, [0.0; 4]);

            // Then the preset, at the size that the screen is shown at.
            let [width, height] = [place.width(), place.height()].map(|side| (side as f32 * scale).round() as u32);
            if let Some(view) = preset.run(gfx, number, width, height) {
                let texcoords = Rect { left: 0.0, top: 0.0, right: 1.0, bottom: 1.0 };
                self.screens[screen] =
                    ScreenImage { view, width, height, texcoords, upright: true, ..Default::default() };
            }
        }
    }

    /// A picture of the screens. `None` if there is no memory for it, which is in the log.
    fn capture(&mut self, layout: &FramebufferLayout) -> Option<Screenshot> {
        self.capture_turned(layout, layout.width, layout.height, 0)
    }
    /// With the size and the turn that a window's frame may have.
    fn capture_turned(
        &mut self,
        layout: &FramebufferLayout,
        width: u32,
        height: u32,
        rotation: u32,
    ) -> Option<Screenshot> {
        let extent = vk::Extent2D { width, height };
        let size = width as usize * height as usize * 4;
        let device = self.rasterizer.runtime.gfx.device.clone();
        let failed = |error| log::error!(target: LOG, "No picture of {width}x{height}: {error}");
        let (offscreen, canvas) = self.painter.offscreen(extent).map_err(failed).ok()?;
        let info = vk::BufferCreateInfo::default().size(size as u64).usage(vk::BufferUsageFlags::TRANSFER_DST);
        let buffer = device.create_buffer(&info, true).map_err(failed).ok()?;

        self.draw(&Canvas { rotation, ..canvas }, layout);
        let gfx = &mut self.rasterizer.runtime.gfx;
        copy_to_host(gfx, offscreen.image.handle, extent, buffer.handle);
        gfx.finish();

        let bytes = buffer.memory.as_ref().and_then(|memory| memory.mapped_slice()).expect("made for the host");
        let mut rgba = bytes[..size].to_vec();
        let swapped = self.painter.format == vk::Format::B8G8R8A8_UNORM;
        for pixel in rgba.as_chunks_mut::<4>().0 {
            if swapped {
                pixel.swap(0, 2);
            }
            // What the game left there is of no meaning on a screen.
            pixel[3] = 255;
        }
        device.destroy_buffer(buffer);
        Some(Screenshot { width, height, rgba })
    }

    fn report(&mut self) {
        let times = self.windows.each_ref().map(|window| window.as_ref().map(PresentWindow::take_copy_time));
        self.report.add_times(self.painter.take_times(), times.map(Option::unwrap_or_default));
        let changes = self.rasterizer.take_fragment_shader_changes();
        let lookups = self.rasterizer.take_lighting_lookups();
        let gfx = &mut self.rasterizer.runtime.gfx;
        self.report.add_counts(&gfx.take_switch_counts(), &changes, &lookups);
        for sum in gfx.passes.take_pass_times() {
            // Where depth is drawn first goes by these.
            gfx.depth_first.note_pass_time(&sum);
            self.report.add_pass(&sum);
        }
        gfx.passes.count_fragments(hitch_tracker::is_enabled());

        let now = Instant::now();
        if !self.report.vblank(now) {
            return;
        }
        let shown = [true, self.second_visible];
        let mut windows = self.windows.iter().zip(shown).map(|(window, shown)| {
            let window = window.as_ref().filter(|_| shown)?;
            Some(WindowFigures { extent: window.extent(), late: window.take_late_images() })
        });
        let windows = [windows.next().flatten(), windows.next().flatten()];
        let settings = &self.settings;
        let drawn_at = format!(
            "scale {}x, upscaling {} at {}%",
            self.state.resolution_scale(settings).factor(),
            settings.screen_upscaling as u32,
            settings.screen_upscaling_sharpness
        );
        for line in self.report.lines(now, windows, &drawn_at) {
            log::info!(target: LOG, "{line}");
        }
    }

    /// The painter draws into images of one format.
    fn open_window(&mut self, display: Display, window: NativeWindow) {
        let gfx = &mut self.rasterizer.runtime.gfx;
        let new = match PresentWindow::new(gfx, display, window, &self.settings, self.pacing.clone()) {
            Ok(new) => new,
            Err(error) => return log::error!(target: LOG, "The {display:?} window cannot be drawn into: {error}"),
        };
        let format = new.format();
        if format != self.painter.format {
            if self.windows.iter().flatten().any(|other| other.format() != format) {
                return log::error!(target: LOG, "The {display:?} window has another format ({format:?}) than the other");
            }
            gfx.finish();
            self.painter = Painter::new(gfx, format, gfx.device.features.dynamic_image_index);
            self.preset = None;
            self.preset_name.clear();
            self.load_shaders();
        }
        self.windows[display as usize] = Some(new);
        self.size_windows();
        if display == Display::Primary {
            self.set_image_period(self.image_period);
        }
    }
    fn size_windows(&mut self) {
        for (window, layout) in self.windows.iter_mut().zip(&self.state.layouts) {
            if let (Some(window), Some(layout)) = (window, layout) {
                window.resize(layout.width, layout.height);
            }
        }
    }
}

impl Renderer for VulkanRenderer {
    fn rasterizer(&mut self) -> &mut dyn Rasterizer {
        &mut self.rasterizer
    }
    fn present(&mut self, _: &GuestMemory, _: &PicaState, source: &FrameSource) {
        self.source = Some(*source);
        // A video has a frame for every VBlank, also where the windows go without.
        let due = self.state.should_present();
        if due || self.sink.is_some() {
            // The second window exists on Android also without a second screen. It sits on a hidden display then, where
            // drawing and presenting every frame would be wasted work.
            let displays = [Display::Primary, Display::Secondary];
            let shown = match (due, self.second_visible) {
                (false, _) => &[],
                (true, false) => &displays[..1],
                (true, true) => &displays[..],
            };
            if !self.compose(source, shown, false) {
                self.rasterizer.runtime.gfx.finish();
            }
        } else {
            // Nothing to show, but the GPU can start on what was drawn so far.
            self.rasterizer.runtime.gfx.flush(None, None);
        }
        if let Some(window) = &self.windows[0] {
            window.publish_pacing();
        }
        let (top, bottom) =
            (self.state.resolution_scale(&self.settings), self.state.bottom_resolution_scale(&self.settings));
        self.rasterizer.cache.set_scales(top, bottom);
        self.rasterizer.tick_frame(&source.screens);
        self.report();
    }
    /// The emulation does not wait for the render thread at every VBlank, which would hold the GPU up with it. It may be one
    /// frame of the game ahead of what the GPU has finished: the GPU then always has the next frame to go on with, and what
    /// is on the screen is no older than it has to be. So this limit is there whatever the setting says.
    fn end_frame(&mut self, vblank: u64, times: &EmulationTimes) {
        let gfx = &mut self.rasterizer.runtime.gfx;
        let previous = &mut self.previous_game_frame_tick;
        self.state.wait_for_gpu(times.game_frames, true, &self.settings, || {
            if *previous != 0 {
                gfx.wait(*previous);
            }
            *previous = gfx.scheduler.ticks().current() - 1;
        });
        // Always measured, for the log.
        let busy = gfx.scheduler.take_gpu_time(true);
        self.report.busy += busy.unwrap_or_default();
        let busy = busy.filter(|_| self.state.wants_gpu_time(&self.settings));
        self.state.govern_resolution(Instant::now(), busy, times, &self.settings);
        self.state.end_frame(vblank);
    }
    fn frame_state(&mut self) -> Option<&mut FrameState> {
        Some(&mut self.state)
    }
    fn set_window(&mut self, display: Display, window: Option<NativeWindow>) {
        match (&mut self.windows[display as usize], window) {
            (Some(kept), window) => kept.set_window(window),
            (None, Some(window)) => self.open_window(display, window),
            (None, None) => {}
        }
    }
    fn resize(&mut self, display: Display, width: u32, height: u32, portrait: bool) {
        if display == Display::Primary {
            self.state.portrait = portrait;
        }
        self.state.resize(display, width, height, &self.settings);
        self.size_windows();
    }
    fn set_visible(&mut self, display: Display, visible: bool) {
        // Nothing is asked for the main window: one that cannot be drawn into gives no frame.
        if display == Display::Secondary {
            self.second_visible = visible;
        }
    }
    fn redraw(&mut self, display: Display) {
        if let Some(source) = self.source {
            self.compose(&source, &[display], true);
        }
    }
    /// With the next image that is composed, laid out as the main window.
    fn screenshot(&mut self, width: u32, height: u32, done: Box<dyn FnOnce(Screenshot) + Send>) {
        let portrait = self.state.portrait;
        let layout = FramebufferLayout::from_settings(Display::Primary, width, height, portrait, &self.settings);
        self.state.request_screenshot(layout, done);
    }
    fn set_frame_sink(&mut self, sink: Option<FrameSink>) {
        let scale = self.state.resolution_scale(&self.settings).rounded_up().max(1);
        self.sink = sink.map(|sink| (FramebufferLayout::from_scale(scale, false, false, &self.settings), sink));
    }
    fn apply_settings(&mut self, settings: &Arc<Settings>) {
        let pack =
            |settings: &Settings| (settings.custom_textures, settings.dump_textures, settings.async_custom_loading);
        let pack_changed = pack(settings) != pack(&self.settings);
        self.settings = settings.clone();
        self.state.apply_settings(settings);
        self.windows.iter_mut().flatten().for_each(|window| window.apply_settings(settings));
        self.size_windows();
        if pack_changed {
            self.load_texture_pack(false);
        }
    }
    fn set_title(&mut self, title_id: u64) {
        self.title_id = title_id;
        self.load_texture_pack(self.settings.preload_textures);
    }
    fn refresh_period(&self) -> Duration {
        self.windows[0].as_ref().map_or(Duration::ZERO, PresentWindow::refresh_period)
    }
    fn set_image_period(&mut self, period: Duration) {
        self.image_period = period;
        if let Some(window) = &mut self.windows[0] {
            window.set_image_period(period);
        }
    }
    fn last_gpu_time(&self) -> Duration {
        self.state.figures().last_gpu_time()
    }
    fn want_gpu_time(&mut self, on: bool) {
        self.state.figures().want_gpu_time(on);
    }
    fn wait_idle(&mut self) {
        self.rasterizer.runtime.gfx.finish();
        self.windows.iter_mut().flatten().for_each(PresentWindow::wait_idle);
    }
}
impl Drop for VulkanRenderer {
    fn drop(&mut self) {
        // What is recorded for the windows is through with them then.
        self.rasterizer.runtime.gfx.finish();
        self.windows = [None, None];
        self.preset = None;
    }
}

/// Fills an image that is sampled by the shaders for the screens, and leaves it as they need it.
fn clear_image(gfx: &mut Gfx, image: vk::Image, before: vk::ImageLayout, colour: [f32; 4]) {
    gfx.end_pass();
    gfx.scheduler.record(move |raw, commands| {
        use vk::{AccessFlags as Access, ImageLayout as Layout, PipelineStageFlags as Stage};
        let barrier = |from: (Access, Layout), to: (Access, Layout)| {
            vk::ImageMemoryBarrier::default()
                .src_access_mask(from.0)
                .old_layout(from.1)
                .dst_access_mask(to.0)
                .new_layout(to.1)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image)
                .subresource_range(COLOUR)
        };
        let filled = (Access::TRANSFER_WRITE, Layout::TRANSFER_DST_OPTIMAL);
        let read = Access::SHADER_READ;
        let first = barrier((read, before), filled);
        let last = barrier(filled, (read, Layout::GENERAL));
        let colour = vk::ClearColorValue { float32: colour };
        let by_region = vk::DependencyFlags::BY_REGION;
        // SAFETY: an image in that layout that can be written by transfers, outside of a pass.
        unsafe {
            raw.cmd_pipeline_barrier(commands, Stage::FRAGMENT_SHADER, Stage::TRANSFER, by_region, &[], &[], &[first]);
            raw.cmd_clear_color_image(commands, image, filled.1, &colour, &[COLOUR]);
            raw.cmd_pipeline_barrier(commands, Stage::TRANSFER, Stage::FRAGMENT_SHADER, by_region, &[], &[], &[last]);
        }
    });
}

#[cfg(test)]
mod tests;
