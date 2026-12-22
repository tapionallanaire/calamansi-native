// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-core`: Rasterizer cache core: lookup, validation, copies, fills, flush and invalidate.
//!
//! The surface cache: what the emulated GPU draws, copies and samples lives in images of the host, and goes to guest
//! memory only when somebody reads it there. Private parts are in `cache/`:
//!
//! - `lookup`: which surface matches a request, and how surfaces come and go.
//! - `validate`: brings a surface up to date from other surfaces, the texture pack or guest memory.
//! - `target`: the surfaces a draw goes into, and at which scale.
//! - `transfer`: fills, display transfers and texture copies.
//! - `memory`: who has the newest of each byte, write back, what the CPU is told.
//!
//! Not in the constructor and the destructor, because the cache does not own the runtime:
//! - What the C++ reads of the renderer comes with [`RasterizerCache::set_scales`].
//! - Call `clear_all(runtime, false)` before the cache is dropped.

mod lookup;
mod memory;
mod target;
mod transfer;
mod validate;

#[cfg(test)]
mod tests;

use crate::custom_textures::{TexturePack, UploadQueue};
use crate::frame_liveness::FrameLiveness;
use crate::policies::{BlurTargets, DownscaledTargets, LateReadback, ScreenScales, TexelSteppedBuffers};
use crate::runtime::{CachedSurface, Runtime};
use crate::surface::{
    ClearValue, DrawAreas, FramebufferParams, Interval, NULL_SURFACE, NULL_SURFACE_CUBE, PixelFormat, RegionMap,
    SamplerParams, SurfaceBase, SurfaceParams, SurfaceScale, SurfaceType, TextureClear, TextureCube, TextureCubeConfig,
};
use cal3ds_api::settings::{TextureFilter, TextureSampling};
use cal3ds_api::{PAddr, Settings};
use cal3ds_common::host::{SlotId, SlotVector};
use cal3ds_common::logging::PROFILING;
use cal3ds_common::math::{Rect, ResolutionScale};
use cal3ds_mem::GuestMemory;
use cal3ds_pica::policies::BlurBuffer;
use cal3ds_pica::regs::{
    DisplayTransferConfig, FramebufferConfig, MemoryFillConfig, RegsInternal, TextureConfig,
    TextureFilter as GuestFilter, WrapMode,
};
use cal3ds_pica::texture::TextureInfo;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScaleMatch {
    /// Only a surface of the same scale.
    Exact,
    /// One of the same or a higher scale.
    Upscale,
    /// Of any scale.
    Ignore,
}

/// What a draw renders to. The caller gives it back to `finish_draw` with what it wrote, instead of the
/// C++ `FramebufferHelper` that does it in its destructor.
#[derive(Clone, Copy, Debug)]
pub struct DrawTarget {
    pub framebuffer: SlotId,
    pub areas: DrawAreas,
}

/// The runtime is an argument, because the rasterizer uses it between calls as well.
pub struct RasterizerCache<R: Runtime> {
    pub surfaces: SlotVector<R::Surface>,
    pub samplers: SlotVector<R::Sampler>,
    pub framebuffers: SlotVector<R::Framebuffer>,
    memory: Arc<GuestMemory>,
    settings: Arc<Settings>,
    /// Told what is about to be written to guest memory.
    on_guest_write: Option<GuestWriteCallback>,
    liveness: Option<Arc<FrameLiveness>>,

    /// Surfaces by the pages of 256 KiB they lie in.
    pages: lookup::PageTable,
    /// Surfaces that left the cache, the oldest first.
    sentenced: Vec<lookup::Sentenced>,
    /// Which surface has the newest of what guest memory has not.
    dirty: RegionMap<SlotId>,
    /// Surfaces on each guest page.
    cached_pages: RegionMap<i32, u32>,
    readable: memory::ReadablePages,
    cubes: HashMap<TextureCubeConfig, TextureCube>,
    framebuffer_ids: HashMap<FramebufferParams, SlotId>,
    sampler_ids: HashMap<SamplerParams, SlotId>,
    /// The samplers asked for last. A draw asks for one per texture, nearly always one of these, and the map means
    /// hashing what is asked for (2.5% of the decoder thread in a game of 426 draws a frame).
    recent_samplers: [(SamplerParams, SlotId); 4],
    next_recent_sampler: usize,

