// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-pipelines`: shader modules and graphics pipelines (`vk_graphics_pipeline.cpp`).

use super::driver_cache::DriverCache;
use super::workers::{self, Build, Workers};
use super::{StaticPipelineState, stand_in_rate};
use crate::device::Device;
use crate::render_pass::{PassCache, PassKey};
use crate::{formats, scheduler::fatal};
use ash::vk::{self, Handle};
use cal3ds_common::hitch_tracker::{Category, ScopeMode, hitch_scope};
use cal3ds_common::logging::trace_markers::{Counter, trace, trace_count};
use cal3ds_common::logging::{Experiment, PROFILING};
use cal3ds_common::math::{hash_combine, hash64};
use cal3ds_video::surface::PixelFormat;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Instant;

/// For the log of what it took to get shaders and pipelines, in profiling builds.
macro_rules! log_timing {
    ($($arg:tt)*) => {
        if PROFILING {
            log::info!(target: "Render.Vulkan", $($arg)*);
        }
    };
}

fn ms(from: Instant) -> f64 {
    from.elapsed().as_secs_f64() * 1000.0
}

/// What all pipelines are made with. Outlives them and the workers.
pub(super) struct Core {
    pub device: Arc<Device>,
    pub passes: Arc<PassCache>,
    pub layout: vk::PipelineLayout,
    pub driver: DriverCache,
    /// The driver's cache for the fragment stage of a stand-in shader, where every other part is built in the cache of
    /// the title: the stand-in is the same in every title, and what the driver made of it is kept apart from any of
    /// them. Null: in the title's cache like the rest.
    pub stand_in_driver: AtomicU64,
    pub workers: OnceLock<Weak<Workers>>,
    /// A vertex shader that does nothing.
    nothing: OnceLock<vk::ShaderModule>,
    pub dynamic_state: Option<ash::ext::extended_dynamic_state::Device>,
}
impl Core {
    pub fn new(device: &Arc<Device>, passes: Arc<PassCache>, layout: vk::PipelineLayout, driver: DriverCache) -> Self {
        let dynamic_state = device.features.extended_dynamic_state;
        let functions = || ash::ext::extended_dynamic_state::Device::new(&device.instance, &device.raw);
        Self {
            device: device.clone(),
            passes,
            layout,
            driver,
            stand_in_driver: AtomicU64::new(0),
            workers: OnceLock::new(),
            nothing: OnceLock::new(),
            dynamic_state: dynamic_state.then(functions),
        }
    }
    pub fn uses_geometry_shaders(&self) -> bool {
        self.device.features.geometry_shader && !self.device.features.fragment_shader_barycentric
    }
}
impl Drop for Core {
    fn drop(&mut self) {
        // SAFETY: pipelines keep this alive, and the GPU was done with them.
        unsafe {
            self.device.raw.destroy_pipeline_layout(self.layout, None);
            self.device.raw.destroy_shader_module(self.nothing.take().unwrap_or_default(), None);
        }
    }
}

