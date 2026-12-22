// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-shader-disk-cache`: Shader and pipeline disk cache, vertex/fragment/geometry shader lookup.
// Ported from azahar-rf src/video_core/renderer_vulkan/vk_shader_disk_cache.{h,cpp}. Copyright 2026 Citra Emulator
// Project / Azahar Emulator Project.
//!
//! Finds or makes the shaders of a draw, and keeps shaders and pipelines on disk. The file format is a
//! new one with a version: files of the C++ emulator are not read.
//!
//! - `store` is the format, `load` reads the files when a title starts.
//! - A shader's [`Shader::hash`] is that of the configuration it was made for first. It goes into
//!   [`StaticPipelineState::shaders`]: other than a hash of the code it stays when the generators change, so the list of
//!   pipelines outlives an update. Several configurations can give the same vertex shader, and then share one.
//! - The cache compiles through [`MakeShader`], which whoever has the device and the workers gives to
//!   [`DiskCache::connect`].
//!
//! Where it differs from the C++:
//!
//! - Built pipelines are kept by `PipelineCache`. Those of the last session are in [`DiskCache::take_stored_pipelines`].
//! - A vertex shader that comes from GLSL is compiled before it is handed out. If it does not compile, the CPU shades.
//!   The C++ hands it out before.
//! - A configuration without a usable vertex shader is not tried again, also when nothing is made in the background.
//! - Shaders with normals from a texture pack have keys of their own and are made from GLSL. In the C++ they share the key
//!   of those without, and the SPIR-V generator leaves the normals out.
//! - A damaged file keeps what comes before the damage.

use crate::Gfx;
use crate::pipelines::{Shader, StaticPipelineState, VertexLayout, compile_glsl};
use ash::vk;
use bytemuck::{Pod, Zeroable, bytes_of, cast_slice};
use cal3ds_common::files::{UserDirs, UserPath};
use cal3ds_common::hitch_tracker::{Category, ScopeMode, hitch_scope};
use cal3ds_common::host::ThreadWorker;
use cal3ds_common::logging::trace_markers::{Counter, trace_count};
use cal3ds_common::logging::{Experiment, PROFILING, trace};
use cal3ds_common::math::{HashKeyMap, hash_combine, hash_struct, hash64};
use cal3ds_common::settings::build::SHADER_CACHE_VERSION;
use cal3ds_pica::fs_config::FsConfig;
use cal3ds_pica::rasterizer::LoadProgress;
use cal3ds_pica::regs::{RegsInternal, ScissorMode, VertexAttributeFormat};
use cal3ds_pica::shader::{PROGRAM_WORDS, ShaderSetup};
use cal3ds_pica::shader_gen::{GsConfig, Profile, VsConfig, VsExtra, load as load_flag};
use cal3ds_pica::{PicaState, frame_state, fs_spirv, glsl, vs_spirv};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering, fence};
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use store::{EntryKind, Writer};

mod load;
mod relax;
mod store;
#[cfg(test)]
pub(crate) mod tests;

const LOG: &str = "Render.Vulkan";

/// [`Shader::hash`] of [`DiskCache::trivial_vertex_shader`].
pub const TRIVIAL_VERTEX_SHADER: u64 = 0;
pub const WIDE_TRIVIAL_VERTEX_SHADER: u64 = 1;

#[derive(Clone)]
pub enum VertexShader<S = Shader> {
    Ready(Arc<S>),
    /// Its source is made on a worker. Shade on the CPU, or leave the draw out.
    Pending,
    /// Shade on the CPU.
    Unusable,
}
/// What a draw adds to the registers for its fragment shader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FragmentOptions {
    pub custom_normal: bool,
    pub depth_from_viewport: bool,
    pub host_scissor: bool,
    pub color_unused: bool,
    pub rows_from_top: u32,
    /// Lighting tables that are 0, and those that are 1, everywhere.
    pub flat_zero: u32,
    pub flat_one: u32,
    /// Texture units that read the pixel being drawn.
    pub own_pixel: u32,
    /// The resolution factor is not 1, so the host picks the level of detail. A factor of 0 follows the window, which is
    /// above the console's as a rule, and counts as one of these.
    pub hardware_lod: bool,
}

