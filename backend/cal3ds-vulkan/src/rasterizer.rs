// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer`: RasterizerVulkan: draw orchestration, vertex paths, texture sync, accelerated transfers.
//!
//! What the emulation asks of the renderer: draws, and what is done with memory that surfaces have. The optional tricks
//! are in `clear_substitution`, `depth_first`, `list_results` and `stand_in`.
//!
//! - `draw`: the state of a draw, its target and its pipeline,
//! - `vertices`: where its vertices and indices are,
//! - `textures`: what it samples,
//! - `tables`: lookup tables and uniforms,
//! - `waiting`: what stands in for a draw whose pipeline is not built,
//! - `census`: figures for the log.

mod census;
mod draw;
mod tables;
mod textures;
mod vertices;
mod waiting;

pub use census::{FragmentShaderChanges, LightingLookups};
pub use draw::DepthFirstFacts;

use crate::Device;
use crate::buffers::{GuestBuffer, GuestDataWatch, InPlaceWatch, StreamBuffer, StreamKind};
use crate::list_results::KeptResults;
use crate::pipelines::{PipelineCache, SetKind};
use crate::scheduler::{Ticks, fatal};
use crate::stand_in::{StandIn, StandInUniforms};
use crate::texture_runtime::{Slot, TextureRuntime, View};
use ash::vk;
use cal3ds_api::regions::{PAGE_MASK, PAGE_SIZE};
use cal3ds_api::settings::StandInShaders;
use cal3ds_api::{PAddr, Settings};
use cal3ds_common::checked_gpu_side;
use cal3ds_common::files::UserDirs;
use cal3ds_common::hitch_tracker::{self, GpuCall};
use cal3ds_common::host::SlotId;
use cal3ds_common::logging::Experiment;
use cal3ds_common::math::Rect;
use cal3ds_mem::GuestMemory;
use cal3ds_pica::accelerated::{HardwareVertex, UniformSync, add_triangles};
use cal3ds_pica::rasterizer::{DrawHints, LeftOutDraw, ListResults, LoadProgress, LoadStage, Rasterizer};
use cal3ds_pica::regs::{DisplayTransferConfig, FramebufferConfig, MemoryFillConfig};
use cal3ds_pica::shader::OutputVertex;
use cal3ds_pica::shader_gen::{FsUniforms, VsPicaUniforms, VsUniforms};
use cal3ds_pica::{PicaState, frame_state};
use cal3ds_video::RasterizerCache;
use cal3ds_video::cache::ScaleMatch;
use cal3ds_video::frame_liveness::FrameLiveness;
use cal3ds_video::runtime::{CachedSurface, Runtime};
use cal3ds_video::surface::{NULL_SAMPLER, NULL_SURFACE, PixelFormat, SurfaceParams};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

const LOG: &str = "Render.Vulkan";

/// A picture for the screen: part of a cached surface, or an image uploaded from memory.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScreenImage {
    pub image: vk::Image,
    pub view: vk::ImageView,
    pub width: u32,
    pub height: u32,
    pub format: vk::Format,
    /// Of a picture that lies on its side, as the console's framebuffers do: `left` and `right` go along its height.
    pub texcoords: Rect<f32>,
    pub upright: bool,
}

/// A view of a [`StreamBuffer`] as texels.
struct TexelView {
    device: Arc<Device>,
    handle: vk::BufferView,
}
impl TexelView {
    fn new(device: &Arc<Device>, buffer: &StreamBuffer, format: vk::Format) -> Self {
        let info = vk::BufferViewCreateInfo::default().buffer(buffer.handle()).format(format).range(vk::WHOLE_SIZE);
        // SAFETY: the buffer was made for texels and is no longer than the device allows.
        let handle = unsafe { device.raw.create_buffer_view(&info, None) };
        let handle = handle.unwrap_or_else(|error| fatal("No view of a table buffer", error));
        Self { device: device.clone(), handle }
    }
}
impl Drop for TexelView {
    fn drop(&mut self) {
        // SAFETY: `VulkanRasterizer` drops the runtime first, which waits for the GPU.
        unsafe { self.device.raw.destroy_buffer_view(self.handle, None) };
    }
}

