// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-pipelines`: Graphics pipelines, pipeline cache, build workers, shader compile helper.
//!
//! Shaders and graphics pipelines, built on worker threads.
//!
//! [`PipelineCache`] is what the rasterizer draws with. [`Builds`] makes the shaders and pipelines of one title, and is
//! shared with those that make shaders (the disk cache, the stand-in).

mod build;
mod driver_cache;
mod glsl;
mod spirv;
#[cfg(test)]
mod tests;
mod workers;

pub use build::Shader;

use crate::Gfx;
use crate::descriptors::DescriptorHeap;
use crate::device::Device;
use crate::disk_cache::{DiskCache, MakeShader, MakeSpirv, WIDE_TRIVIAL_VERTEX_SHADER};
use crate::render_pass::PassKey;
use crate::scheduler::{Bound, fatal};
use crate::{formats, scheduler::Ticks};
use ash::vk::{self, Handle};
use build::{Built, Core, Parts};
use bytemuck::{Pod, Zeroable};
use cal3ds_api::Settings;
use cal3ds_common::base::bit_fields;
use cal3ds_common::files::{self, UserDirs};
use cal3ds_common::hitch_tracker::{Category, ScopeMode, hitch_scope};
use cal3ds_common::logging::{Experiment, trace_markers::trace};
use cal3ds_common::math::hash_struct;
use cal3ds_pica::fs_config::{FramebufferFsConfig, FsConfig};
use cal3ds_pica::rasterizer::{LoadProgress, LoadStage};
use cal3ds_pica::regs::{BlendEquation, RegsInternal};
use cal3ds_pica::shader_gen::{Profile, VsConfig, VsExtra, load};
use cal3ds_pica::vs_spirv;
use cal3ds_video::surface::PixelFormat;
use driver_cache::DriverCache;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Release};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use workers::Workers;

bit_fields! {
    /// [`StaticPipelineState::rasterization`].
    pub struct Rasterization: u32 {
        topology, set_topology: 0, 2;
        cull_mode, set_cull_mode: 4, 2;
        flipped, set_flipped: 6, 1;
    }
}
bit_fields! {
    /// [`StaticPipelineState::depth_stencil`].
    pub struct DepthStencil: u32 {
        depth_test, set_depth_test: 0, 1;
        depth_write, set_depth_write: 1, 1;
        stencil_test, set_stencil_test: 2, 1;
        depth_compare, set_depth_compare: 3, 3;
        stencil_fail, set_stencil_fail: 6, 3;
        stencil_pass, set_stencil_pass: 9, 3;
        stencil_depth_fail, set_stencil_depth_fail: 12, 3;
        stencil_compare, set_stencil_compare: 15, 3;
    }
}
bit_fields! {
    /// [`StaticPipelineState::blend`].
    pub struct Blend: u32 {
        src_color, set_src_color: 0, 4;
        dst_color, set_dst_color: 4, 4;
        color_equation, set_color_equation: 8, 3;
        src_alpha, set_src_alpha: 11, 4;
        dst_alpha, set_dst_alpha: 15, 4;
        alpha_equation, set_alpha_equation: 19, 3;
        color_emulated, set_color_emulated: 22, 1;
        alpha_emulated, set_alpha_emulated: 23, 1;
    }
}
bit_fields! {
    /// [`VertexLayout::bindings`].
    pub struct VertexBinding: u16 {
        binding, set_binding: 0, 4;
        /// The same data for all vertices.
        fixed, set_fixed: 4, 1;
        byte_count, set_byte_count: 5, 11;
    }
}
bit_fields! {
    /// [`VertexLayout::attributes`].
    pub struct VertexAttribute: u32 {
        binding, set_binding: 0, 4;
        location, set_location: 4, 4;
        kind, set_kind: 8, 3;
        size, set_size: 11, 3;
        offset, set_offset: 14, 11;
    }
}