/// Compiles for the cache. `S` is [`Shader`] but for tests.
///
/// Jobs hold on to what they need of the cache and to the `MakeShader`. So its owner waits for the shader workers before
/// it lets go of a cache or of the workers, and the `MakeShader` does not own them.
pub trait MakeShader<S = Shader>: Send + Sync {
    /// On this thread. `None` if the driver does not take it.
    fn compile(&self, hash: u64, stage: vk::ShaderStageFlags, spirv: &[u32]) -> Option<Arc<S>>;
    /// `make` runs once, on a worker or in the build of a pipeline that needs the shader before a worker has come to it.
    /// `None` from it leaves a shader that does not work.
    fn compile_later(&self, hash: u64, stage: vk::ShaderStageFlags, make: MakeSpirv) -> Arc<S>;
    /// For the shader workers, in the background.
    fn queue(&self, job: Box<dyn FnOnce() + Send>);
}
pub type MakeSpirv = Box<dyn FnOnce() -> Option<Vec<u32>> + Send>;

/// A pipeline of an earlier session, with shaders that are compiled. Those that it does not have are `None`.
pub struct StoredPipeline<S = Shader> {
    pub state: StaticPipelineState,
    /// As [`StaticPipelineState::shaders`].
    pub shaders: [Option<Arc<S>>; 3],
}

/// With its hash.
type Made<S> = (u64, Arc<S>);

/// Vertex shaders by the hash of their source, and the programs that the file has. Workers add to them too.
struct VertexSources<S> {
    shaders: HashKeyMap<Made<S>>,
    programs: HashSet<u64>,
}
impl<S> Default for VertexSources<S> {
    fn default() -> Self {
        Self { shaders: HashKeyMap::default(), programs: HashSet::default() }
    }
}
/// Set by a worker: `None` if there is no usable shader.
type Generation<S> = Arc<OnceLock<Option<Made<S>>>>;

/// A `VertexConfig` in the file.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct StoredVertexConfig {
    program: u64,
    source: u64,
    config: VsConfig,
}

/// The shaders and the list of pipelines of one title.
pub struct DiskCache<S = Shader> {
    title_id: u64,
    dirs: Arc<UserDirs>,
    profile: Profile,
    /// `None` keeps everything off the disk.
    version: Option<&'static str>,
    make: Option<Arc<dyn MakeShader<S>>>,

    /// By configuration. `None` if it has no usable shader.
    vertex: HashKeyMap<Option<Made<S>>>,
    vertex_sources: Arc<Mutex<VertexSources<S>>>,
    /// By configuration, until the drawing thread has taken the result.
    generations: HashKeyMap<Generation<S>>,
    fragment: HashKeyMap<Arc<S>>,
    /// `None` where the host needs none, or the driver did not take it.
    geometry: HashKeyMap<Option<Arc<S>>>,
    trivial_vertex: [Option<Arc<S>>; 2],
    pipelines: HashSet<u64>,
    stored_pipelines: Vec<StoredPipeline<S>>,

    writer: Arc<ThreadWorker>,
    /// By [`load::FileKind`]. `None` until it is loaded.
    files: [Option<Arc<Writer>>; 4],
}