/// Bytes that one set of uniforms of each block takes in the buffer.
#[derive(Clone, Copy)]
struct UniformSizes {
    alignment: u64,
    vs_pica: u32,
    vs: u32,
    fs: u32,
    stand_in: u32,
}
impl UniformSizes {
    fn new(device: &Device) -> Self {
        let alignment = device.features.uniform_alignment;
        let aligned = |size: usize| (size as u64).next_multiple_of(alignment.max(1)) as u32;
        Self {
            alignment,
            vs_pica: aligned(size_of::<VsPicaUniforms>()),
            vs: aligned(size_of::<VsUniforms>()),
            fs: aligned(size_of::<FsUniforms>()),
            stand_in: aligned(size_of::<StandInUniforms>()),
        }
    }
}

pub struct VulkanRasterizer {
    /// First, because it waits for the GPU when it is dropped.
    pub runtime: TextureRuntime,
    pub cache: RasterizerCache<TextureRuntime>,
    pub pipelines: PipelineCache,
    pub uniforms: UniformSync,
    /// The fragment shader for draws whose own is not compiled yet, where that is asked for.
    pub stand_in: Option<StandIn>,
    pub results: KeptResults,

    #[expect(dead_code, reason = "held for its drop")]
    lights_view: TexelView,
    #[expect(dead_code, reason = "held for its drop")]
    tables_rg_view: TexelView,
    #[expect(dead_code, reason = "held for its drop")]
    tables_rgba_view: TexelView,
    /// Vertices and indices.
    stream: StreamBuffer,
    uniform_buffer: StreamBuffer,
    /// Tables of the procedural texture.
    table_buffer: StreamBuffer,
    /// Tables of the lights and the fog.
    light_buffer: StreamBuffer,
    /// Guest memory as a buffer, if the device takes it: vertices and indices are then used where they are.
    guest: Option<GuestBuffer>,
    /// Which of them may be: what the game leaves alone. Shared with the callback of the surface cache.
    in_place: Arc<Mutex<InPlaceWatch>>,
    /// The last tick in which anything was read in place.
    in_place_tick: u64,
    /// For [`Experiment::MeasureVertexData`]. Shared with the scheduler, which tells it of submissions.
    data_watch: Option<Arc<Mutex<GuestDataWatch>>>,
    memory: Arc<GuestMemory>,

    sizes: UniformSizes,
    /// Shaders are compiled in the background, and draws do not wait for them.
    asynchronous: bool,
    accurate_mul: bool,
    /// See `FragmentOptions::hardware_lod`.
    hardware_lod: bool,
    /// Starts at 1: a frame of 0 is none.
    frame: u64,

    /// Vertices that the CPU shaded, of the draw that is made.
    batch: Vec<HardwareVertex>,
    draw: draw::DrawState,
    sites: draw::DrawSites,
    targets: draw::Targets,
    last_textures: Option<textures::LastSet>,
    light_tables: tables::LightTables,
    waiting: waiting::Waiting,
    census: census::Census,