/// State that is part of a pipeline. Registers' values, not Vulkan's, so that it can go to disk.
/// Its bytes are the key, hence `Pod`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct StaticPipelineState {
    /// Hashes of vertex, geometry and fragment shader. 0 for none, and for the vertex shader that passes on what the CPU
    /// shaded. That of a geometry shader is here also if the device needs none, so that the state can be used on others.
    pub shaders: [u64; 3],
    /// `cal3ds_video::surface::PixelFormat` of colour and depth.
    pub attachments: [u32; 2],
    /// [`Rasterization`].
    pub rasterization: u32,
    /// [`DepthStencil`].
    pub depth_stencil: u32,
    pub blend_enable: u32,
    pub color_write_mask: u32,
    pub logic_op: u32,
    /// [`Blend`].
    pub blend: u32,
    pub vertex: VertexLayout,
    pub samples: u32,
    /// For passes whose colour attachment is an input of their subpass as well: every draw into a target that draws read
    /// at their own pixel.
    pub colour_input: u32,
    /// 0, so that there are no bytes without a value.
    pub padding: u32,
}
impl StaticPipelineState {
    pub fn raster(&self) -> Rasterization {
        Rasterization(self.rasterization)
    }
    pub fn depth(&self) -> DepthStencil {
        DepthStencil(self.depth_stencil)
    }
    pub fn blend(&self) -> Blend {
        Blend(self.blend)
    }
    pub fn hash64(&self) -> u64 {
        hash_struct(self)
    }
    /// The same for all states that can share a pipeline: what is set in the command buffer is left out.
    pub fn optimized_hash(&self, extended_dynamic_state: bool) -> u64 {
        let mut shared = *self;
        if extended_dynamic_state {
            (shared.rasterization, shared.depth_stencil) = (0, 0);
        }
        shared.hash64()
    }
    /// Whether a draw can change depth or stencil.
    pub fn writes_depth(&self, dynamic: &DynamicState) -> bool {
        let depth = self.depth();
        let has_stencil = self.attachments[1] == PixelFormat::D24S8 as u32;
        depth.depth_test() != 0 && depth.depth_write() != 0
            || has_stencil && depth.stencil_test() != 0 && dynamic.stencil_write_mask != 0
    }
    /// The colour mask a draw really has. A logic operation that keeps the target can be one of 0.
    pub fn final_color_write_mask(&self, device: &Device) -> u32 {
        build::final_color_write_mask(self, device.features.logic_op)
    }
}
/// State that is set in the command buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DynamicState {
    pub blend_color: u32,
    pub stencil_reference: u8,
    pub stencil_compare_mask: u8,
    pub stencil_write_mask: u8,
    /// Left, top, width and height.
    pub viewport: [f32; 4],
    /// The depth range of the viewport: that of the PICA if the shader does not write depth.
    pub depth_range: [f32; 2],
    /// Left, lowest row, width and height.
    pub scissor: [i32; 4],
}
impl Default for DynamicState {
    fn default() -> Self {
        Self {
            blend_color: 0,
            stencil_reference: 0,
            stencil_compare_mask: 0,
            stencil_write_mask: 0,
            viewport: [0.0; 4],
            depth_range: [0.0, 1.0],
            scissor: [0; 4],
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct VertexLayout {
    /// [`VertexBinding`].
    pub bindings: [u16; 13],
    pub binding_count: u8,
    pub attribute_count: u8,
    /// [`VertexAttribute`]: binding 0..4, location 4..8, type 8..11, size 11..14, offset 14..25.
    pub attributes: [u32; 16],
}

/// The number of a stand-in fragment shader, where a pipeline has the hash of a configuration for any other: this plus the
/// variant, plus [`STAND_IN_STRIDE`] times how coarsely the pipeline shades. Coarser shading is part of the number because
/// it is part of the pipeline: a game draws to targets of more than one scale in a frame.
pub const STAND_IN_SHADER: u64 = 0x5354_414E_4449_4E00;
pub const STAND_IN_STRIDE: u64 = 32;
pub fn is_stand_in(fragment_shader: u64) -> bool {
    (STAND_IN_SHADER..STAND_IN_SHADER + 4 * STAND_IN_STRIDE).contains(&fragment_shader)
}
/// Two to the power of this is the side of the square of pixels that a fragment is for.
fn stand_in_rate(fragment_shader: u64) -> u32 {
    if is_stand_in(fragment_shader) { ((fragment_shader - STAND_IN_SHADER) / STAND_IN_STRIDE) as u32 } else { 0 }
}

/// A pipeline and all the state it is drawn with, also what is set in the command buffer.
pub struct Pipeline {
    pub state: StaticPipelineState,
    built: Arc<Built>,
}
impl Pipeline {
    pub fn is_ready(&self) -> bool {
        self.built.is_ready()
    }
}

/// How long the caller can wait for a pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildFor {
    /// A draw that must show: builds on this thread if no worker has begun.
    WaitingDraw,
    /// A draw that can be left out or shown by the stand-in.
    Draw,
    /// No draw asks for it yet: the stand-in's pipelines, and those of a depth pass. It goes to disk like any other.
    Background,
}

/// Sets and dynamic offsets of a draw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bindings {
    pub sets: [vk::DescriptorSet; 3],
    pub offsets: [u32; 3],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum SetKind {
    Buffer,
    Texture,
    Utility,
}

/// Shaders for as long as somebody has them, by hash and stage.
type Shaders = Mutex<HashMap<(u64, vk::ShaderStageFlags), Weak<Shader>>>;
/// Shaders that do not depend on the title: those of the stand-in, and those that pass vertices on.
struct CommonShaders {
    all: Shaders,
    /// By whether the top screen has another shape.
    trivial: [Arc<Shader>; 2],
}
#[derive(Default)]
struct TitlePipelines {
    /// By [`StaticPipelineState::hash64`].
    by_state: HashMap<u64, Arc<Pipeline>>,
    /// By [`StaticPipelineState::optimized_hash`].
    built: HashMap<u64, Arc<Built>>,
    /// States that are on disk.
    stored: HashSet<u64>,
    /// Pipelines from the disk that a worker still builds.
    loading: Vec<Arc<Built>>,
}
/// Makes the shaders and the pipelines of a title.
pub struct Builds {
    core: Arc<Core>,
    workers: Arc<Workers>,
    common: Arc<CommonShaders>,
    /// The title's own. They are not shared: a title keeps on disk what it makes, and its settings are in them.
    shaders: Shaders,
    parts: Arc<Parts>,
    profile: Arc<Mutex<Profile>>,
    pipelines: Mutex<TitlePipelines>,
}
/// Which shader of a stored pipeline is not stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MissingShader(pub vk::ShaderStageFlags);

impl Builds {
    fn new(core: Core, profile: Profile) -> Self {
        let device = core.device.clone();
        let basis = !profile.geometry_shader && !profile.shader_barycentric;
        let vertex = vk::ShaderStageFlags::VERTEX;
        let trivial = [false, true].map(|wide| {
            let spirv = vs_spirv::trivial_vertex(profile.clip_planes, wide, basis);
            let shader = Shader::new(&device, wide.into(), vertex, Box::new(move || Ok(spirv)));
            shader.compile_if_unclaimed();
            Arc::new(shader)
        });
        let all = trivial.iter().map(|shader| ((shader.hash, vertex), Arc::downgrade(shader))).collect();
        let workers = Arc::new(Workers::new());
        let _ = core.workers.set(Arc::downgrade(&workers));
        Self {
            core: Arc::new(core),
            workers,
            common: Arc::new(CommonShaders { all: Mutex::new(all), trivial }),
            shaders: Default::default(),
            parts: Arc::new(Parts::new(&device)),
            profile: Arc::new(Mutex::new(profile)),
            pipelines: Default::default(),
        }
    }
    /// With the same workers, and no shaders and pipelines yet.
    fn for_another_title(&self) -> Self {
        Self {
            core: self.core.clone(),
            workers: self.workers.clone(),
            common: self.common.clone(),
            shaders: Default::default(),
            parts: Arc::new(Parts::new(&self.core.device)),
            profile: self.profile.clone(),
            pipelines: Default::default(),
        }
    }
    pub fn device(&self) -> &Arc<Device> {
        &self.core.device
    }
    pub fn profile(&self) -> Profile {
        *self.profile.lock()
    }
    /// If not, no geometry shaders have to be made. They are noted on disk all the same, for other devices.
    pub fn uses_geometry_shaders(&self) -> bool {
        self.core.uses_geometry_shaders()
    }

    fn insert(&self, hash: u64, stage: vk::ShaderStageFlags, make: impl FnOnce() -> Shader) -> (Arc<Shader>, bool) {
        let mut all = self.shaders_with(hash, stage).lock();
        if let Some(shader) = all.get(&(hash, stage)).and_then(Weak::upgrade) {
            return (shader, false);
        }
        let shader = Arc::new(make());
        all.insert((hash, stage), Arc::downgrade(&shader));
        (shader, true)
    }
    pub fn find_shader(&self, hash: u64, stage: vk::ShaderStageFlags) -> Option<Arc<Shader>> {
        self.shaders_with(hash, stage).lock().get(&(hash, stage))?.upgrade()
    }
    fn shaders_with(&self, hash: u64, stage: vk::ShaderStageFlags) -> &Shaders {
        let is_common = match stage {
            vk::ShaderStageFlags::VERTEX => hash <= WIDE_TRIVIAL_VERTEX_SHADER,
            vk::ShaderStageFlags::FRAGMENT => is_stand_in(hash),
            _ => false,
        };
        if is_common { &self.common.all } else { &self.shaders }
    }
    /// Passes on vertices that the CPU shaded.
    pub fn trivial_vertex_shader(&self, wide: bool) -> Arc<Shader> {
        self.common.trivial[usize::from(wide)].clone()
    }
    /// From SPIR-V of the generators or of the disk cache. One with that hash is given again as long as it is in use.
    pub fn shader(&self, hash: u64, stage: vk::ShaderStageFlags, spirv: Vec<u32>) -> Arc<Shader> {
        let make = || Shader::new(&self.core.device, hash, stage, Box::new(move || Ok(spirv)));
        let (shader, _) = self.insert(hash, stage, make);
        shader.compile_if_unclaimed();
        shader
    }
    /// `generate` runs on a worker, or on the thread that comes to need the shader before a worker has begun.
    pub fn shader_in_background(
        &self,
        hash: u64,
        stage: vk::ShaderStageFlags,
        generate: impl FnOnce() -> Option<Vec<u32>> + Send + 'static,
    ) -> Arc<Shader> {
        let generate = move || generate().ok_or_else(|| "it was not generated".to_owned());
        let make = || Shader::new(&self.core.device, hash, stage, Box::new(generate));
        let (shader, is_new) = self.insert(hash, stage, make);
        if is_new {
            let shader = shader.clone();
            self.in_background(move || {
                shader.compile_if_unclaimed();
            });
        }
        shader
    }
    /// Runs something on the shader workers that no draw waits for.
    pub fn in_background(&self, job: impl FnOnce() + Send + 'static) {
        self.workers.shaders.queue(move || {
            workers::place_worker(true, 0);
            job();
        });
    }

    fn parts(&self) -> Option<Arc<Parts>> {
        let in_parts = self.core.device.features.pipeline_library && !Experiment::MonolithicPipelines.on();
        in_parts.then(|| self.parts.clone())
    }
    fn shaders_of(&self, state: &StaticPipelineState) -> Result<[Option<Arc<Shader>>; 3], MissingShader> {
        let [vertex, geometry, fragment] = state.shaders;
        let find = |hash, stage| self.find_shader(hash, stage).map(Some).ok_or(MissingShader(stage));
        Ok([
            find(vertex, vk::ShaderStageFlags::VERTEX)?,
            // Not in the pipeline if the device needs none. Only here, so that its hash is in the state, which makes that
            // fit for other devices.
            if geometry != 0 && self.uses_geometry_shaders() {
                find(geometry, vk::ShaderStageFlags::GEOMETRY)?
            } else {
                None
            },
            if fragment != 0 { find(fragment, vk::ShaderStageFlags::FRAGMENT)? } else { None },
        ])
    }
    /// The pipeline for a state, not built if it is new, and whether the state is new to the disk.
    fn pipeline(&self, state: &StaticPipelineState) -> Result<(Arc<Pipeline>, bool), MissingShader> {
        let hash = state.hash64();
        let mut pipelines = self.pipelines.lock();
        if let Some(pipeline) = pipelines.by_state.get(&hash) {
            return Ok((pipeline.clone(), false));
        }
        let shared = state.optimized_hash(self.core.device.features.extended_dynamic_state);
        let built = match pipelines.built.get(&shared) {
            Some(built) => built.clone(),
            None => {
                let shaders = self.shaders_of(state)?;
                let built = Arc::new(Built::new(self.core.clone(), *state, shaders, self.parts()));
                pipelines.built.insert(shared, built.clone());
                built
            }
        };
        let pipeline = Arc::new(Pipeline { state: *state, built });
        pipelines.by_state.insert(hash, pipeline.clone());
        let is_new = pipelines.stored.insert(hash);
        Ok((pipeline, is_new))
    }
    /// Has a pipeline built that is on disk, ahead of any draw. Its shaders have to be there by now.
    pub fn build_stored(&self, state: &StaticPipelineState) -> Result<(), MissingShader> {
        self.pipelines.lock().stored.insert(state.hash64());
        let (pipeline, _) = self.pipeline(state)?;
        let built = &pipeline.built;
        // Several states can share a pipeline, which is asked for once.
        if !built.is_ready() && !built.is_pending() && !built.try_build(&self.workers, false, false) {
            self.pipelines.lock().loading.push(built.clone());
        }
        Ok(())
    }
    /// Forgets the pipelines, after a fault in the file they come from. None of them may have been drawn with.
    pub fn clear_pipelines(&self) {
        self.workers.wait_idle();
        self.workers.end_optimizer();
        *self.pipelines.lock() = TitlePipelines::default();
    }
    /// Until the pipelines of [`Self::build_stored`] are there.
    fn wait_loaded(&self) {
        let loading = std::mem::take(&mut self.pipelines.lock().loading);
        loading.iter().for_each(|built| built.wait());
    }
    /// The driver's cache for what the stand-in brings along, which is the same in every title. It must live until all
    /// pipelines are built. Null for the cache of the title.
    pub fn set_stand_in_driver_cache(&self, cache: vk::PipelineCache) {
        self.core.stand_in_driver.store(cache.as_raw(), Release);
    }

    /// What the host's version of a game's vertex shader has to do for this device.
    pub fn vs_extra(&self, config: &VsConfig) -> VsExtra {
        let profile = self.profile.lock();
        let mut extra = VsExtra {
            clip_planes: profile.clip_planes,
            // Only for lighting per fragment, which wants proper quaternions, and not if the fragment shader can see to them
            // itself.
            geometry_shader: self.uses_geometry_shaders() && config.lighting_disable == 0,
            accurate_mul: profile.accurate_mul,
            tangent_basis: !profile.geometry_shader && !profile.shader_barycentric,
            load_flags: [load::FLOAT; 16],
        };
        for [location, kind, size, _] in &config.attributes[..config.used_attributes.into()] {
            let format = self.core.device.vertex_format((*kind).into(), (*size).into());
            let flags = &mut extra.load_flags[usize::from(*location)];
            if format.needs_conversion {
                *flags = [load::SIGNED, load::UNSIGNED, load::SIGNED, load::FLOAT][usize::from(*kind)];
            }
            if format.needs_emulation {
                *flags |= load::ZERO_W;
            }
        }
        extra
    }
}

/// The disk cache makes its shaders with this. It does not own the builds, because jobs of the workers have it.
struct ForDisk(Weak<Builds>);
impl ForDisk {
    fn builds(&self) -> Arc<Builds> {
        self.0.upgrade().expect("the workers are done before the builds of a title go")
    }
}
impl MakeShader for ForDisk {
    fn compile(&self, hash: u64, stage: vk::ShaderStageFlags, spirv: &[u32]) -> Option<Arc<Shader>> {
        let shader = self.builds().shader(hash, stage, spirv.to_vec());
        // Another worker may be at the same one.
        shader.wait().is_some().then_some(shader)
    }
    fn compile_later(&self, hash: u64, stage: vk::ShaderStageFlags, make: MakeSpirv) -> Arc<Shader> {
        self.builds().shader_in_background(hash, stage, make)
    }
    fn queue(&self, job: Box<dyn FnOnce() + Send>) {
        self.builds().in_background(job);
    }
}

/// Pipelines bound, by what changed from the one bound before. For the log. A switch costs the GPU far more than a draw (on
/// an A650 about 2 us at 400 MHz against 0.6), as the driver renews the state of every stage and loads the shaders' code
/// again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SwitchCounts {
    pub draws: u32,
    pub switches: u32,
    /// Of the switches: only fixed state differs.
    pub same_shaders: u32,
    pub new_fragment: u32,
    pub new_vertex: u32,
    pub both_new: u32,
    /// Of those with the same shaders, where the state differs: blending, attachments, vertex layout, rasterization, depth
    /// and stencil. A switch may count in several.
    pub state_differs: [u32; 5],
}
impl SwitchCounts {
    fn note(&mut self, was: &StaticPipelineState, now: &StaticPipelineState) {
        self.switches += 1;
        let same_vertex = was.shaders[..2] == now.shaders[..2];
        let same_fragment = was.shaders[2] == now.shaders[2];
        *match (same_vertex, same_fragment) {
            (true, true) => &mut self.same_shaders,
            (true, false) => &mut self.new_fragment,
            (false, true) => &mut self.new_vertex,
            (false, false) => &mut self.both_new,
        } += 1;
        if same_vertex && same_fragment {
            let blending = |s: &StaticPipelineState| [s.blend_enable, s.color_write_mask, s.logic_op, s.blend];
            let attachments = |s: &StaticPipelineState| (s.attachments, s.samples, s.colour_input);
            let differs = [
                blending(was) != blending(now),
                attachments(was) != attachments(now),
                was.vertex != now.vertex,
                was.rasterization != now.rasterization,
                was.depth_stencil != now.depth_stencil,
            ];
            for (count, differs) in self.state_differs.iter_mut().zip(differs) {
                *count += u32::from(differs);
            }
        }
    }
}

/// What is kept of the titles before, while an applet runs in between.
struct Titles<T> {
    /// Always kept.
    first: u64,
    others: Vec<(u64, T)>,
}
impl<T> Titles<T> {
    fn take(&mut self, title: u64) -> Option<T> {
        let at = self.others.iter().position(|(other, _)| *other == title)?;
        Some(self.others.swap_remove(at).1)
    }
    /// Keeps the title that `now` takes the place of, and lets go of those that are not needed again.
    fn keep(&mut self, was: (u64, T), now: u64) {
        let is_applet = |title: u64| title >> 32 == 0x0004_0030;
        let (from_applet, first) = (is_applet(was.0), self.first);
        self.others.push(was);
        if from_applet {
            self.others.retain(|(title, _)| *title == first || !is_applet(*title));
        }
        if !is_applet(now) {
            self.others.retain(|(title, _)| *title == first);
        }
    }
}

/// What was last bound.
struct LastBound {
    pipeline: Arc<Pipeline>,
    dynamic: DynamicState,
}
/// [`PipelineCache`] without what belongs to the disk cache.
struct Cache {
    builds: Arc<Builds>,
    /// Of the three sets.
    heaps: [DescriptorHeap; 3],
    last: Option<LastBound>,
    counts: SwitchCounts,
    counted: StaticPipelineState,
    /// Pipelines that came up since the driver's cache was last stored, and when the first of them did.
    unsaved: Option<(u32, Instant)>,
    /// Where the load flags are, if anything is kept on disk.
    flags: Option<PathBuf>,
    /// Titles whose flag was set by this process.
    flagged: HashSet<u64>,
}
impl Cache {
    fn new(gfx: &Gfx, dirs: &UserDirs, settings: &Settings) -> Self {
        let device = &gfx.device;
        let heaps = descriptor_heaps(device, gfx.scheduler.ticks());
        let layouts = heaps.each_ref().map(DescriptorHeap::layout);
        let info = vk::PipelineLayoutCreateInfo::default().set_layouts(&layouts);
        // SAFETY: the layouts are those of the heaps.
        let layout = unsafe { device.raw.create_pipeline_layout(&info, None) };
        let layout = layout.unwrap_or_else(|error| fatal("No pipeline layout", error));
        let keep = settings.use_disk_shader_cache;
        let driver = DriverCache::new(device, dirs, keep);
        let core = Core::new(device, gfx.passes.cache(), layout, driver);
        Self {
            builds: Arc::new(Builds::new(core, device.profile(settings))),
            heaps,
            last: None,
            counts: SwitchCounts::default(),
            counted: Zeroable::zeroed(),
            unsaved: None,
            flags: keep.then(|| driver_cache::folder(dirs)),
            flagged: HashSet::new(),
        }
    }