    /// Counts each change of what is valid of any surface. In the C++ this is `SurfaceBase::validity_epoch`.
    validity_epoch: u64,
    /// Counts surfaces that come and go, what else decides which one a lookup finds, and the frames. What was looked up
    /// holds for as long as this and `validity_epoch` stand still.
    set_epoch: u64,
    /// Ticks, one a VBlank.
    frame: u64,
    last_target: Option<target::LastTarget>,
    /// The textures looked up this frame, by where they are. Most draws use one that a draw before them used, and the
    /// lookup was 2% to 3% of the emulation thread.
    texture_lookups: [Option<TextureLookup>; 64],
    /// Colour buffer in the registers at the draw that is being set up.
    target_addr: PAddr,

    /// In use, and what comes into use with the next tick.
    scales: Scales,
    wanted_scales: Scales,
    /// The scales come from the renderer and not from the settings.
    has_renderer_scales: bool,
    filter: TextureFilter,
    uses_pack: bool,
    pack: Option<Arc<TexturePack>>,
    pack_changed: bool,
    uploads: UploadQueue<validate::CustomUpload>,
    /// What the registers say of the two screens, as far as told.
    screens: Option<[FramebufferConfig; 2]>,

    screen_scales: ScreenScales,
    downscaled: DownscaledTargets,
    blur_targets: BlurTargets,
    texel_stepped: TexelSteppedBuffers,
    late: LateReadback,
    late_states: [memory::LateState; LateReadback::MAX_ENTRIES],
    shadow_maps: Vec<target::ShadowMapTarget>,
    /// Buffers that are drawn to, with the most rows each was used with of late.
    drawn_shapes: target::BufferShapes,
    /// The same for what texture copies go to. Apart, so that a copy changes nothing about the surface that a target at
    /// its place is drawn into.
    copied_shapes: target::BufferShapes,
    half_scale_followers: Vec<target::HalfScaleFollower>,
    figures: lookup::Figures,
}

/// Called with what the cache is about to write to guest memory: what a surface holds, put back where the game can read
/// it. For whoever lets the host's GPU read guest memory in place.
pub type GuestWriteCallback = Box<dyn FnMut(PAddr, u32) + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scales {
    top: ResolutionScale,
    /// The same as `top` unless the bottom screen has a scale of its own.
    bottom: ResolutionScale,
    samples: u8,
}
impl Scales {
    fn of_settings(settings: &Settings) -> Self {
        let top = ResolutionScale::from_factor(settings.resolution_factor);
        let own = settings.bottom_resolution_factor;
        let bottom = if own >= 1.0 { ResolutionScale::from_factor(own) } else { top };
        Self { top, bottom, samples: samples_of(settings) }
    }
}
fn samples_of(settings: &Settings) -> u8 {
    1 << settings.antialiasing as u32
}

/// What was asked for, and what the cache was like.
#[derive(Clone, Copy, Debug)]
struct TextureLookup {
    info: TextureInfo,
    max_level: u32,
    set_epoch: u64,
    validity_epoch: u64,
    surface: SlotId,
}