    left_out: Option<LeftOutDraw>,
    /// Draws that were taken and never made.
    not_drawn: u64,
    /// The frame in which a draw last tested the stencil. A game that does not test it has no use for what the stencil
    /// bits of its depth buffer hold.
    stencil_tested: Option<u64>,
    depth_reset_told: bool,
}
impl VulkanRasterizer {
    pub fn new(
        mut runtime: TextureRuntime,
        memory: Arc<GuestMemory>,
        liveness: Arc<FrameLiveness>,
        dirs: Arc<UserDirs>,
        settings: &Arc<Settings>,
        title_id: u64,
    ) -> Self {
        use vk::BufferUsageFlags as Usage;
        let device = runtime.gfx.device.clone();
        let mut cache = RasterizerCache::new(memory.clone(), &mut runtime, settings);
        cache.set_liveness(Some(liveness));
        let mut pipelines = PipelineCache::new(&mut runtime.gfx, dirs.clone(), settings, title_id);

        let stream = |usage, size| StreamBuffer::new(&device, usage, size, StreamKind::Stream);
        // Two floats are the smallest texel of its views.
        let table_size = device.features.max_texel_buffer.saturating_mul(8).min(2 << 20);
        let vertices = stream(Usage::VERTEX_BUFFER | Usage::INDEX_BUFFER, device.budget.stream);
        let uniform_buffer = stream(Usage::UNIFORM_BUFFER, device.budget.uniform);
        let table_buffer = stream(Usage::UNIFORM_TEXEL_BUFFER, table_size);
        let light_buffer = stream(Usage::UNIFORM_TEXEL_BUFFER, table_size);
        let lights_view = TexelView::new(&device, &light_buffer, vk::Format::R32G32_SFLOAT);
        let tables_rg_view = TexelView::new(&device, &table_buffer, vk::Format::R32G32_SFLOAT);
        let tables_rgba_view = TexelView::new(&device, &table_buffer, vk::Format::R32G32B32A32_SFLOAT);

        let ticks = runtime.gfx.scheduler.ticks().clone();
        let guest = GuestBuffer::new(&device, &memory);
        let mut in_place = InPlaceWatch::new(ticks.clone());
        if let Some(guest) = &guest {
            in_place.bind(&memory, guest);
        }
        let in_place = Arc::new(Mutex::new(in_place));
        // What the cache writes back into guest memory may be vertices or indices that a draw still on its way through
        // the GPU reads there: a game can bring such data to where it draws from with a GPU copy, which lands in a
        // surface first.
        cache.set_guest_write_callback(Some(Box::new({
            let in_place = in_place.clone();
            move |addr, len| wait_in_callback(&in_place, &ticks, addr, len)
        })));
        let data_watch = Experiment::MeasureVertexData.on().then(|| {
            let watch = Arc::new(Mutex::new(GuestDataWatch::new(memory.clone())));
            let of_scheduler = watch.clone();
            runtime.gfx.scheduler.before_submit(move || of_scheduler.lock().on_submit());
            watch
        });

        let own_driver = device.features.own_driver_version;
        // (Why from that version on, and only with that driver: `depth_first`.)
        let depth_first_by_default = own_driver >= 21;
        log::info!(
            target: LOG,
            "Depth drawn first by default: {} (the app's own driver: {})",
            if depth_first_by_default { "yes" } else { "no" },
            if own_driver != 0 { format!("v{own_driver}") } else { "not in use".into() }
        );
        log::info!(
            target: LOG,
            "A target that draws read at their own pixel: {}",
            match device.features.own_pixel_by_primitive {
                true =>
                    "always from its second image (the driver draws a pass that reads what it writes one primitive at a \
                     time)",
                false => "from the framebuffer where its second image would have to copy",
            }
        );

        // The stand-in is drawn with only where shaders are compiled in the background (waited for, there is nothing to
        // stand in for), and where the driver puts a pipeline together from stages built one by one and can be asked
        // whether it can without compiling: with any other a pipeline of the stand-in would be as long in coming as the
        // draw's own. Where the GPU cannot shade it coarsely it takes a variant that does less.
        let asynchronous = settings.async_shader_compilation;
        let wanted = match () {
            () if Experiment::NoStandInShaders.on() => StandInShaders::Off,
            () if Experiment::StandInShaders.on() => StandInShaders::On,
            () => settings.stand_in_shaders,
        };
        let coarse = device.features.shading_rate_log2;
        let fast = coarse == 0 && !Experiment::StandInAtFullRate.on();
        let can = asynchronous && device.features.pipeline_library && device.features.pipeline_cache_control;
        let stand_in =
            (wanted != StandInShaders::Off && can).then(|| StandIn::with_builds(pipelines.builds(), &dirs, fast));
        log::info!(
            target: LOG,
            "Stand-in fragment shader: {} (setting {}, the GPU shades up to {side}x{side})",
            match &stand_in {
                Some(_) if fast => "in use (fast-lit full-TEV)",
                Some(_) => "in use",
                None if wanted != StandInShaders::Off => "asked for, not possible here",
                None => "off",
            },
            wanted as u32,
            side = 1 << coarse
        );

        let views = [&lights_view, &tables_rg_view, &tables_rgba_view].map(|view| view.handle);
        let mut buffer_set = |fragment: usize| {
            let set = pipelines.acquire_set(SetKind::Buffer);
            let sizes = [size_of::<VsPicaUniforms>(), size_of::<VsUniforms>(), fragment];
            let updates = &mut runtime.gfx.updates;
            for (binding, size) in (0..).zip(sizes) {
                let kind = vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC;
                updates.buffer(set, binding, uniform_buffer.handle(), 0..size as u64, kind);
            }
            for (binding, view) in (3..).zip(views) {
                updates.texel_buffer(set, binding, view);
            }
            set
        };
        // Before the set of every draw, which stays the one acquired last.
        let stand_in_set = stand_in.is_some().then(|| buffer_set(size_of::<StandInUniforms>()));
        buffer_set(size_of::<FsUniforms>());

        let mut new = Self {
            waiting: waiting::Waiting::new(stand_in_set, device.profile(settings)),
            sizes: UniformSizes::new(&device),
            draw: draw::DrawState::new(depth_first_by_default),
            runtime,
            cache,
            pipelines,
            uniforms: UniformSync::new(),
            stand_in,
            results: KeptResults::default(),
            lights_view,
            tables_rg_view,
            tables_rgba_view,
            stream: vertices,
            uniform_buffer,
            table_buffer,
            light_buffer,
            guest,
            in_place,
            in_place_tick: 0,
            data_watch,
            memory,
            asynchronous,
            accurate_mul: false,
            hardware_lod: settings.resolution_factor != 1.0,
            frame: 1,
            batch: Vec::new(),
            sites: Default::default(),
            targets: Default::default(),
            last_textures: None,
            light_tables: Default::default(),
            census: Default::default(),
            left_out: None,
            not_drawn: 0,
            stencil_tested: None,
            depth_reset_told: false,
        };
        // Sets for a draw that comes before any was filled.
        let (view, storage) = (new.null_view(NULL_SURFACE), new.null_storage_view());
        let sampler = new.cache.samplers[NULL_SAMPLER].handle;
        let texture_set = new.pipelines.acquire_set(SetKind::Texture);
        let utility_set = new.pipelines.acquire_set(SetKind::Utility);
        let updates = &mut new.runtime.gfx.updates;
        (0..4).for_each(|binding| updates.image(texture_set, binding, 0, view, sampler));
        updates.storage_image(utility_set, 0, storage);
        updates.image(utility_set, 1, 0, view, sampler);
        updates.flush();
        new
    }