impl<S: Send + Sync + 'static> DiskCache<S> {
    pub fn new(dirs: Arc<UserDirs>, title_id: u64, profile: Profile) -> Self {
        Self {
            title_id,
            dirs,
            profile,
            // A build for development knows none, which would leave the tests without files.
            version: SHADER_CACHE_VERSION.or(cfg!(test).then_some("tests")),
            make: None,
            vertex: HashKeyMap::default(),
            vertex_sources: Arc::default(),
            generations: HashKeyMap::default(),
            fragment: HashKeyMap::default(),
            geometry: HashKeyMap::default(),
            trivial_vertex: [None, None],
            pipelines: HashSet::default(),
            stored_pipelines: Vec::new(),
            writer: Arc::new(ThreadWorker::new(1, "ShaderCacheFile")),
            files: Default::default(),
        }
    }
    /// Before anything else.
    pub fn connect(&mut self, make: Arc<dyn MakeShader<S>>) {
        self.make = Some(make);
    }
    pub fn title_id(&self) -> u64 {
        self.title_id
    }
    /// For the shaders made from now on, so before [`load`](Self::load).
    pub fn set_accurate_mul(&mut self, on: bool) {
        self.profile.accurate_mul = on;
    }
    /// Loads the shaders and the list of pipelines that the game used before, and keeps new ones from then on. Not to be
    /// called with `Settings::use_disk_shader_cache` off: until it is, nothing touches the disk.
    ///
    /// Afterwards the caller builds [`Self::take_stored_pipelines`].
    pub fn load(&mut self, gfx: &mut Gfx, stop: &AtomicBool, progress: LoadProgress<'_>) {
        self.load_files(stop, progress);
    }
    pub fn take_stored_pipelines(&mut self) -> Vec<StoredPipeline<S>> {
        std::mem::take(&mut self.stored_pipelines)
    }

    /// With `in_background` the source of a new shader is written by a worker, from a copy of the program: about a
    /// millisecond of work each, and a new scene brings several in one frame (8 in a frame of Kid Icarus: Uprising were 3
    /// to 4 ms the drawing thread stood still for). Without it the shader is there when this returns, as it has to be when
    /// draws wait for their shaders.
    ///
    /// SPIR-V is written here in any case: that and its module take 0.2 ms, and the draw can begin with its pipeline at
    /// once instead of losing a frame.
    pub fn vertex_shader(
        &mut self,
        pica: &mut PicaState,
        layout: &VertexLayout,
        wide: bool,
        in_background: bool,
    ) -> VertexShader<S> {
        let config = vertex_config(pica, layout, wide);
        let in_background =
            in_background && !self.profile.use_spirv_generator && !Experiment::VertexSourcesWhileDrawing.on();
        self.find_vertex_shader(&pica.vs, config, in_background)
    }
    fn find_vertex_shader(&mut self, setup: &ShaderSetup, config: VsConfig, in_background: bool) -> VertexShader<S> {
        let dumped = Experiment::DumpShaders.bits();
        let id = with_variant(hash_struct(&config), dumped);
        if let Some(known) = self.vertex.get(&id) {
            return known.into();
        }
        if let Some(generation) = self.generations.get(&id) {
            // A worker that ended without a word (a panic) has let go of it. Asked before the result is.
            let is_running = Arc::strong_count(generation) > 1;
            // The count is read without an order. With this, who sees that the worker is gone sees its result too.
            fence(Ordering::Acquire);
            match generation.get() {
                Some(made) => {
                    let made = made.clone();
                    return self.settle_vertex(id, made);
                }
                None if !is_running => return self.settle_vertex(id, None),
                None if in_background => return VertexShader::Pending,
                None => {}
            }
        }
        let maker = self.vertex_maker();
        if !in_background {
            let made = maker.make(setup, &config, id, dumped);
            return self.settle_vertex(id, made);
        }

        // The source is made from the program's code and operand descriptors and from the configuration, nothing else of
        // the setup. The worker gets a copy of those, as the game goes on writing the setup.
        let setup =
            setup_of(&setup.program[..setup.program_len as usize], &setup.swizzles[..setup.swizzle_len as usize]);
        let generation = Generation::default();
        self.generations.insert(id, generation.clone());
        let make = maker.make.clone();
        make.queue(Box::new(move || {
            let made = maker.make(&setup, &config, id, dumped);
            let _ = generation.set(made);
        }));
        VertexShader::Pending
    }
    fn settle_vertex(&mut self, id: u64, made: Option<Made<S>>) -> VertexShader<S> {
        self.generations.remove(&id);
        if made.is_none() {
            log::error!(target: LOG, "Failed to retrieve programmable vertex shader");
        }
        let result = (&made).into();
        if let Some((hash, _)) = &made {
            // The one it was made for may not have been asked for again yet. Pipelines name it.
            self.generations.remove(hash);
            self.vertex.entry(*hash).or_insert_with(|| made.clone());
        }
        self.vertex.insert(id, made);
        result
    }
    fn vertex_maker(&self) -> VertexMaker<S> {
        VertexMaker {
            make: self.make().clone(),
            sources: self.vertex_sources.clone(),
            file: self.files[load::FileKind::Vertex as usize].clone(),
            stores_configs: true,
            profile: self.profile,
        }
    }
    fn make(&self) -> &Arc<dyn MakeShader<S>> {
        self.make.as_ref().expect("DiskCache::connect comes first")
    }

    /// Compiled by a worker, or by the build of a pipeline that needs it before.
    pub fn fragment_shader(&mut self, regs: &RegsInternal, options: &FragmentOptions) -> Arc<S> {
        let config = fragment_config(regs, options);
        // Experimental variants get their own entries in memory and never reach the disk.
        let relaxed = Experiment::RelaxedShaderPrecision.bits();
        let dumped = Experiment::DumpShaders.bits();
        let variant = dumped | relaxed | Experiment::SkipLightingMath.bits();
        let full_combiners = Experiment::FullPrecisionCombiners.on();
        let custom_normal = options.custom_normal;
        let named = |variant| {
            let mut id = with_variant(config.hash64(), variant);
            for (is_so, value) in [(full_combiners, 1 << 41), (custom_normal, 1 << 42)] {
                id = if is_so { hash_combine(id, value) } else { id };
            }
            id
        };
        // Frame dumps name the fragment shader of a draw as a dump of the shaders names its file.
        frame_state::line(|| format!("  vk fs {:016X}", named(variant | Experiment::DumpShaders.place().1)));
        let id = named(variant);
        if let Some(known) = self.fragment.get(&id) {
            return known.clone();
        }

        let profile = self.profile;
        let is_stored = variant == 0 && !full_combiners && !custom_normal;
        let file = self.files[load::FileKind::Fragment as usize].clone().filter(|_| is_stored);
        let queued = Instant::now();
        let make = move || {
            let _trace = trace("Vulkan::CompileFS");
            let _hitch = hitch_scope(Category::ShaderCompile, ScopeMode::Exclusive);
            trace_count(Counter::ShaderCompiles, 1);
            let begun = Instant::now();
            // The variant the shader is named for, whatever the switches say by now.
            let mut spirv = fragment_spirv(&config, custom_normal, &profile, !full_combiners)?;
            if relaxed != 0 {
                spirv = relax::relax_precision(spirv);
            }
            log_timing("FS", begun, Some(queued), &spirv);
            if dumped != 0 {
                frame_state::save_file(&format!("fs-{id:016X}.spv"), cast_slice(&spirv));
            }
            if let Some(file) = &file {
                file.append(EntryKind::FragmentSpirv, id, cast_slice(&spirv).to_vec());
                file.append(EntryKind::FragmentConfig, id, bytes_of(&config).to_vec());
            }
            Some(spirv)
        };
        let shader = self.make().compile_later(id, vk::ShaderStageFlags::FRAGMENT, Box::new(make));
        self.fragment.insert(id, shader.clone());
        shader
    }

    /// Its name, and the shader if this host needs one. `None`, which is 0 in the state of a pipeline, if the draw needs
    /// none on any host. The name goes into the state either way, so that the stored pipelines can be taken to another host.
    pub fn geometry_shader(&mut self, regs: &RegsInternal) -> Option<(u64, Option<Arc<S>>)> {
        // The quaternions that it puts right are for lighting.
        if regs.lighting.disable() {
            return None;
        }
        let config = GsConfig::from_regs(regs);
        let id = hash_struct(&config);
        if let Some(known) = self.geometry.get(&id) {
            return Some((id, known.clone()));
        }
        let file = self.files[load::FileKind::Geometry as usize].clone();
        let shader = if !self.needs_geometry_shaders() {
            // The configuration is still stored, so that the cache can be taken to a host that needs the shader.
            if let Some(file) = file {
                file.append(EntryKind::GeometryConfig, id, bytes_of(&config).to_vec());
            }
            None
        } else {
            let clip_planes = self.profile.clip_planes;
            let store = move |spirv: &[u32]| {
                if let Some(file) = file {
                    file.append(EntryKind::GeometrySpirv, id, cast_slice(spirv).to_vec());
                    file.append(EntryKind::GeometryConfig, id, bytes_of(&config).to_vec());
                }
            };
            let stage = vk::ShaderStageFlags::GEOMETRY;
            if self.profile.use_spirv_generator {
                let begun = Instant::now();
                let spirv = vs_spirv::fixed_geometry(&config, clip_planes);
                let shader = self.make().compile(id, stage, &spirv);
                log_timing("GS", begun, None, &spirv);
                match shader {
                    Some(_) => store(&spirv),
                    None => log::error!(target: LOG, "Failed to retrieve fixed geometry shader"),
                }
                shader
            } else {
                let make = move || {
                    let _trace = trace("Vulkan::CompileGS");
                    let _hitch = hitch_scope(Category::ShaderCompile, ScopeMode::Exclusive);
                    trace_count(Counter::ShaderCompiles, 1);
                    let spirv = compiled(&glsl::fixed_geometry(&config, clip_planes), stage)?;
                    store(&spirv);
                    Some(spirv)
                };
                Some(self.make().compile_later(id, stage, Box::new(make)))
            }
        };
        self.geometry.insert(id, shader.clone());
        Some((id, shader))
    }
    /// With barycentric coordinates the fragment shader does its work.
    fn needs_geometry_shaders(&self) -> bool {
        self.profile.geometry_shader && !self.profile.shader_barycentric
    }

    /// For vertices that the CPU has shaded.
    pub fn trivial_vertex_shader(&mut self, wide: bool) -> Arc<S> {
        if let Some(known) = &self.trivial_vertex[usize::from(wide)] {
            return known.clone();
        }
        let spirv = vs_spirv::trivial_vertex(self.profile.clip_planes, wide, needs_tangent_basis(&self.profile));
        let (id, stage) =
            (if wide { WIDE_TRIVIAL_VERTEX_SHADER } else { TRIVIAL_VERTEX_SHADER }, vk::ShaderStageFlags::VERTEX);
        let make = self.make();
        // A driver that does not take this one takes none, and the shader says so to who builds with it.
        let shader =
            make.compile(id, stage, &spirv).unwrap_or_else(|| make.compile_later(id, stage, Box::new(|| None)));
        self.trivial_vertex[usize::from(wide)] = Some(shader.clone());
        shader
    }

    /// Keeps the pipeline for the next session. Returns whether it is new, so that the driver's cache has something to
    /// store as well.
    pub fn note_pipeline(&mut self, state: &StaticPipelineState) -> bool {
        let id = hash_struct(state);
        let is_new = self.pipelines.insert(id);
        if is_new && let Some(file) = &self.files[load::FileKind::Pipeline as usize] {
            file.append(EntryKind::Pipeline, id, bytes_of(state).to_vec());
        }
        is_new
    }

    fn folder(&self) -> PathBuf {
        self.dirs.path(UserPath::Shader).join("vulkan").join("transferable")
    }
}