impl<R: Runtime> RasterizerCache<R> {
    pub fn new(memory: Arc<GuestMemory>, runtime: &mut R, settings: &Arc<Settings>) -> Self {
        let scales = Scales::of_settings(settings);
        let mut cache = Self {
            surfaces: SlotVector::default(),
            samplers: SlotVector::default(),
            framebuffers: SlotVector::default(),
            memory,
            settings: settings.clone(),
            on_guest_write: None,
            liveness: None,
            pages: Default::default(),
            sentenced: Vec::new(),
            dirty: RegionMap::default(),
            cached_pages: RegionMap::default(),
            readable: Default::default(),
            cubes: HashMap::new(),
            framebuffer_ids: HashMap::new(),
            sampler_ids: HashMap::new(),
            recent_samplers: Default::default(),
            next_recent_sampler: 0,
            validity_epoch: 0,
            set_epoch: 0,
            frame: 0,
            last_target: None,
            texture_lookups: [None; 64],
            target_addr: PAddr(0),
            scales,
            wanted_scales: scales,
            has_renderer_scales: false,
            filter: settings.texture_filter,
            uses_pack: settings.custom_textures,
            pack: None,
            pack_changed: false,
            uploads: UploadQueue::default(),
            screens: None,
            screen_scales: ScreenScales::default(),
            downscaled: DownscaledTargets::default(),
            blur_targets: BlurTargets::default(),
            texel_stepped: TexelSteppedBuffers::default(),
            late: LateReadback::default(),
            late_states: Default::default(),
            shadow_maps: Vec::new(),
            drawn_shapes: Default::default(),
            copied_shapes: Default::default(),
            half_scale_followers: Vec::new(),
            figures: Default::default(),
        };

        // What stands for nothing: transparent black.
        for (is_cube, layers, id) in [(false, 1, NULL_SURFACE), (true, 6, NULL_SURFACE_CUBE)] {
            let params = SurfaceParams {
                width: 1,
                height: 1,
                stride: 1,
                is_cube,
                format: PixelFormat::Rgba8,
                kind: SurfaceType::Colour,
                ..Default::default()
            };
            let mut surface = runtime.create_surface(&params);
            for layer in 0..layers {
                let rect = surface.base().params.scaled_rect(0);
                runtime
                    .clear(&mut surface, &TextureClear { level: 0, layer, rect, value: ClearValue::Colour([0.0; 4]) });
            }
            let made = cache.surfaces.insert(surface);
            debug_assert_eq!(made, id);
        }
        let null_sampler = SamplerParams {
            mag_filter: GuestFilter::LINEAR.0,
            min_filter: GuestFilter::LINEAR.0,
            mip_filter: GuestFilter::LINEAR.0,
            wrap_s: WrapMode::CLAMP_TO_BORDER.0,
            wrap_t: WrapMode::CLAMP_TO_BORDER.0,
            ..Default::default()
        };
        cache.samplers.insert(runtime.create_sampler(&null_sampler));
        cache
    }
    /// New settings. What changes the images of surfaces comes into use with the next tick, which drops all surfaces.
    pub fn apply_settings(&mut self, runtime: &mut R, settings: &Arc<Settings>) {
        self.settings = settings.clone();
        if !self.has_renderer_scales {
            self.wanted_scales = Scales::of_settings(settings);
        }
        self.wanted_scales.samples = samples_of(settings);
    }
    /// The scale of the top screen and of the bottom screen, as the renderer works them out of the settings, the size of
    /// the window and the load of the GPU. In use from the next tick on; a change drops all surfaces.
    ///
    /// Until this is called they are those of the settings, with the console's own for "as large as the window".
    pub fn set_scales(&mut self, top: ResolutionScale, bottom: ResolutionScale) {
        self.has_renderer_scales = true;
        self.wanted_scales = Scales { top, bottom, ..self.wanted_scales };
    }
    /// Pictures that replace textures. The caller makes a new pack when the settings for it change. The next tick drops
    /// the surfaces made with the old one.
    pub fn set_texture_pack(&mut self, pack: Option<Arc<TexturePack>>) {
        self.uploads.clear();
        self.pack = pack;
        self.pack_changed = true;
    }
    /// Called before the cache writes to guest memory itself.
    pub fn set_guest_write_callback(&mut self, callback: Option<GuestWriteCallback>) {
        self.on_guest_write = callback;
    }
    /// Told what is read of the picture of a frame, by [`Self::flush`] and by the readbacks that are done late.
    pub fn set_liveness(&mut self, liveness: Option<Arc<FrameLiveness>>) {
        self.liveness = liveness;
    }
    /// The registers of the two screens, top screen first. What is copied into one of their buffers is that screen's
    /// picture. For before a transfer or a copy, as the game may have set them since the last tick.
    pub fn set_screens(&mut self, screens: &[FramebufferConfig; 2]) {
        self.screens = Some(*screens);
    }