    fn find(&mut self, state: &StaticPipelineState, build: BuildFor) -> Option<(Arc<Pipeline>, bool)> {
        // Most draws ask for the pipeline of the draw before them. Its state is at hand, and comparing with it is less than
        // hashing all of this one's and looking that up. Only a pipeline that is built: one that is not has to be asked
        // for, to get on with it.
        let last = self.last.as_ref().map(|last| &last.pipeline);
        let (pipeline, is_new) = match last.filter(|last| last.state == *state && last.is_ready()) {
            Some(last) => (last.clone(), false),
            None => {
                let missing = |MissingShader(stage)| {
                    log::error!(target: "Render.Vulkan", "A draw's {stage:?} shader is gone: {:X?}", state.shaders);
                };
                self.builds.pipeline(state).inspect_err(|error| missing(*error)).ok()?
            }
        };
        if is_new {
            self.unsaved = Some(self.unsaved.map_or((1, Instant::now()), |(count, first)| (count + 1, first)));
        }
        self.save_when_due();
        let (wait, for_draw) = (build == BuildFor::WaitingDraw, build != BuildFor::Background);
        let found = pipeline.is_ready() || pipeline.built.try_build(&self.builds.workers, wait, for_draw);
        if is_new && !found {
            // The caller gets no pipeline, but has to know that there is one more for the disk.
            return Some((pipeline, true));
        }
        (found || is_new).then_some((pipeline, is_new))
    }
    /// Stores the driver's cache some time after new pipelines came up, on a worker. It is otherwise only stored when the
    /// emulation shuts down in an orderly way, which on Android is the exception: what the driver compiled would be
    /// compiled again in the next session.
    fn save_when_due(&mut self) {
        /// New pipelines come in groups, with a new scene or effect. Some time after the first, the group has been through
        /// the workers, which this goes to the back of.
        const DELAY: Duration = Duration::from_secs(10);
        let workers = &self.builds.workers;
        match self.unsaved {
            Some((_, first)) if first.elapsed() < DELAY => return,
            Some((count, _)) => {
                log::info!(target: "Render.Vulkan", "Storing the driver's pipeline cache with {count} new pipelines");
                self.unsaved = None;
            }
            None => {
                // What the optimizer built since, once it has been done for a while, or once a good number has gathered: a
                // long list keeps it at work for a minute or two, and a session the system ends in that time, as it ends
                // most, would leave nothing of that work.
                let count = workers.take_optimized(DELAY, 128);
                if count == 0 {
                    return;
                }
                log::info!(
                    target: "Render.Vulkan",
                    "Storing the driver's pipeline cache with {count} pipelines built in one piece"
                );
            }
        }
        let core = self.builds.core.clone();
        workers.pipelines.queue(move || core.driver.save());
    }