    /// The surface that has the framebuffer. `None` if only memory has it.
    pub fn screen_image(&mut self, config: &FramebufferConfig, addr: PAddr, stride: u32) -> Option<ScreenImage> {
        checked_gpu_side!("VulkanRasterizer::screen_image");
        if addr.0 == 0 {
            return None;
        }
        let mut params = SurfaceParams {
            addr,
            width: config.width().min(stride),
            height: config.height(),
            stride,
            is_tiled: false,
            format: PixelFormat::of_gpu(config.color_format().0),
            ..Default::default()
        };
        params.update();
        let (id, rect) = self.cache.surface_sub_rect(&mut self.runtime, &params, ScaleMatch::Ignore, true);
        if !id.is_some() {
            return None;
        }

        let surface = &mut self.cache.surfaces[id];
        // The picture may still be where it was rendered, with the copy of it into this buffer still to be made: it is
        // shown from there then.
        let shown = self.runtime.shown_source(surface, &rect);
        let (image, whose) = match shown {
            Some(shown) => {
                let of_picture = ScreenImage {
                    image: shown.image,
                    view: shown.view,
                    width: shown.width,
                    height: shown.height,
                    format: shown.format,
                    texcoords: texcoords(&shown.rect, shown.width, shown.height),
                    upright: false,
                };
                (of_picture, "the picture's own, its copy waits")
            }
            None => {
                let (width, height) = (surface.base().params.scaled_width(), surface.base().params.scaled_height());
                let of_surface = ScreenImage {
                    view: self.runtime.view_of(surface, View::Sample, Slot::Current, None),
                    image: self.runtime.image_of(surface, Slot::Current),
                    width,
                    height,
                    format: surface.format().native,
                    texcoords: texcoords(&rect, width, height),
                    upright: false,
                };
                (of_surface, "its surface's")
            }
        };
        if Experiment::PassLog.on() {
            log::info!(
                target: LOG,
                "PassLog: screen buffer @{:08X} shown from image {:?} ({whose}), frame {}",
                addr.0,
                image.image,
                self.frame
            );
        }
        Some(image)
    }