    /// End of a frame: frees what was not used for long.
    pub fn tick_frame(&mut self, runtime: &mut R, screens: &[FramebufferConfig; 2]) {
        // What was looked up holds for a frame at the most: a texture whose replacement was still being loaded is looked
        // at again.
        self.set_epoch += 1;
        self.frame += 1;
        self.screens = Some(*screens);
        self.screen_scales.tick(Some(screens), self.scales.top, self.scales.bottom);
        self.serve_late_readbacks(runtime);
        for (material, upload) in self.uploads.take_ready() {
            self.upload_custom(runtime, &material, &upload);
        }
        self.collect_garbage(runtime, false);
        if PROFILING && self.frame.is_multiple_of(300) {
            self.log_figures();
        }

        if self.filter != self.settings.texture_filter {
            self.filter = self.settings.texture_filter;
            self.drop_all(runtime);
        }
        let new_scales = self.wanted_scales;
        let pack_changed = std::mem::take(&mut self.pack_changed) || self.uses_pack != self.settings.custom_textures;
        if self.scales != new_scales || pack_changed {
            log::info!(
                target: "HW.GPU",
                "Surfaces dropped for changed settings: resolution scale {}, texture pack {pack_changed} (now {}), \
                 samples {}",
                (self.scales.top, self.scales.bottom) != (new_scales.top, new_scales.bottom),
                if self.settings.custom_textures { "on" } else { "off" },
                self.scales.samples != new_scales.samples,
            );
            self.scales = new_scales;
            self.uses_pack = self.settings.custom_textures;
            self.drop_all(runtime);
        }
    }

    pub fn fill(&mut self, runtime: &mut R, config: &MemoryFillConfig) -> bool {
        runtime.begin_scope(&format!("RasterizerCache::fill ({})", config.debug_name()));
        let done = self.fill_memory(runtime, config);
        runtime.end_scope();
        done
    }
    pub fn display_transfer(&mut self, runtime: &mut R, config: &DisplayTransferConfig) -> bool {
        runtime.begin_scope(&format!("RasterizerCache::display_transfer ({})", config.debug_name()));
        let done = self.transfer(runtime, config);
        runtime.end_scope();
        done
    }
    pub fn texture_copy(&mut self, runtime: &mut R, config: &DisplayTransferConfig) -> bool {
        runtime.begin_scope(&format!("RasterizerCache::texture_copy ({})", config.debug_name()));
        let done = self.copy_texture(runtime, config);
        runtime.end_scope();
        done
    }

    /// The surface of exactly these parameters, made if there is none. With `load` it is brought up to date.
    /// `SlotId::NONE` for one without an address or a size.
    pub fn surface(&mut self, runtime: &mut R, params: &SurfaceParams, scale: ScaleMatch, load: bool) -> SlotId {
        self.surface_with(runtime, params, scale, load, 0)
    }
    /// The smallest surface that has this one, and the rectangle of it in host pixels.
    pub fn surface_sub_rect(
        &mut self,
        runtime: &mut R,
        params: &SurfaceParams,
        scale: ScaleMatch,
        load: bool,
    ) -> (SlotId, Rect<u32>) {
        self.sub_rect_with(runtime, params, scale, load, 0)
    }