type Compile = Box<dyn FnOnce() -> Result<Vec<u32>, String> + Send>;
/// A shader module, there at once or compiled by whoever comes to need it first.
///
/// A shader is queued for a worker, and a build that needs it before a worker has begun on it compiles it itself: a draw
/// that has to be shown waits for that build, and the workers' list is long just then and they are held back.
pub struct Shader {
    pub hash: u64,
    pub stage: vk::ShaderStageFlags,
    /// Tells it from any other of this process, also from one with the same hash that is gone.
    serial: u64,
    device: Arc<Device>,
    module: Build<Result<vk::ShaderModule, String>>,
    compile: Mutex<Option<Compile>>,
}
impl Shader {
    /// Made on the first [`Self::compile_if_unclaimed`].
    pub(super) fn new(device: &Arc<Device>, hash: u64, stage: vk::ShaderStageFlags, compile: Compile) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            hash,
            stage,
            serial: NEXT.fetch_add(1, Relaxed),
            device: device.clone(),
            module: Build::default(),
            compile: Mutex::new(Some(compile)),
        }
    }
    pub fn is_ready(&self) -> bool {
        self.module.get().is_some()
    }
    /// It is ready and can be drawn with.
    pub fn is_usable(&self) -> bool {
        self.module.get().is_some_and(Result::is_ok)
    }
    /// Compiles it unless a thread has taken that on before. Returns whether it was compiled here.
    pub fn compile_if_unclaimed(&self) -> bool {
        if !self.module.claim() {
            return false;
        }
        self.module.note_builder();
        let _trace = trace("Vulkan::CompileShader");
        let _hitch = hitch_scope(Category::ShaderCompile, ScopeMode::Exclusive);
        trace_count(Counter::ShaderCompiles, 1);
        let compile = self.compile.lock().take().expect("claimed once");
        // Whoever waits for it would wait forever if this ended the thread's job.
        let spirv = std::panic::catch_unwind(std::panic::AssertUnwindSafe(compile));
        let module = spirv
            .unwrap_or_else(|_| Err("the generator panicked".into()))
            .and_then(|spirv| super::shader_module(&self.device, &spirv).map_err(|error| error.to_string()));
        if let Err(error) = &module {
            let Self { hash, stage, .. } = self;
            log::error!(target: "Render.Vulkan", "The {stage:?} shader {hash:016X} cannot be used: {error}");
        }
        self.module.finish(module);
        true
    }
    /// `None` if it cannot be compiled.
    pub(super) fn wait(&self) -> Option<vk::ShaderModule> {
        if !self.is_ready() {
            let _trace = trace("Vulkan::WaitShader");
            self.compile_if_unclaimed();
        }
        self.module.wait().as_ref().ok().copied()
    }
}
impl Drop for Shader {
    fn drop(&mut self) {
        if let Some(Ok(module)) = self.module.get() {
            // SAFETY: a pipeline that is being built keeps its shaders, and one that is built needs them no more.
            unsafe { self.device.raw.destroy_shader_module(*module, None) };
        }
    }
}

/// A part of a pipeline that the driver builds and keeps on its own where it can (VK_EXT_graphics_pipeline_library): the
/// vertex layout, the vertex stage, the fragment stage or the blending. A part is shared by all the pipelines that are
/// made with it, so a vertex shader is compiled once and not again with every fragment shader it meets.
#[derive(Default)]
struct Part {
    pipeline: OnceLock<vk::Pipeline>,
    /// Held by the thread that builds the part. Whoever else needs it waits here.
    building: Mutex<()>,
    /// The thread that builds it, for [`workers::let_builder_go`].
    builder: std::sync::atomic::AtomicI32,
}
/// The parts of a title's pipelines, by a hash of what each is made from.
pub(super) struct Parts {
    device: Arc<Device>,
    parts: Mutex<HashMap<u64, Arc<Part>>>,
}
impl Parts {
    pub fn new(device: &Arc<Device>) -> Self {
        Self { device: device.clone(), parts: Default::default() }
    }
}
impl Drop for Parts {
    fn drop(&mut self) {
        for part in self.parts.get_mut().values() {
            // SAFETY: the pipelines made with it keep this alive.
            unsafe { self.device.raw.destroy_pipeline(part.pipeline.get().copied().unwrap_or_default(), None) };
        }
    }
}

/// How a pipeline comes to be built.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    /// Only if the driver has it in its cache.
    Probe,
    Full,
    /// In one piece, after it was put together from parts.
    Optimize,
}

/// A pipeline of Vulkan. With extended dynamic state several of [`super::Pipeline`] share one.
pub(super) struct Built {
    core: Arc<Core>,
    /// The first one it was asked for with.
    state: StaticPipelineState,
    /// Vertex, geometry and fragment.
    shaders: [Option<Arc<Shader>>; 3],
    parts: Option<Arc<Parts>>,
    done: Build<()>,
    /// It was given to a worker.
    pending: AtomicBool,
    /// The one to draw with.
    current: AtomicU64,
    /// All that were made. The first one stays when one built in one piece takes its place, as commands recorded with it
    /// may still be on their way.
    pipelines: Mutex<Vec<vk::Pipeline>>,
    /// For the log: when the first draw asked for it, and the draws left out since.
    first_asked: OnceLock<Instant>,
    left_out: AtomicU32,
}
impl Built {
    pub fn new(
        core: Arc<Core>,
        state: StaticPipelineState,
        shaders: [Option<Arc<Shader>>; 3],
        parts: Option<Arc<Parts>>,
    ) -> Self {
        Self {
            core,
            state,
            shaders,
            parts,
            done: Build::default(),
            pending: AtomicBool::new(false),
            current: AtomicU64::new(0),
            pipelines: Default::default(),
            first_asked: OnceLock::new(),
            left_out: AtomicU32::new(0),
        }
    }
    pub fn core(&self) -> &Core {
        &self.core
    }
    /// It is on a worker's list, or was.
    pub fn is_pending(&self) -> bool {
        self.pending.load(Relaxed)
    }
    pub fn is_ready(&self) -> bool {
        self.done.get().is_some()
    }
    pub fn handle(&self) -> vk::Pipeline {
        vk::Pipeline::from_raw(self.current.load(Acquire))
    }
    pub fn wait(&self) {
        self.done.wait();
    }