    fn bind(
        &mut self,
        gfx: &mut Gfx,
        pipeline: &Arc<Pipeline>,
        now: &DynamicState,
        bindings: &Bindings,
        vertices: u32,
    ) {
        let last = self.last.take().filter(|_| !gfx.scheduler.is_dirty(Bound::Pipeline));
        let changes = last.as_ref().is_none_or(|last| !Arc::ptr_eq(&last.pipeline.built, &pipeline.built));
        self.counts.draws += 1;
        if changes {
            self.counts.note(&self.counted, &pipeline.state);
            self.counted = pipeline.state;
        }
        let was = last.map(|last| (last.dynamic, last.pipeline.state.raster(), last.pipeline.state.depth()));
        let (built, now, bindings) = (pipeline.built.clone(), *now, *bindings);
        let (raster, depth) = (pipeline.state.raster(), pipeline.state.depth());
        gfx.scheduler.record(move |device, commands| {
            let core = built.core();
            set_dynamic(device, commands, &now, was.as_ref().map(|(dynamic, ..)| dynamic));
            if let Some(functions) = &core.dynamic_state {
                set_extended(functions, commands, raster, depth, was.map(|(_, raster, depth)| (raster, depth)));
            }
            if changes {
                if !built.is_ready() {
                    let _trace = trace("Vulkan::WaitPipeline");
                    let _hitch = hitch_scope(Category::ShaderCompile, ScopeMode::AnyThread);
                    let start = Instant::now();
                    let how = if built.build_now_or_wait() { "built on the render thread" } else { "a worker had it" };
                    let waited = start.elapsed().as_secs_f64() * 1000.0;
                    if waited >= 4.0 {
                        log::info!(
                            target: "Render.Vulkan",
                            "A draw of {vertices} vertices waited {waited:.1} ms for its pipeline ({how})"
                        );
                    }
                }
                // SAFETY: it is built now, and kept until the GPU is done with it (`PipelineCache::switch_title`).
                unsafe { device.cmd_bind_pipeline(commands, vk::PipelineBindPoint::GRAPHICS, built.handle()) };
            }
            let Bindings { sets, offsets } = &bindings;
            let graphics = vk::PipelineBindPoint::GRAPHICS;
            // SAFETY: the sets are of the heaps the layout was made with, one offset for each dynamic buffer.
            unsafe { device.cmd_bind_descriptor_sets(commands, graphics, core.layout, 0, sets, offsets) };
        });
        self.last = Some(LastBound { pipeline: pipeline.clone(), dynamic: now });
        gfx.scheduler.mark_clean(Bound::Pipeline);
        gfx.scheduler.mark_clean(Bound::DescriptorSets);
    }