    /// The surface of a texture with levels 0 to `max_level`, up to date. `max_level` is cut to what the size allows.
    pub fn texture(&mut self, runtime: &mut R, info: &TextureInfo, max_level: u32) -> SlotId {
        let max_level = crate::codec::mip_levels(info.width, info.height, max_level) - 1;
        // The same texture asked for again with the cache as it was: what was found then. Not the buffer the draw goes
        // into where the screens have scales of their own: which of its images that is goes by the draw.
        let remember = !(self.screens_differ() && info.addr == self.target_addr);
        let place = (info.addr.0 >> 6 ^ info.addr.0 >> 15 ^ info.width ^ max_level << 3) as usize;
        let place = place % self.texture_lookups.len();
        if remember
            && let Some(known) = &self.texture_lookups[place]
            && (known.max_level, known.set_epoch, known.validity_epoch)
                == (max_level, self.set_epoch, self.validity_epoch)
            && known.info == *info
        {
            return known.surface;
        }

        let surface = self.find_texture(runtime, info, max_level);
        // Not a surface made for this one use (a size that is no multiple of eight), nor none.
        let whole_tiles = [info.width, info.height].iter().all(|size| (size >> max_level).is_multiple_of(8));
        self.texture_lookups[place] = (remember && surface != NULL_SURFACE && whole_tiles).then_some(TextureLookup {
            info: *info,
            max_level,
            set_epoch: self.set_epoch,
            validity_epoch: self.validity_epoch,
            surface,
        });
        surface
    }
    pub fn texture_cube(&mut self, runtime: &mut R, config: &TextureCubeConfig) -> SlotId {
        self.cube(runtime, config)
    }
    pub fn sampler(&mut self, runtime: &mut R, params: &SamplerParams) -> SlotId {
        if let Some((_, id)) = self.recent_samplers.iter().find(|(asked, id)| id.is_some() && asked == params) {
            return *id;
        }
        let samplers = &mut self.samplers;
        let id = *self.sampler_ids.entry(*params).or_insert_with(|| samplers.insert(runtime.create_sampler(params)));
        self.recent_samplers[self.next_recent_sampler] = (*params, id);
        self.next_recent_sampler = (self.next_recent_sampler + 1) % self.recent_samplers.len();
        id
    }
    /// The sampler of a texture unit. With `nearest` it does not filter, whatever texture and settings ask for: for
    /// textures whose texels are no colours to blend.
    pub fn sampler_of(&mut self, runtime: &mut R, config: &TextureConfig, nearest: bool) -> SlotId {
        let filter = |asked: GuestFilter| {
            match self.settings.texture_sampling {
                _ if nearest => GuestFilter::NEAREST,
                TextureSampling::NearestNeighbor => GuestFilter::NEAREST,
                TextureSampling::Linear => GuestFilter::LINEAR,
                TextureSampling::GameControlled => asked,
            }
            .0
        };
        let params = SamplerParams {
            mag_filter: filter(config.mag_filter()),
            min_filter: filter(config.min_filter()),
            mip_filter: filter(config.mip_filter()),
            wrap_s: config.wrap_s().0,
            wrap_t: config.wrap_t().0,
            border_color: config.border_color().raw(),
            lod_min: config.lod().min_level(),
            lod_max: config.lod().max_level(),
            lod_bias: config.lod().bias(),
        };
        self.sampler(runtime, &params)
    }