impl<S> From<&Option<Made<S>>> for VertexShader<S> {
    fn from(made: &Option<Made<S>>) -> Self {
        match made {
            Some((_, shader)) => Self::Ready(shader.clone()),
            None => Self::Unusable,
        }
    }
}

/// What a worker needs to make a vertex shader.
struct VertexMaker<S> {
    make: Arc<dyn MakeShader<S>>,
    sources: Arc<Mutex<VertexSources<S>>>,
    file: Option<Arc<Writer>>,
    /// Not where they come from the file.
    stores_configs: bool,
    profile: Profile,
}
impl<S> VertexMaker<S> {
    fn make(&self, setup: &ShaderSetup, config: &VsConfig, id: u64, dumped: u32) -> Option<Made<S>> {
        let _hitch = hitch_scope(Category::ShaderCompile, ScopeMode::Exclusive);
        let begun = Instant::now();
        let (stage, extra) = (vk::ShaderStageFlags::VERTEX, vertex_extra(config, &self.profile));
        let (source, spirv, text) = {
            let _trace = trace("Vulkan::GenerateVS");
            if self.profile.use_spirv_generator {
                let spirv = vs_spirv::vertex(setup, config, &extra)?;
                (hash64(cast_slice(&spirv)), Some(spirv), None)
            } else {
                let text = glsl::vertex(setup, config, &extra)?;
                (hash64(text.as_bytes()), None, Some(text))
            }
        };
        let source = with_variant(source, dumped);
        let known = self.sources.lock().shaders.get(&source).cloned();
        let made = match known {
            Some(known) => known,
            None => {
                let _trace = trace("Vulkan::CompileVS");
                trace_count(Counter::ShaderCompiles, 1);
                let spirv = match (spirv, &text) {
                    (Some(spirv), _) => spirv,
                    (None, text) => compiled(text.as_deref()?, stage)?,
                };
                let shader = self.make.compile(id, stage, &spirv)?;
                log_timing("VS", begun, None, &spirv);
                if dumped != 0 {
                    if let Some(text) = &text {
                        frame_state::save_file(&format!("vs-{source:016X}.glsl"), text.as_bytes());
                    }
                    frame_state::save_file(&format!("vs-{source:016X}.spv"), cast_slice(&spirv));
                }
                // Another configuration may have given the same source meanwhile, on another worker.
                let mut is_new = false;
                let made = self
                    .sources
                    .lock()
                    .shaders
                    .entry(source)
                    .or_insert_with(|| {
                        is_new = true;
                        (id, shader)
                    })
                    .clone();
                if is_new
                    && dumped == 0
                    && let Some(file) = &self.file
                {
                    file.append(EntryKind::VertexSpirv, source, cast_slice(&spirv).to_vec());
                }
                made
            }
        };
        if self.stores_configs
            && dumped == 0
            && let Some(file) = &self.file
        {
            let program = program_id(config);
            if self.sources.lock().programs.insert(program) {
                file.append(EntryKind::VertexProgram, program, stored_program(setup));
            }
            let stored = StoredVertexConfig { program, source, config: *config };
            file.append(EntryKind::VertexConfig, id, bytes_of(&stored).to_vec());
        }
        Some(made)
    }
}