    /// Takes it from the driver's cache or has a worker build it. False if a draw that cannot wait has to be left out.
    pub fn try_build(self: &Arc<Self>, workers: &Workers, wait: bool, for_draw: bool) -> bool {
        if for_draw {
            self.first_asked.get_or_init(Instant::now);
            if !wait {
                self.left_out.fetch_add(1, Relaxed);
            }
        }
        if self.pending.load(Relaxed) {
            return wait;
        }
        // The shaders may still be on their way through the shader workers. The build is queued all the same and waits for
        // them there, which is a matter of milliseconds. It used to be left for the next draw with this pipeline to
        // queue: a frame later at the best, and at a change of scene, when frames are long and everything is new, several
        // hundred milliseconds later (Monster Hunter 4 Ultimate after a save state: 474 ms median).
        let shaders_ready = self.shaders.iter().flatten().all(|shader| shader.is_ready());
        if shaders_ready && self.core.device.features.pipeline_cache_control {
            let start = Instant::now();
            let found = self.build(Mode::Probe, false);
            if for_draw {
                log_timing!(
                    "Pipeline probe: {} in {:.2} ms on the emulation thread, {:.1} ms after the first draw, {} draws left \
                     out before",
                    if found { "found" } else { "not found" },
                    ms(start),
                    self.first_asked.get().map_or(0.0, |asked| (start - *asked).as_secs_f64() * 1000.0),
                    self.left_out.load(Relaxed) - u32::from(!wait)
                );
            }
            if found {
                return true;
            }
        }
        // A draw that waits has the render thread stand still until this is built, and when the scene has just changed the
        // workers have dozens of other pipelines on their lists and each of them is in the middle of one: such a build
        // goes to workers kept for it, and starts at once (measured: 5 and 16 ms before a worker was free, with fragment
        // stages of 14 and 16 ms to build after that).
        let this = self.clone();
        self.pending.store(true, Relaxed);
        if wait {
            workers.urgent.queue(move || {
                workers::run_ahead();
                this.build_if_unclaimed(false);
            });
        } else {
            workers.pipelines.queue(move || {
                workers::place_worker(true, 0);
                this.build_if_unclaimed(false);
            });
        }
        wait
    }
    fn build_if_unclaimed(self: &Arc<Self>, for_waiting_draw: bool) -> bool {
        let claimed = self.done.claim();
        if claimed {
            self.build(Mode::Full, for_waiting_draw);
        }
        claimed
    }
    /// For a draw that cannot go on without it. A build that is still waiting for a worker is done on the calling thread
    /// right away: the workers can have many other pipelines to get through first. True if it was built here.
    pub fn build_now_or_wait(self: &Arc<Self>) -> bool {
        if self.is_ready() {
            return false;
        }
        let built_here = self.build_if_unclaimed(true);
        self.done.wait();
        built_here
    }

    /// As the optimizer does with `Experiment::RebuildPipelinesInOnePiece`.
    #[cfg(test)]
    pub fn build_in_one_piece(self: &Arc<Self>) {
        self.build(Mode::Optimize, false);
    }