    /// The surfaces a draw goes into, made ready for it. `uses` and `overwrites` are for colour and depth.
    ///
    /// `overwrites` says that the draw replaces every pixel of its viewport and reads nothing of it, so old contents need
    /// not be loaded.
    ///
    /// `None` if the registers name a format that does not exist.
    pub fn draw_target(
        &mut self,
        runtime: &mut R,
        regs: &RegsInternal,
        uses: (bool, bool),
        overwrites: (bool, bool),
    ) -> Option<DrawTarget> {
        self.find_target(runtime, regs, uses, overwrites)
    }
    /// After an attachment got another image during the draw.
    pub fn refresh_target(&mut self, runtime: &mut R, target: &mut DrawTarget) {
        let held = *runtime.framebuffer_params(&self.framebuffers[target.framebuffer]);
        if self.with_current_images(held) != held {
            target.framebuffer = self.framebuffer_of(runtime, held);
        }
    }
    /// The draw is recorded: what it wrote is the newest there is of that memory.
    pub fn finish_draw(&mut self, runtime: &mut R, target: &DrawTarget, wrote_colour: bool, wrote_depth: bool) {
        let params = *runtime.framebuffer_params(&self.framebuffers[target.framebuffer]);
        let scale = self.scale_of_target(&params);
        for (surface, level, wrote) in
            [(params.colour, params.colour_level, wrote_colour), (params.depth, params.depth_level, wrote_depth)]
        {
            if surface.is_some() && wrote {
                let has = self.params(surface);
                let written = if level == 0 {
                    target.areas.written(&scale, has, 0)
                } else {
                    // The level as a surface of its own. (`interval_of_rect`, as the C++, counts the rows of any level from
                    // the height of the first, and a draw into a smaller one would claim the memory behind it.)
                    target.areas.written(&scale, &has.from_interval(has.level_interval(level)), 0)
                };
                self.invalidate(runtime, written.start, crate::surface::length(&written), surface);
            }
        }
    }

    /// Writes back what the range has newer, for somebody to read it from guest memory: the game, or a draw.
    pub fn flush(&mut self, runtime: &mut R, addr: PAddr, len: u32) {
        if let Some(liveness) = &self.liveness {
            liveness.note_guest_read(addr, len);
        }
        self.write_back(runtime, addr, len);
    }
    /// The same with nobody reading it: to load memory into a surface, or to get a surface out of the way.
    pub fn write_back(&mut self, runtime: &mut R, addr: PAddr, len: u32) {
        self.write_back_of(runtime, addr, len, SlotId::NONE);
    }
    /// The range was written. `owner` stays valid; it is the surface that was written, or `SlotId::NONE` for guest
    /// memory.
    pub fn invalidate(&mut self, runtime: &mut R, addr: PAddr, len: u32, owner: SlotId) {
        self.invalidate_range(runtime, addr, len, owner);
    }
    /// Writes everything back, as before a save state. Nobody reads it.
    pub fn flush_all(&mut self, runtime: &mut R) {
        self.write_back(runtime, PAddr(0), u32::MAX);
    }
    /// Drops all surfaces. Without `flush` also what they have newer than guest memory, and all that was learned of the
    /// game: for a state that is loaded, and for the end.
    pub fn clear_all(&mut self, runtime: &mut R, flush: bool) {
        if flush {
            self.flush_all(runtime);
        }
        self.unregister_all(runtime);
        self.last_target = None;
        self.set_epoch += 1;
        self.forget_memory();
        if !flush {
            self.late = LateReadback::default();
            self.late_states = Default::default();
            self.downscaled = DownscaledTargets::default();
            self.blur_targets = BlurTargets::default();
            self.texel_stepped = TexelSteppedBuffers::default();
            self.screen_scales = ScreenScales::default();
            runtime.finish();
            self.collect_garbage(runtime, true);
        }
    }

    /// Whether a surface has anything newer than guest memory in the range.
    pub fn holds_newer(&self, addr: PAddr, len: u32) -> bool {
        self.dirty.overlapping(&(addr..addr.offset(len))).next().is_some()
    }
    pub fn touches_surface(&self, addr: PAddr, len: u32) -> bool {
        !self.surfaces_in(addr, len).is_empty()
    }
    /// The CPU is about to read, which came here because the page is cached. Before [`Self::flush`].
    ///
    /// Pages with nothing newer on them are made readable. A small surface that is read frame after frame is given late
    /// from then on.
    ///
    /// `liveness` is for a caller that did not give it to [`Self::set_liveness`].
    pub fn note_cpu_read(&mut self, runtime: &mut R, liveness: Option<&FrameLiveness>, addr: PAddr, len: u32) {
        if self.liveness.is_none()
            && let Some(liveness) = liveness
        {
            liveness.note_guest_read(addr, len);
        }
        self.make_readable(addr, len);
        self.note_readback(addr, len);
    }
    /// Once a frame, and [`Self::tick_frame`] does it: copies the small surfaces the game reads every frame out of the
    /// GPU without a wait, and hands over what is there of earlier copies.
    pub fn serve_late_readbacks(&mut self, runtime: &mut R) {
        self.do_late_readbacks(runtime);
    }