fn with_variant(id: u64, variant: u32) -> u64 {
    if variant == 0 { id } else { hash_combine(id, variant.into()) }
}
fn program_id(config: &VsConfig) -> u64 {
    hash_combine(config.program_hash, config.swizzle_hash)
}
/// The two lengths, then the program, then its descriptors. Behind the lengths the memory is zero.
fn stored_program(setup: &ShaderSetup) -> Vec<u8> {
    let (program, swizzles) = (setup.program_len, setup.swizzle_len);
    let words = [&[program, swizzles], &setup.program[..program as usize], &setup.swizzles[..swizzles as usize]];
    cast_slice(&words.concat()).to_vec()
}
fn setup_of(program: &[u32], swizzles: &[u32]) -> ShaderSetup {
    let memory = |words: &[u32]| {
        let mut memory = [0; PROGRAM_WORDS];
        memory[..words.len()].copy_from_slice(words);
        memory
    };
    let mut setup = ShaderSetup::new();
    setup.replace_program(&memory(program), program.len() as u32);
    setup.replace_swizzles(&memory(swizzles), swizzles.len() as u32);
    setup
}

fn vertex_config(pica: &mut PicaState, layout: &VertexLayout, wide: bool) -> VsConfig {
    let mut config = VsConfig::new(pica);
    config.wide_top_screen = wide.into();
    config.used_attributes = layout.attribute_count;
    let used = layout.attributes.iter().take(layout.attribute_count.into());
    for (to, from) in config.attributes.iter_mut().zip(used) {
        *to = [(from >> 4 & 15) as u8, (from >> 8 & 7) as u8, (from >> 11 & 7) as u8, 0];
    }
    config
}
/// What of the host goes into a vertex shader.
fn vertex_extra(config: &VsConfig, profile: &Profile) -> VsExtra {
    let mut load_flags = [load_flag::FLOAT; 16];
    for [location, kind, size, _] in config.attributes.iter().take(config.used_attributes.into()) {
        let format = usize::from(*kind) * 4 + usize::from(*size).wrapping_sub(1);
        let (Some(flags), Some(format)) = (load_flags.get_mut(usize::from(*location)), profile.formats.get(format))
        else {
            log::error!(target: LOG, "Vertex attribute at {location} with type {kind} and {size} components");
            continue;
        };
        if format.needs_conversion {
            *flags = match VertexAttributeFormat(u32::from(*kind)) {
                VertexAttributeFormat::BYTE | VertexAttributeFormat::SHORT => load_flag::SIGNED,
                VertexAttributeFormat::UBYTE => load_flag::UNSIGNED,
                _ => load_flag::FLOAT,
            };
        }
        if format.needs_emulation {
            *flags |= load_flag::ZERO_W;
        }
    }
    VsExtra {
        clip_planes: profile.clip_planes,
        // Only with lighting, which is what needs proper quaternions, and only where the fragment shader cannot do it.
        geometry_shader: profile.geometry_shader && config.lighting_disable == 0 && !profile.shader_barycentric,
        accurate_mul: profile.accurate_mul,
        tangent_basis: needs_tangent_basis(profile),
        load_flags,
    }
}
fn needs_tangent_basis(profile: &Profile) -> bool {
    !profile.geometry_shader && !profile.shader_barycentric
}