    /// The end of a frame.
    pub fn tick_frame(&mut self, screens: &[FramebufferConfig; 2]) {
        checked_gpu_side!("VulkanRasterizer::tick_frame");
        // The cache frees what the GPU is done with, going by how far its submissions got. That is past anything the
        // worker still has to pass on, so there is nothing to wait for here.
        self.cache.tick_frame(&mut self.runtime, screens);
        self.runtime.free_retired();
        self.frame += 1;
        self.end_waiting_frame();
        self.in_place.lock().end_frame();
        if let Some(watch) = &self.data_watch {
            let ticks = self.runtime.gfx.scheduler.ticks();
            ticks.refresh();
            watch.lock().end_frame(ticks.known());
        }
    }

    /// What changed between fragment shaders, since the last call. For the log of the renderer.
    pub fn take_fragment_shader_changes(&mut self) -> FragmentShaderChanges {
        std::mem::take(&mut self.census.changes)
    }
    /// The lookups in tables of the lights, since the last call. For the log of the renderer.
    pub fn take_lighting_lookups(&mut self) -> LightingLookups {
        std::mem::take(&mut self.census.lookups)
    }

    /// The emulation is about to write the range: vertices and indices there are no longer read in place, and a draw that
    /// is still to read them there gets through the GPU first.
    fn wait_for_data_in_place(&mut self, addr: PAddr, len: u32) {
        let Some(tick) = self.in_place.lock().on_write(addr, len) else { return };
        let start = Instant::now();
        self.runtime.gfx.wait(tick);
        self.in_place.lock().note_wait(start.elapsed());
    }
    /// Sends draws that read in place to the GPU, before the cache may write to guest memory. The cache says what it writes
    /// only while it is at it, and then nobody can submit any more: see [`wait_in_callback`].
    fn settle_in_place(&mut self) {
        if self.in_place_tick == self.runtime.gfx.scheduler.ticks().current() {
            self.runtime.gfx.flush(None, None);
        }
    }
    /// Before the cache writes the range back for somebody.
    fn settle_for_write_back(&mut self, addr: PAddr, len: u32) {
        let is_reading = self.in_place_tick == self.runtime.gfx.scheduler.ticks().current();
        if is_reading && self.cache.holds_newer(addr, len) {
            self.settle_in_place();
        }
    }
    /// The next draw selects exactly the attachments it needs.
    ///
    /// For whatever can change surfaces from outside of a draw. A flush only reads surfaces back (and comes with every
    /// indexed draw), so it does not.
    fn end_target_run(&mut self) {
        self.targets.bound = None;
    }
    fn measured(&mut self, what: &str, work: impl FnOnce(&mut Self) -> bool) -> bool {
        self.end_target_run();
        self.runtime.gfx.time_gpu_work(|| format!("what came before this {what}"));
        let done = work(self);
        self.runtime.gfx.time_gpu_work(|| what.to_owned());
        done
    }
}
impl Drop for VulkanRasterizer {
    fn drop(&mut self) {
        // Its surfaces go through the runtime.
        self.cache.set_guest_write_callback(None);
        self.cache.clear_all(&mut self.runtime, false);
    }
}

/// See [`ScreenImage::texcoords`].
fn texcoords(rect: &Rect<u32>, width: u32, height: u32) -> Rect<f32> {
    let (width, height) = (width as f32, height as f32);
    Rect {
        left: rect.bottom as f32 / height,
        top: rect.left as f32 / width,
        right: rect.top as f32 / height,
        bottom: rect.right as f32 / width,
    }
}