    /// A draw takes a texture at places a texel apart, as a filter does that steps through it by its texels.
    pub fn note_texel_stepped(&mut self, addr: PAddr, width: u32, height: u32) {
        if self.is_upscaled() && self.texel_stepped.note(BlurBuffer { addr, width, height }, self.frame) {
            log::info!(
                target: "HW.GPU",
                "A filter steps through the {width}x{height} picture at {:08X} by its texels: what a transfer that \
                 halves puts there is given the detail the console has there",
                addr.0
            );
        }
    }
    /// A filter of several draws steps from one small target to another. They stay at the console's scale, where steps of
    /// a guest texel blur smoothly and do not stamp separate copies.
    pub fn note_native_blur_target(&mut self, source: (PAddr, u32, u32), dest: (PAddr, u32, u32)) {
        // Only what the GPU rendered, so that a texture atlas never counts.
        let is_source = |id: SlotId| {
            let SurfaceBase { params, flags, .. } = self.base(id);
            (params.addr, params.width, params.height) == source && flags & crate::surface::flag::RENDER_TARGET != 0
        };
        if !self.is_upscaled() || !self.surfaces_in(source.0, 1).into_iter().any(is_source) {
            return;
        }
        let [source, dest] = [source, dest].map(|(addr, width, height)| BlurBuffer { addr, width, height });
        let (source_is_new, dest_is_new) = self.blur_targets.note_pair(source, dest, self.frame);
        for (buffer, is_new) in [(source, source_is_new), (dest, dest_is_new)] {
            if is_new {
                self.last_target = None;
                log::info!(
                    target: "HW.GPU",
                    "A multi-draw filter steps through the {}x{} buffer at {:08X}: kept at native 1x scale",
                    buffer.width,
                    buffer.height,
                    buffer.addr.0
                );
            }
        }
    }
    /// Whether the buffer of these parameters is a small blur target that is kept at the console's scale.
    pub fn is_native_blur_target(&self, params: &SurfaceParams) -> bool {
        self.is_upscaled() && self.blur_targets.is_native(buffer_of(params), self.frame)
    }
    pub fn is_upscaled(&self) -> bool {
        !self.scales.top.is_native()
    }
    /// Guest memory whose surfaces exist, for tests.
    pub fn cached(&self) -> Vec<Interval> {
        self.surfaces
            .iter()
            .map(|(_, surface)| surface.base())
            .filter(|base| base.flags & crate::surface::flag::REGISTERED != 0)
            .map(|base| base.params.interval())
            .collect()
    }

    fn base(&self, id: SlotId) -> &SurfaceBase {
        self.surfaces[id].base()
    }
    fn params(&self, id: SlotId) -> &SurfaceParams {
        &self.surfaces[id].base().params
    }
    /// The bottom screen has a scale of its own.
    fn screens_differ(&self) -> bool {
        self.scales.top != self.scales.bottom
    }
    fn is_texel_stepped(&self, params: &SurfaceParams) -> bool {
        self.texel_stepped.is_tracked(buffer_of(params), self.frame)
    }
    fn scale_of_target(&self, params: &FramebufferParams) -> SurfaceScale {
        [params.colour, params.depth]
            .into_iter()
            .find(|id| id.is_some())
            .map_or(SurfaceScale::default(), |id| self.params(id).scale)
    }
}

fn buffer_of(params: &SurfaceParams) -> BlurBuffer {
    BlurBuffer { addr: params.addr, width: params.width, height: params.height }
}