fn fragment_config(regs: &RegsInternal, options: &FragmentOptions) -> FsConfig {
    let mut config = FsConfig::new(regs);
    // Known only from the tables themselves, from the surfaces that are bound, and from the draw.
    config.lighting.fold_flat_tables(options.flat_zero, options.flat_one);
    config.framebuffer.set_depth_from_viewport(options.depth_from_viewport);
    config.texture.set_rows_from_top(options.rows_from_top);
    config.texture.set_own_pixel(options.own_pixel);
    config.texture.set_hardware_lod(options.hardware_lod);
    // A scissor that keeps what is inside a rectangle is the host's own scissor test, which the rasterizer sets for the
    // draw. A shader that tests it has to be able to drop fragments, and with such a shader the GPU tests depth only
    // after shading: every hidden fragment is shaded in full first. Games leave this scissor on for whole scenes.
    if options.host_scissor && config.framebuffer.scissor_test_mode() == ScissorMode::INCLUDE {
        config.framebuffer.set_scissor_test_mode(ScissorMode::DISABLED);
    }
    if options.color_unused {
        config.keep_depth_only();
    }
    config
}
fn fragment_spirv(config: &FsConfig, custom_normal: bool, profile: &Profile, half_combiners: bool) -> Option<Vec<u32>> {
    if profile.use_spirv_generator && !custom_normal && !config.needs_glsl() {
        Some(fs_spirv::fragment(config, profile, half_combiners, true))
    } else {
        compiled(&glsl::fragment(config, custom_normal, profile), vk::ShaderStageFlags::FRAGMENT)
    }
}
fn compiled(source: &str, stage: vk::ShaderStageFlags) -> Option<Vec<u32>> {
    compile_glsl(source, stage, &[])
        .inspect_err(|error| log::error!(target: LOG, "A generated {stage:?} shader does not compile: {error}"))
        .ok()
}

/// What it takes to get a new shader ready, in profiling builds.
fn log_timing(what: &str, begun: Instant, queued: Option<Instant>, spirv: &[u32]) {
    if PROFILING {
        let ms = |from: Instant, to: Instant| (to - from).as_secs_f64() * 1000.0;
        let waited = queued.map_or(0.0, |queued| ms(queued, begun));
        let (took, words) = (ms(begun, Instant::now()), spirv.len());
        let thread = std::thread::current();
        let thread = thread.name().unwrap_or("?");
        log::info!(target: LOG, "{what} made: {took:.2} ms, {words} words, on {thread}, queued {waited:.1} ms before");
    }
}