/// The surface cache is about to write to guest memory.
///
/// It borrows the runtime, so commands that are not submitted cannot be from here. They are where it matters: pixels come
/// from the GPU only after a submission and a wait for all of it, and what is written without one is the colour of a
/// memory fill, which has waited for the draws that read there.
fn wait_in_callback(in_place: &Mutex<InPlaceWatch>, ticks: &Ticks, addr: PAddr, len: u32) {
    let mut in_place = in_place.lock();
    if let Some(tick) = in_place.on_write(addr, len)
        && tick < ticks.current()
    {
        let start = Instant::now();
        ticks.wait(tick);
        in_place.note_wait(start.elapsed());
    }
}

impl Rasterizer for VulkanRasterizer {
    fn draw_accelerated(&mut self, pica: &mut PicaState, indexed: bool, hints: &DrawHints) -> bool {
        let drawn = self.accelerate(pica, indexed, hints);
        self.sites.leave();
        drawn
    }
    fn draw_triangles(&mut self, pica: &mut PicaState, triangles: &[OutputVertex], hints: &DrawHints) {
        self.batch.clear();
        add_triangles(&mut self.batch, triangles);
        self.draw_batch(pica, hints);
    }
    fn fill(&mut self, config: &MemoryFillConfig) -> bool {
        checked_gpu_side!("VulkanRasterizer::fill");
        // Its colour may go to guest memory at any time from now on, also while a draw is put together, without anything
        // being submitted: see `wait_in_callback`.
        let start = config.start_address();
        self.wait_for_data_in_place(start, config.end_address().0.saturating_sub(start.0));
        self.measured("fill", |this| this.cache.fill(&mut this.runtime, config))
    }
    fn display_transfer(&mut self, config: &DisplayTransferConfig) -> bool {
        checked_gpu_side!("VulkanRasterizer::display_transfer");
        self.measured("transfer", |this| this.cache.display_transfer(&mut this.runtime, config))
    }
    fn texture_copy(&mut self, config: &DisplayTransferConfig) -> bool {
        checked_gpu_side!("VulkanRasterizer::texture_copy");
        self.measured("texture copy", |this| this.cache.texture_copy(&mut this.runtime, config))
    }
    fn flush(&mut self, addr: PAddr, len: u32) {
        checked_gpu_side!("VulkanRasterizer::flush");
        self.in_place.lock().on_read(addr, len);
        if Experiment::MeasureCommandLists.on() && self.cache.holds_newer(addr, len) {
            hitch_tracker::note_gpu_calls(GpuCall::MemoryReadNewer, 1);
        }
        self.cache.note_cpu_read(&mut self.runtime, None, addr, len);
        frame_state::line(|| {
            format!(
                "game reads {:08X}+{len}: the GPU holds newer there {}, on its page {}",
                addr.0,
                self.cache.holds_newer(addr, len),
                self.cache.holds_newer(PAddr(addr.0 & !PAGE_MASK), PAGE_SIZE)
            )
        });
        self.settle_for_write_back(addr, len);
        self.cache.flush(&mut self.runtime, addr, len);
    }
    fn invalidate(&mut self, addr: PAddr, len: u32) {
        checked_gpu_side!("VulkanRasterizer::invalidate");
        self.end_target_run();
        if Experiment::MeasureCommandLists.on() && self.cache.touches_surface(addr, len) {
            hitch_tracker::note_gpu_calls(GpuCall::MemoryWriteSurface, 1);
        }
        self.wait_for_data_in_place(addr, len);
        // The rest of a surface that the CPU writes a few bytes of goes back first.
        if len <= 8 && self.cache.touches_surface(addr, len) {
            self.settle_in_place();
        }
        self.cache.invalidate(&mut self.runtime, addr, len, SlotId::NONE);
    }
    fn flush_and_invalidate(&mut self, addr: PAddr, len: u32) {
        checked_gpu_side!("VulkanRasterizer::flush_and_invalidate");
        self.end_target_run();
        self.wait_for_data_in_place(addr, len);
        self.settle_for_write_back(addr, len);
        self.cache.flush(&mut self.runtime, addr, len);
        self.cache.invalidate(&mut self.runtime, addr, len, SlotId::NONE);
    }
    fn write_back_for_check(&mut self, addr: PAddr, len: u32) {
        checked_gpu_side!("VulkanRasterizer::write_back_for_check");
        // Not `flush`: the game reads nothing here, and what goes by its reads, the watch over unseen work and the pages
        // read in place, is to stay as it is.
        self.settle_for_write_back(addr, len);
        self.cache.write_back(&mut self.runtime, addr, len);
    }
    fn flush_all(&mut self) {
        checked_gpu_side!("VulkanRasterizer::flush_all");
        self.settle_in_place();
        self.cache.flush_all(&mut self.runtime);
    }
    fn clear_all(&mut self, flush: bool) {
        checked_gpu_side!("VulkanRasterizer::clear_all");
        self.runtime.gfx.reset_passes();
        self.end_target_run();
        if flush {
            self.settle_in_place();
        }
        self.cache.clear_all(&mut self.runtime, flush);
        self.in_place.lock().reset();
    }
    fn submit_pending(&mut self) {
        // For the GPU to have something to do early, and something more when that is done. While it has both, what is
        // recorded by now is kept, and what comes next for the same target goes on in the render pass that is open. A
        // submission ends the pass, and the one after it has to load all that was stored. A game that draws its scene with
        // a dozen command lists and more, one after the other, paid that for each of them.
        let gfx = &mut self.runtime.gfx;
        if gfx.scheduler.has_unsent() && gfx.scheduler.is_gpu_running_out() {
            gfx.flush(None, None);
        }
    }
    fn is_upscaled(&self) -> bool {
        self.cache.is_upscaled()
    }
    fn reset_heuristics(&mut self) {
        checked_gpu_side!("VulkanRasterizer::reset_heuristics");
        self.sites = Default::default();
        self.targets = Default::default();
        self.last_textures = None;
        self.runtime.gfx.depth_first.reset();
    }
    fn wants_depth_resets(&self, stencil_too: bool) -> bool {
        const STENCIL_FORGOTTEN_AFTER: u64 = 600;
        stencil_too || self.stencil_tested.is_none_or(|tested| self.frame - tested > STENCIL_FORGOTTEN_AFTER)
    }
    fn partly_left_out(&self) -> Option<(PAddr, PAddr)> {
        self.runtime.parts_left_behind()
    }
    fn holds_newer(&self, addr: PAddr, len: u32) -> bool {
        self.cache.holds_newer(addr, len)
    }
    fn take_left_out_draw(&mut self) -> Option<LeftOutDraw> {
        self.left_out.take()
    }
    fn draws_not_drawn(&self) -> u64 {
        self.not_drawn
    }
    fn list_results(&mut self) -> Option<&mut dyn ListResults> {
        Some(self)
    }