    fn finish(&self, pipeline: vk::Pipeline) {
        self.pipelines.lock().push(pipeline);
        self.current.store(pipeline.as_raw(), Release);
    }
    /// False if the driver would have had to compile something and was not to.
    fn build(self: &Arc<Self>, mode: Mode, for_waiting_draw: bool) -> bool {
        /// Whoever waits for this pipeline would wait forever: the workers swallow panics.
        struct AbortOnPanic;
        impl Drop for AbortOnPanic {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    std::process::abort();
                }
            }
        }
        let _abort = AbortOnPanic;
        let _hitch = hitch_scope(Category::ShaderCompile, ScopeMode::Exclusive);
        let _trace = trace(match mode {
            Mode::Probe => "Vulkan::BuildPipeline (cache probe)",
            _ => "Vulkan::BuildPipeline",
        });
        if mode != Mode::Probe {
            trace_count(Counter::PipelineBuilds, 1);
        }
        if mode == Mode::Full {
            self.done.note_builder();
        }
        let start = Instant::now();
        let modules = self.shaders.each_ref().map(|shader| shader.as_ref().map(|shader| shader.wait()));
        let shader_wait = ms(start);
        let Some((pipeline, how)) = self.create(mode, &modules) else { return false };
        self.finish(pipeline);

        let core = workers::current_core();
        if mode == Mode::Optimize {
            log_timing!("Pipeline built in one piece after its parts: {:.1} ms on core {core}", ms(start));
            if let Some(workers) = self.core.workers.get().and_then(Weak::upgrade) {
                workers.note_optimized();
            }
            return true;
        }
        if mode == Mode::Full {
            log_timing!(
                "Pipeline built: {:.1} ms, shaders awaited {shader_wait:.1} ms, {} on core {core}, first draw {:.1} ms \
                 before, {} draws left out{how}",
                ms(start),
                if for_waiting_draw { "by the waiting draw" } else { "by a worker" },
                self.first_asked.get().map_or(-1.0, |asked| ms(*asked)),
                self.left_out.load(Relaxed)
            );
        }
        self.done.finish(());
        // Not one with the stand-in fragment shader: it is drawn with for a few frames, and the driver would take as long
        // over that shader again for every vertex shader it meets.
        if how == FROM_PARTS
            && Experiment::RebuildPipelinesInOnePiece.on()
            && !super::is_stand_in(self.state.shaders[2])
            && let Some(workers) = self.core.workers.get().and_then(Weak::upgrade)
        {
            let this = self.clone();
            workers.optimizer.queue(move || {
                // It gives way to everything else at all times.
                workers::place_worker(true, 10);
                this.build(Mode::Optimize, false);
            });
        }
        true
    }
}
impl Drop for Built {
    fn drop(&mut self) {
        for pipeline in self.pipelines.get_mut() {
            // SAFETY: recorded commands keep this until they are in a command buffer, and whoever lets go of a title's
            // pipelines has waited for the GPU.
            unsafe { self.core.device.raw.destroy_pipeline(*pipeline, None) };
        }
    }
}

const FROM_PARTS: &str = " (from parts)";
type Modules = [Option<Option<vk::ShaderModule>>; 3];

/// The mask a draw goes with. 0 if the logic operation turns colour off and the device has none: depth is still written.
pub(super) fn final_color_write_mask(state: &StaticPipelineState, logic_op: bool) -> u32 {
    const NO_OP: u32 = 6;
    let off = !logic_op && state.blend_enable == 0 && state.logic_op == NO_OP;
    if off { 0 } else { state.color_write_mask }
}

/// Of `[factors, equations]` as Vulkan has them.
pub(super) fn blending(state: &StaticPipelineState) -> vk::PipelineColorBlendAttachmentState {
    let blend = state.blend();
    let mut attachment = vk::PipelineColorBlendAttachmentState::default()
        .src_color_blend_factor(formats::blend_factor(blend.src_color()))
        .dst_color_blend_factor(formats::blend_factor(blend.dst_color()))
        .color_blend_op(formats::blend_equation(blend.color_equation()))
        .src_alpha_blend_factor(formats::blend_factor(blend.src_alpha()))
        .dst_alpha_blend_factor(formats::blend_factor(blend.dst_alpha()))
        .alpha_blend_op(formats::blend_equation(blend.alpha_equation()));
    // The fragment shader blends with minimum and maximum itself. What it puts out must not be changed.
    let copy = (vk::BlendFactor::ONE, vk::BlendFactor::ZERO, vk::BlendOp::ADD);
    if blend.color_emulated() != 0 {
        (attachment.src_color_blend_factor, attachment.dst_color_blend_factor, attachment.color_blend_op) = copy;
    }
    if blend.alpha_emulated() != 0 {
        (attachment.src_alpha_blend_factor, attachment.dst_alpha_blend_factor, attachment.alpha_blend_op) = copy;
    }
    // The PICA blends whenever logic operations are off, and games draw opaque geometry with "source times one plus
    // destination times zero". Passed on as blending it makes the GPU fetch the destination of every fragment for
    // nothing, and a driver gives up on what it does for opaque geometry: Turnip stops updating its coarse depth buffer
    // for the rest of the render pass at the first draw that blends and writes depth, which is the first draw of every
    // scene. Copying the source is no blending, so it is not asked for.
    let colour = (attachment.src_color_blend_factor, attachment.dst_color_blend_factor, attachment.color_blend_op);
    let alpha = (attachment.src_alpha_blend_factor, attachment.dst_alpha_blend_factor, attachment.alpha_blend_op);
    attachment.blend_enable(state.blend_enable != 0 && (colour != copy || alpha != copy))
}