    fn flag(&self, title: u64) -> Option<PathBuf> {
        Some(self.flags.as_ref()?.join(format!("{title:016X}-loading.flag")))
    }
    fn load_crashed(&self, title: u64) -> bool {
        !self.flagged.contains(&title) && self.flag(title).is_some_and(|flag| files::exists(&flag))
    }
    /// Loads the driver's cache of a title, and with `load` the shaders and pipelines. Some drivers crash while they build
    /// the cached pipelines, and the crash would then repeat on every load. A file is there meanwhile, by which the next
    /// load can tell and warn the user.
    fn load(&mut self, title: u64, progress: LoadProgress<'_>, load: impl FnOnce(&mut Self)) {
        // Loading has all cores. What is still being built when the game goes on is held back.
        workers::set_background_throttled(false);
        let flag = self.flag(title).filter(|_| self.flags.as_deref().is_some_and(driver_cache::make_folder));
        let flag = flag.filter(|flag| {
            self.flagged.insert(title);
            let failed = |error: &std::io::Error| {
                log::error!(target: "Render.Vulkan", "Failed to create the load flag of title_id={title:016X}: {error}");
            };
            files::create_empty(flag).inspect_err(failed).is_ok()
        });
        progress(LoadStage::Build, 0, 1, "Driver Pipeline Cache");
        self.builds.core.driver.load(title);
        progress(LoadStage::Build, 1, 1, "Driver Pipeline Cache");
        load(self);
        if let Some(flag) = flag {
            let builds = self.builds.clone();
            self.builds.workers.pipelines.queue(move || {
                workers::place_worker(true, 0);
                builds.wait_loaded();
                if let Err(error) = files::delete(&flag) {
                    log::error!(target: "Render.Vulkan", "The load flag of title_id={title:016X} stays: {error}");
                }
            });
        }
        workers::set_background_throttled(true);
    }
    /// Before pipelines or the driver's cache go.
    fn finish_builds(&self) {
        self.builds.workers.wait_idle();
        self.builds.workers.end_optimizer();
    }
    /// The builds of a title that has none yet take the place of the ones in use, which are returned. No command may be
    /// under way that draws with those once they are dropped.
    fn replace_builds(&mut self, builds: Option<Arc<Builds>>) -> Arc<Builds> {
        self.last = None;
        let builds = builds.unwrap_or_else(|| Arc::new(self.builds.for_another_title()));
        std::mem::replace(&mut self.builds, builds)
    }
}
impl Drop for Cache {
    fn drop(&mut self) {
        self.finish_builds();
        self.builds.core.driver.save();
    }
}

fn descriptor_heaps(device: &Arc<Device>, ticks: &Arc<Ticks>) -> [DescriptorHeap; 3] {
    use vk::{DescriptorType as Type, ShaderStageFlags as Stage};
    let binding = |(number, (kind, stages)): (usize, (Type, Stage))| {
        vk::DescriptorSetLayoutBinding::default()
            .binding(number as u32)
            .descriptor_type(kind)
            .descriptor_count(1)
            .stage_flags(stages)
    };
    let geometry = if device.features.geometry_shader { Stage::GEOMETRY } else { Stage::empty() };
    let buffers = [
        (Type::UNIFORM_BUFFER_DYNAMIC, Stage::VERTEX),
        (Type::UNIFORM_BUFFER_DYNAMIC, Stage::VERTEX | geometry),
        (Type::UNIFORM_BUFFER_DYNAMIC, Stage::FRAGMENT),
        (Type::UNIFORM_TEXEL_BUFFER, Stage::FRAGMENT),
        (Type::UNIFORM_TEXEL_BUFFER, Stage::FRAGMENT),
        (Type::UNIFORM_TEXEL_BUFFER, Stage::FRAGMENT),
    ];
    // The three texture units, and the colour target for blending in the shader.
    let textures = [(Type::COMBINED_IMAGE_SAMPLER, Stage::FRAGMENT); 4];
    let utility = [
        // The target of shadow rendering.
        (Type::STORAGE_IMAGE, Stage::FRAGMENT),
        // The normal map of a texture pack.
        (Type::COMBINED_IMAGE_SAMPLER, Stage::FRAGMENT),
        // The colour attachment of the pass, for a shader that reads the pixel it writes.
        (Type::INPUT_ATTACHMENT, Stage::FRAGMENT),
    ];
    let heap = |bindings: &[(Type, Stage)], count| {
        let bindings: Vec<_> = bindings.iter().copied().enumerate().map(binding).collect();
        DescriptorHeap::with_count(device, ticks, &bindings, count)
    };
    [heap(&buffers, 32), heap(&textures, 1024), heap(&utility, 32)]
}

/// Sets what differs from what is set, if that is known.
fn set_dynamic(device: &ash::Device, commands: vk::CommandBuffer, now: &DynamicState, was: Option<&DynamicState>) {
    macro_rules! differs {
        ($($field:ident),*) => { was.is_none_or(|was| $(was.$field != now.$field)||*) };
    }
    let faces = vk::StencilFaceFlags::FRONT_AND_BACK;
    // SAFETY: all of these are dynamic in every pipeline of this module.
    unsafe {
        if differs!(viewport, depth_range) {
            let ([x, y, width, height], [min_depth, max_depth]) = (now.viewport, now.depth_range);
            device.cmd_set_viewport(commands, 0, &[vk::Viewport { x, y, width, height, min_depth, max_depth }]);
        }
        if differs!(scissor) {
            let [x, y, width, height] = now.scissor;
            let extent = vk::Extent2D { width: width as u32, height: height as u32 };
            device.cmd_set_scissor(commands, 0, &[vk::Rect2D { offset: vk::Offset2D { x, y }, extent }]);
        }
        if differs!(stencil_compare_mask) {
            device.cmd_set_stencil_compare_mask(commands, faces, now.stencil_compare_mask.into());
        }
        if differs!(stencil_write_mask) {
            device.cmd_set_stencil_write_mask(commands, faces, now.stencil_write_mask.into());
        }
        if differs!(stencil_reference) {
            device.cmd_set_stencil_reference(commands, faces, now.stencil_reference.into());
        }
        if differs!(blend_color) {
            device.cmd_set_blend_constants(commands, &formats::color_rgba8(now.blend_color));
        }
    }
}
/// The state that is part of the pipeline without the extension.
fn set_extended(
    functions: &ash::ext::extended_dynamic_state::Device,
    commands: vk::CommandBuffer,
    raster: Rasterization,
    depth: DepthStencil,
    was: Option<(Rasterization, DepthStencil)>,
) {
    let raster_differs = |get: fn(Rasterization) -> u32| was.is_none_or(|(was, _)| get(was) != get(raster));
    let depth_differs = |get: fn(DepthStencil) -> u32| was.is_none_or(|(_, was)| get(was) != get(depth));
    // SAFETY: the extension is on, and all of these are dynamic in every pipeline then.
    unsafe {
        if raster_differs(Rasterization::cull_mode) || raster_differs(Rasterization::flipped) {
            let (mode, front) = formats::cull(raster.cull_mode(), raster.flipped() != 0);
            functions.cmd_set_cull_mode(commands, mode);
            functions.cmd_set_front_face(commands, front);
        }
        if depth_differs(DepthStencil::depth_compare) {
            functions.cmd_set_depth_compare_op(commands, formats::compare(depth.depth_compare()));
        }
        if depth_differs(DepthStencil::depth_test) {
            functions.cmd_set_depth_test_enable(commands, depth.depth_test() != 0);
        }
        if depth_differs(DepthStencil::depth_write) {
            functions.cmd_set_depth_write_enable(commands, depth.depth_write() != 0);
        }
        if raster_differs(Rasterization::topology) {
            functions.cmd_set_primitive_topology(commands, formats::topology(raster.topology()));
        }
        if depth_differs(DepthStencil::stencil_test) {
            functions.cmd_set_stencil_test_enable(commands, depth.stencil_test() != 0);
        }
        // The operations and the comparison, which are next to each other.
        if depth_differs(|depth| depth.0 >> 6) {
            functions.cmd_set_stencil_op(
                commands,
                vk::StencilFaceFlags::FRONT_AND_BACK,
                formats::stencil_op(depth.stencil_fail()),
                formats::stencil_op(depth.stencil_pass()),
                formats::stencil_op(depth.stencil_depth_fail()),
                formats::compare(depth.stencil_compare()),
            );
        }
    }
}

/// The GPU must be done with it before it is dropped, and with the stand-in's driver cache after it.
pub struct PipelineCache {
    /// First: it waits for the workers.
    cache: Cache,
    pub disk: DiskCache,
    /// Of the next draw. [`Self::acquire_set`] puts sets here, the offsets are the caller's.
    pub bindings: Bindings,
    dirs: Arc<UserDirs>,
    title: u64,
    /// The caches of the title were loaded, or were tried to.
    loaded: bool,
    /// Changes when the shaders of another title take the place of these.
    generation: u64,
    others: Titles<(DiskCache, Arc<Builds>)>,
}
impl PipelineCache {
    /// Loads nothing yet.
    pub fn new(gfx: &mut Gfx, dirs: Arc<UserDirs>, settings: &Arc<Settings>, title_id: u64) -> Self {
        let cache = Cache::new(gfx, &dirs, settings);
        Self {
            disk: disk_of(&cache.builds, &dirs, title_id),
            cache,
            bindings: Bindings::default(),
            dirs,
            title: title_id,
            loaded: false,
            generation: 0,
            others: Titles { first: title_id, others: Vec::new() },
        }
    }
    /// The driver's pipeline cache and the disk cache of the title. Not to be called if [`Self::load_crashed`].
    pub fn load(&mut self, gfx: &mut Gfx, stop: &AtomicBool, progress: LoadProgress<'_>) {
        // Pipelines of the caches that go may still be on the workers' lists, and shaders of theirs too.
        self.cache.finish_builds();
        if self.loaded {
            gfx.finish();
            self.cache.replace_builds(None);
            self.disk = disk_of(&self.cache.builds, &self.dirs, self.title);
        }
        self.others = Titles { first: self.title, others: Vec::new() };
        self.generation += 1;
        self.loaded = true;
        let Self { cache, disk, .. } = self;
        cache.load(self.title, progress, |cache| load_disk(cache, disk, gfx, stop, progress));
    }
    /// Takes the caches of another title. Those of the one before are kept if that comes back: a game after an applet.
    pub fn switch_title(&mut self, gfx: &mut Gfx, title_id: u64, stop: &AtomicBool, progress: LoadProgress<'_>) {
        if self.loaded && self.title == title_id {
            log::debug!(
                target: "Render.Vulkan",
                "Skipping pipeline cache switch - already using cache for title_id={title_id:016X}"
            );
            return;
        }
        log::info!(target: "Render.Vulkan", "Switching pipeline cache to title_id={title_id:016X}");
        // Pipelines are dropped below, which the workers may still have on their lists, and what they build now belongs into
        // the cache that is stored here. What the optimizer has not begun of them is taken off its list before the title's
        // own stored pipelines come onto it: those stay there, and are built in one piece while the game runs.
        workers::set_background_throttled(false);
        self.cache.finish_builds();
        gfx.finish();
        if self.loaded {
            self.cache.builds.core.driver.save();
        }
        let known = self.others.take(title_id);
        let is_known = known.is_some();
        let (disk, builds) = known.unwrap_or_else(|| {
            let builds = Arc::new(self.cache.builds.for_another_title());
            (disk_of(&builds, &self.dirs, title_id), builds)
        });
        let was = (std::mem::replace(&mut self.disk, disk), self.cache.replace_builds(Some(builds)));
        let was = (std::mem::replace(&mut self.title, title_id), was);
        if self.loaded {
            self.others.keep(was, title_id);
        } else {
            self.others.first = title_id;
        }
        self.cache.builds.shaders.lock().retain(|_, shader| shader.strong_count() != 0);
        self.generation += 1;
        self.loaded = true;

        let Self { cache, disk, .. } = self;
        cache.load(title_id, &|_, _, _, _| {}, |cache| {
            if !is_known {
                load_disk(cache, disk, gfx, stop, progress);
            }
            // The title's stored pipelines are put together from their parts before the game goes on (nothing is held back
            // meanwhile). The optimizer is not waited for: it would take a tenth of a second and more over each of them,
            // with nothing drawn until it was through its list, as often as a save state was loaded.
            cache.builds.workers.wait_idle();
        });
    }
    /// The driver crashed while it read this title's cache the last time.
    pub fn load_crashed(&self, title_id: u64) -> bool {
        self.cache.load_crashed(title_id)
    }
    /// The title the caches are of.
    pub fn title(&self) -> u64 {
        self.title
    }
    /// Shaders that were found while this was another number may not be used any more.
    pub fn generation(&self) -> u64 {
        self.generation
    }
    /// What shaders and pipelines of this title are made with.
    pub fn builds(&self) -> &Arc<Builds> {
        &self.cache.builds
    }
    /// A setting of the title that [`Self::load`] or [`Self::switch_title`] is called for next.
    pub fn set_accurate_mul(&mut self, on: bool) {
        self.cache.builds.profile.lock().accurate_mul = on;
    }
    /// A free set for the next draw, which is also bound with it.
    pub fn acquire_set(&mut self, kind: SetKind) -> vk::DescriptorSet {
        let set = self.cache.heaps[kind as usize].commit();
        self.bindings.sets[kind as usize] = set;
        set
    }
    /// `None` while it is being built. For [`BuildFor::WaitingDraw`] it may not be ready: the commands wait for it.
    /// Records nothing. `pass` is any that the draw could be in: the state says the rest.
    pub fn find(
        &mut self,
        _gfx: &mut Gfx,
        state: &StaticPipelineState,
        pass: &PassKey,
        build: BuildFor,
    ) -> Option<Arc<Pipeline>> {
        debug_assert_eq!(
            (pass.colour as u32, pass.depth as u32, u32::from(pass.samples), u32::from(pass.colour_input)),
            (state.attachments[0], state.attachments[1], state.samples, state.colour_input),
            "the pipeline is for another pass"
        );
        let (pipeline, is_new) = self.cache.find(state, build)?;
        if is_new {
            log::info!(target: "Render.Vulkan", "New Pipeline {:016X}", state.hash64());
            self.disk.note_pipeline(state);
        }
        (build == BuildFor::WaitingDraw || pipeline.is_ready()).then_some(pipeline)
    }
    pub fn bind(&mut self, gfx: &mut Gfx, pipeline: &Arc<Pipeline>, dynamic: &DynamicState, bindings: &Bindings) {
        self.bind_draw(gfx, pipeline, dynamic, bindings, 0);
    }
    /// `vertices` is for the log: what a draw that had to wait was.
    pub fn bind_draw(
        &mut self,
        gfx: &mut Gfx,
        pipeline: &Arc<Pipeline>,
        dynamic: &DynamicState,
        bindings: &Bindings,
        vertices: u32,
    ) {
        self.cache.bind(gfx, pipeline, dynamic, bindings, vertices);
    }
    /// Since the last call.
    pub fn take_switch_counts(&mut self) -> SwitchCounts {
        std::mem::take(&mut self.cache.counts)
    }
    /// Whether the fragment shader has to blend colour and alpha itself: with minimum or maximum.
    pub fn blend_emulation(&self, regs: &RegsInternal) -> [bool; 2] {
        blend_emulation(regs, &self.cache.builds.profile())
    }
    /// From SPIR-V of the generators or of the disk cache.
    pub fn shader(&mut self, hash: u64, stage: vk::ShaderStageFlags, spirv: Vec<u32>) -> Arc<Shader> {
        self.cache.builds.shader(hash, stage, spirv)
    }
    /// The source is made on the worker as well.
    pub fn shader_in_background(
        &mut self,
        hash: u64,
        stage: vk::ShaderStageFlags,
        generate: Box<dyn FnOnce() -> Option<Vec<u32>> + Send>,
    ) -> Arc<Shader> {
        self.cache.builds.shader_in_background(hash, stage, generate)
    }
}
fn disk_of(builds: &Arc<Builds>, dirs: &Arc<UserDirs>, title: u64) -> DiskCache {
    let mut disk = DiskCache::new(dirs.clone(), title, builds.profile());
    disk.connect(Arc::new(ForDisk(Arc::downgrade(builds))));
    disk
}
/// Has everything built that the title used before.
fn load_disk(cache: &Cache, disk: &mut DiskCache, gfx: &mut Gfx, stop: &AtomicBool, progress: LoadProgress<'_>) {
    disk.set_accurate_mul(cache.builds.profile().accurate_mul);
    if cache.flags.is_none() {
        return;
    }
    disk.load(gfx, stop, progress);
    for stored in disk.take_stored_pipelines() {
        if let Err(MissingShader(stage)) = cache.builds.build_stored(&stored.state) {
            log::error!(target: "Render.Vulkan", "The {stage:?} shader of a stored pipeline is gone");
        }
    }
}
fn blend_emulation(regs: &RegsInternal, profile: &Profile) -> [bool; 2] {
    let mut config = FsConfig::new(regs);
    config.apply_profile(profile);
    let FramebufferFsConfig { rgb_blend, alpha_blend, .. } = config.framebuffer;
    let by_shader = [BlendEquation::MIN.0, BlendEquation::MAX.0];
    [rgb_blend, alpha_blend].map(|[equation, ..]| by_shader.contains(&equation))
}

/// Compiles GLSL on the device: fragment shaders that the SPIR-V generator leaves out, and the user's
/// post-processing shaders. Our own shaders are compiled before the build; see `shaders/README.md`.
///
/// naga has no combined image samplers, so `sampler2D` uniforms are rewritten to a texture and a sampler
/// at the same binding. Vulkan lets both read one combined descriptor.
///
/// Geometry shaders, and functions with samplers as parameters, are errors: naga has neither. An error is in the log with
/// the source.
pub fn compile_glsl(source: &str, stage: vk::ShaderStageFlags, defines: &[(&str, &str)]) -> Result<Vec<u32>, String> {
    glsl::compile(source, stage, defines)
}
pub fn shader_module(device: &Device, spirv: &[u32]) -> Result<vk::ShaderModule, vk::Result> {
    let info = vk::ShaderModuleCreateInfo::default().code(spirv);
    // SAFETY: the code lives through the call. What it does is up to who made it, as with any shader.
    unsafe { device.raw.create_shader_module(&info, None) }
}