    fn load_disk_resources(&mut self, stop: &AtomicBool, progress: LoadProgress<'_>) {
        progress(LoadStage::Prepare, 0, 0, "");
        self.pipelines.set_accurate_mul(self.accurate_mul);
        let title = self.pipelines.title();
        if self.pipelines.load_crashed(title) {
            log::warn!(
                target: LOG,
                "Last load of the shader cache of title_id={title:016X} crashed, not loading it"
            );
        } else {
            self.pipelines.load(&mut self.runtime.gfx, stop, progress);
        }
        progress(LoadStage::Complete, 0, 0, "");
    }
    fn switch_disk_resources(&mut self, title_id: u64) {
        self.pipelines.set_accurate_mul(self.accurate_mul);
        self.pipelines.switch_title(&mut self.runtime.gfx, title_id, &AtomicBool::new(false), &|_, _, _, _| {});
    }
    fn disk_resources_load_crashed(&self, title_id: u64) -> bool {
        self.pipelines.load_crashed(title_id)
    }
    fn set_free_camera(&mut self, matrix: &[f32; 16], skip_2d: bool) {
        self.uniforms.set_free_camera(matrix, skip_2d);
    }
    fn set_accurate_mul(&mut self, on: bool) {
        self.accurate_mul = on;
    }
    fn apply_settings(&mut self, settings: &Arc<Settings>) {
        // Surfaces may be written back.
        self.settle_in_place();
        self.end_target_run();
        self.runtime.apply_settings(settings);
        self.cache.apply_settings(&mut self.runtime, settings);
        self.hardware_lod = settings.resolution_factor != 1.0;
    }
}

#[cfg(test)]
mod tests;