fn pixel_format(format: u32) -> PixelFormat {
    let special = [PixelFormat::D16, PixelFormat::D24, PixelFormat::D24S8];
    let found = special.into_iter().find(|special| *special as u32 == format);
    found.unwrap_or_else(|| PixelFormat::of_texture(format))
}
/// Any pass that differs only in what it loads and stores goes with the same pipelines.
pub(super) fn pass_key(state: &StaticPipelineState) -> PassKey {
    let [colour, depth] = state.attachments.map(pixel_format);
    PassKey { colour_input: state.colour_input != 0, ..PassKey::new(colour, depth, state.samples as u8) }
}

impl Built {
    fn cache(&self) -> Arc<super::driver_cache::CacheHandle> {
        self.core.driver.handle()
    }
    /// `None` if the driver has to compile it and was not to.
    fn create_pipeline(
        &self,
        cache: vk::PipelineCache,
        info: vk::GraphicsPipelineCreateInfo<'_>,
        mode: Mode,
    ) -> Option<vk::Pipeline> {
        let probe = vk::PipelineCreateFlags::FAIL_ON_PIPELINE_COMPILE_REQUIRED;
        let info = if mode == Mode::Probe { info.flags(info.flags | probe) } else { info };
        // SAFETY: `create` puts it together from what lives through the call.
        match unsafe { self.core.device.raw.create_graphics_pipelines(cache, &[info], None) } {
            Ok(pipelines) => Some(pipelines[0]),
            Err((_, vk::Result::PIPELINE_COMPILE_REQUIRED)) => None,
            Err((_, error)) => fatal("Graphics pipeline creation failed", error),
        }
    }

    /// The pipeline, and for the log how it was come by.
    fn create(&self, mode: Mode, modules: &Modules) -> Option<(vk::Pipeline, &'static str)> {
        let Self { core, state, .. } = self;
        let features = &core.device.features;
        let dynamic = features.extended_dynamic_state;
        let layout = &state.vertex;

        let bindings: Vec<_> = layout.bindings[..layout.binding_count.into()]
            .iter()
            .map(|&binding| {
                let binding = super::VertexBinding(binding);
                let rate =
                    if binding.fixed() != 0 { vk::VertexInputRate::INSTANCE } else { vk::VertexInputRate::VERTEX };
                vk::VertexInputBindingDescription::default()
                    .binding(binding.binding().into())
                    .stride(u32::from(binding.byte_count()).next_multiple_of(features.vertex_stride_alignment.max(1)))
                    .input_rate(rate)
            })
            .collect();
        let attributes: Vec<_> = layout.attributes[..layout.attribute_count.into()]
            .iter()
            .map(|&attribute| {
                let attribute = super::VertexAttribute(attribute);
                let mut format = core.device.vertex_format(attribute.kind(), attribute.size());
                if format.needs_emulation {
                    // At the end there is always the fixed binding, which takes up at least 16 bytes, so there is always
                    // something to read.
                    format = core.device.vertex_format(attribute.kind(), 4);
                }
                vk::VertexInputAttributeDescription::default()
                    .location(attribute.location())
                    .binding(attribute.binding())
                    .format(format.native)
                    .offset(attribute.offset())
            })
            .collect();
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&bindings)
            .vertex_attribute_descriptions(&attributes);
        let raster = state.raster();
        let assembly =
            vk::PipelineInputAssemblyStateCreateInfo::default().topology(formats::topology(raster.topology()));
        let (cull_mode, front_face) = formats::cull(raster.cull_mode(), raster.flipped() != 0);
        let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
            .cull_mode(cull_mode)
            .front_face(front_face)
            .line_width(1.0);

        // A pipeline with the stand-in fragment shader shades coarsely where that is set: one fragment for a square of
        // pixels.
        let rate_log2 = stand_in_rate(state.shaders[2]);
        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::from_raw(state.samples))
            // Not together with a coarser rate: shading by the sample is the opposite of that, and the driver turns the
            // coarser rate off for a shader made for it.
            .sample_shading_enable(rate_log2 == 0 && !Experiment::NoSampleShading.on())
            .min_sample_shading(1.0);

        let write_mask = final_color_write_mask(state, features.logic_op);
        let attachments = [blending(state).color_write_mask(formats::color_mask(write_mask))];
        let blend = vk::PipelineColorBlendStateCreateInfo::default()
            .logic_op_enable(state.blend_enable == 0 && features.logic_op)
            .logic_op(formats::logic_op(state.logic_op))
            .attachments(&attachments)
            .blend_constants([1.0; 4]);

        let area = [vk::Rect2D::default().extent(vk::Extent2D { width: 1, height: 1 })];
        let viewports = [vk::Viewport::default().width(1.0).height(1.0).max_depth(1.0)];
        let viewport = vk::PipelineViewportStateCreateInfo::default().viewports(&viewports).scissors(&area);

        let depth = state.depth();
        let stencil = vk::StencilOpState::default()
            .fail_op(formats::stencil_op(depth.stencil_fail()))
            .pass_op(formats::stencil_op(depth.stencil_pass()))
            .depth_fail_op(formats::stencil_op(depth.stencil_depth_fail()))
            .compare_op(formats::compare(depth.stencil_compare()));
        let depth_stencil = vk::PipelineDepthStencilStateCreateInfo::default()
            .depth_test_enable(depth.depth_test() != 0)
            .depth_write_enable(depth.depth_write() != 0)
            .depth_compare_op(formats::compare(depth.depth_compare()))
            .stencil_test_enable(depth.stencil_test() != 0)
            .front(stencil)
            .back(stencil);

        use vk::DynamicState as Dynamic;
        // Of the four parts, in their order.
        let mut states: [Vec<Dynamic>; 4] = [
            vec![],
            vec![Dynamic::VIEWPORT, Dynamic::SCISSOR],
            vec![Dynamic::STENCIL_COMPARE_MASK, Dynamic::STENCIL_WRITE_MASK, Dynamic::STENCIL_REFERENCE],
            vec![Dynamic::BLEND_CONSTANTS],
        ];
        if dynamic {
            states[0].push(Dynamic::PRIMITIVE_TOPOLOGY);
            states[1].extend([Dynamic::CULL_MODE, Dynamic::FRONT_FACE]);
            states[2].extend([
                Dynamic::DEPTH_COMPARE_OP,
                Dynamic::DEPTH_TEST_ENABLE,
                Dynamic::DEPTH_WRITE_ENABLE,
                Dynamic::STENCIL_OP,
                Dynamic::STENCIL_TEST_ENABLE,
            ]);
        }
        let all_states = states.concat();
        let all_dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&all_states);

        let render_pass = core.passes.get(&pass_key(state));
        let base = vk::GraphicsPipelineCreateInfo::default().layout(core.layout).render_pass(render_pass);
        let stage =
            |stage, module| vk::PipelineShaderStageCreateInfo::default().stage(stage).module(module).name(c"main");
        let cache = self.cache();
        let whole = base
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&rasterization)
            .multisample_state(&multisample)
            .depth_stencil_state(&depth_stencil)
            .color_blend_state(&blend)
            .dynamic_state(&all_dynamic);

        // A shader that does not compile takes its draws with it and nothing else: a pipeline that draws nothing.
        if modules.contains(&Some(None)) {
            let rasterization = rasterization.rasterizer_discard_enable(true);
            let stages = [stage(vk::ShaderStageFlags::VERTEX, core.nothing())];
            let info = whole.stages(&stages).rasterization_state(&rasterization);
            return Some((self.create_pipeline(cache.handle, info, mode)?, " (a shader is missing)"));
        }
        let [vertex, geometry, fragment] = modules.map(Option::flatten);
        let vertex_stages: Vec<_> =
            [(vk::ShaderStageFlags::VERTEX, vertex), (vk::ShaderStageFlags::GEOMETRY, geometry)]
                .into_iter()
                .filter_map(|(kind, module)| Some(stage(kind, module?)))
                .collect();
        let fragment_stages: Vec<_> =
            fragment.into_iter().map(|module| stage(vk::ShaderStageFlags::FRAGMENT, module)).collect();
        let stages = [&vertex_stages[..], &fragment_stages].concat();

        // The coarser rate belongs to the vertex part and to the fragment part of a pipeline alike, and has to be the same
        // in both.
        let shading_rate = || {
            vk::PipelineFragmentShadingRateStateCreateInfoKHR::default()
                .fragment_size(vk::Extent2D { width: 1 << rate_log2, height: 1 << rate_log2 })
                .combiner_ops([vk::FragmentShadingRateCombinerOpKHR::KEEP; 2])
        };
        let mut whole_rate = shading_rate();
        let mut whole = whole.stages(&stages);
        if rate_log2 != 0 {
            whole = whole.push_next(&mut whole_rate);
        }

        // Where the driver builds the stages of a pipeline one by one and keeps each, a pipeline that is new to it is put
        // together from such parts: of a vertex and a fragment shader usually only the latter has to be compiled then, a
        // few milliseconds against twenty and more for both. Its stages are not fitted to each other (the vertex shader
        // works out everything any fragment shader might read), and it used to be built again in one piece in the
        // background for that, to be drawn with from then on. That is no longer done: the driver compiled the vertex
        // shader anew for every fragment shader it was paired with, a tenth of a second each for a skinned model's (Dead
        // or Alive: Dimensions started with empty caches on an Adreno 650: 13 to 18 seconds of that in its first 75, most
        // of the driver's vertex shader compiles), and the GPU's time with the pipelines in one piece was the same as with
        // them from parts in four games (Dead or Alive 7.2 to 9.6 ms a VBlank against 7.3 to 9.0, Monster Hunter 4
        // Ultimate 11.6 against 11.6, Luigi's Mansion 2 13.6 against 13.6, Xenoblade Chronicles 4.4 against 4.4).
        let Some(parts) = self.parts.as_deref().filter(|_| mode != Mode::Optimize) else {
            return Some((self.create_whole(cache.handle, whole, stages.len(), mode)?, ""));
        };
        if Experiment::RebuildPipelinesInOnePiece.on()
            && features.pipeline_cache_control
            && let Some(found) = self.create_pipeline(cache.handle, whole, Mode::Probe)
        {
            return Some((found, " (found whole)"));
        }

        // The four parts, each with the state that is its own and nothing else. What the parts are told apart by: the
        // shader modules themselves (several shader ids can stand for one module), and of the rest only what is not set
        // while drawing.
        let combine = |values: &[u64]| values.iter().copied().reduce(hash_combine).unwrap_or(0);
        let attachments_hash = hash64(bytemuck::bytes_of(&[
            state.attachments[0],
            state.attachments[1],
            state.samples,
            state.colour_input,
        ]));
        let raster_hash = if dynamic { 0 } else { hash64(&state.rasterization.to_le_bytes()) };
        let depth_hash = if dynamic { 0 } else { hash64(&state.depth_stencil.to_le_bytes()) };
        let blend_state = [state.blend_enable, state.color_write_mask, state.logic_op, state.blend];
        let [vertex_id, geometry_id, fragment_id] =
            self.shaders.each_ref().map(|shader| shader.as_ref().map_or(0, |shader| shader.serial));
        // A part with a shading rate is another part than the one without.
        let rate_key = if rate_log2 != 0 { hash_combine(0x5241_5445, rate_log2.into()) } else { 0 };
        let keys = [
            combine(&[1, raster_hash, hash64(bytemuck::bytes_of(&state.vertex))]),
            combine(&[2, raster_hash, attachments_hash, vertex_id, geometry_id]) ^ rate_key,
            combine(&[3, depth_hash, attachments_hash, fragment_id]) ^ rate_key,
            // With its own for a coarser rate: the part says how samples are shaded as well.
            combine(&[
                4,
                attachments_hash,
                hash64(bytemuck::bytes_of(&blend_state)),
                attachments[0].blend_enable.into(),
                attachments[0].color_write_mask.as_raw().into(),
            ]) ^ rate_key,
        ];
        use vk::GraphicsPipelineLibraryFlagsEXT as Subset;
        let subsets = [
            Subset::VERTEX_INPUT_INTERFACE,
            Subset::PRE_RASTERIZATION_SHADERS,
            Subset::FRAGMENT_SHADER,
            Subset::FRAGMENT_OUTPUT_INTERFACE,
        ];
        let empty = vk::GraphicsPipelineCreateInfo::default();
        let infos = [
            empty.vertex_input_state(&vertex_input).input_assembly_state(&assembly),
            base.stages(&vertex_stages).viewport_state(&viewport).rasterization_state(&rasterization),
            base.stages(&fragment_stages).multisample_state(&multisample).depth_stencil_state(&depth_stencil),
            empty.render_pass(render_pass).multisample_state(&multisample).color_blend_state(&blend),
        ];
        // The stand-in's fragment stage and the pass-through vertex shaders without a geometry shader are identical across
        // every title: keeping both in the shared driver cache of the stand-in lets its pipelines be found there at once on
        // frame 0 of a cold title.
        let shared = Some(vk::PipelineCache::from_raw(core.stand_in_driver.load(Acquire)))
            .filter(|cache| *cache != vk::PipelineCache::null());
        let is_shared =
            [false, state.shaders[0] <= 1 && state.shaders[1] == 0, super::is_stand_in(state.shaders[2]), false];
        let mut libraries = [vk::Pipeline::null(); 4];
        // Each is asked for even if one before it is missing: a probe takes what there is.
        for (index, library) in libraries.iter_mut().enumerate() {
            let part_dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&states[index]);
            let mut subset = vk::GraphicsPipelineLibraryCreateInfoEXT::default().flags(subsets[index]);
            let mut rate = shading_rate();
            let mut info = infos[index]
                .dynamic_state(&part_dynamic)
                .flags(vk::PipelineCreateFlags::LIBRARY_KHR)
                .push_next(&mut subset);
            // The two parts with shaders carry it.
            if rate_log2 != 0 && matches!(index, 1 | 2) {
                info = info.push_next(&mut rate);
            }
            let cache = shared.filter(|_| is_shared[index]).unwrap_or(cache.handle);
            *library = self.part(parts, keys[index], cache, info, mode).unwrap_or_default();
        }
        if libraries.contains(&vk::Pipeline::null()) {
            return None;
        }
        // Putting them together compiles nothing.
        let mut list = vk::PipelineLibraryCreateInfoKHR::default().libraries(&libraries);
        Some((self.create_pipeline(cache.handle, base.push_next(&mut list), mode)?, FROM_PARTS))
    }

    /// Builds the part unless it is there already. `None` if it would have to be compiled, or is being compiled by another
    /// thread, and that is not wanted.
    fn part(
        &self,
        parts: &Parts,
        key: u64,
        cache: vk::PipelineCache,
        info: vk::GraphicsPipelineCreateInfo<'_>,
        mode: Mode,
    ) -> Option<vk::Pipeline> {
        let part = parts.parts.lock().entry(key).or_default().clone();
        if let Some(built) = part.pipeline.get() {
            return Some(*built);
        }
        let _building = match part.building.try_lock() {
            Some(building) => building,
            None if mode == Mode::Probe => return None,
            None => {
                // Another thread builds it: held back, perhaps.
                workers::let_builder_go(part.builder.load(Relaxed));
                part.building.lock()
            }
        };
        if let Some(built) = part.pipeline.get() {
            return Some(*built);
        }
        part.builder.store(workers::builder_id(), Relaxed);
        let pipeline = self.create_pipeline(cache, info, mode)?;
        Some(*part.pipeline.get_or_init(|| pipeline))
    }

    /// With what the driver itself says it spent, in all and on each stage, in the log.
    fn create_whole(
        &self,
        cache: vk::PipelineCache,
        info: vk::GraphicsPipelineCreateInfo<'_>,
        stages: usize,
        mode: Mode,
    ) -> Option<vk::Pipeline> {
        if !PROFILING || !self.core.device.features.pipeline_feedback || mode == Mode::Probe {
            return self.create_pipeline(cache, info, mode);
        }
        let mut all = vk::PipelineCreationFeedback::default();
        let mut each = vec![vk::PipelineCreationFeedback::default(); stages];
        let mut feedback = vk::PipelineCreationFeedbackCreateInfo::default()
            .pipeline_creation_feedback(&mut all)
            .pipeline_stage_creation_feedbacks(&mut each);
        let pipeline = self.create_pipeline(cache, info.push_next(&mut feedback), mode);
        let ms = |feedback: &vk::PipelineCreationFeedback| feedback.duration as f64 / 1e6;
        let each: Vec<_> = each.iter().map(|stage| format!("{:.1}", ms(stage))).collect();
        log_timing!("The driver says {:.1} ms: {}", ms(&all), each.join(" "));
        pipeline
    }
}
impl Core {
    fn nothing(&self) -> vk::ShaderModule {
        const SOURCE: &str = "void main() { gl_Position = vec4(0.0); }";
        *self.nothing.get_or_init(|| {
            let spirv = super::glsl::compile(SOURCE, vk::ShaderStageFlags::VERTEX, &[]).expect("it is valid");
            super::shader_module(&self.device, &spirv).unwrap_or_else(|error| fatal("No shader module", error))
        })
    }
}
