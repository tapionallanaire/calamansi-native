// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-core`: PicaCore: command processor, draws, GPU timing, list hand-over to a decoder thread, save state.
//!
//! The command processor: register writes and what they start.
//!
//! The rasterizer, the judge and the interrupts are arguments, because the GPU unit owns them beside
//! this. That way a draw can borrow registers and rasterizer at once.

//!
//! `commands` walks a list and writes registers, `draw` makes the draws. While a list runs, all they work on is in a
//! [`Run`](commands::Run).

mod commands;
mod delay;
mod draw;
mod luts;
mod measure;
mod overwrites;
#[cfg(test)]
mod tests;

pub(crate) use commands::{CommandHeader, expand_mask, irq_matches};
pub use luts::Luts;
pub use measure::ListMeasures;
pub use overwrites::{
    MAX_COVER_VERTICES, MAX_COVER_VERTICES_LARGE, Overwrites, UsedOfLight, for_state_registers, may_overwrite,
};

use crate::draw_facts::FactCaches;
use crate::facts::DrawJudge;
use crate::list_handover::{CalledList, ListScanState};
use crate::list_repeat::{ListRepeat, ListRepeatFigures};
use crate::program_analysis::ProgramAnalysis;
use crate::rasterizer::Rasterizer;
use crate::regs::{DirtyRegs, LcdRegs, PackedAttribute, PixelFormat, Regs, ShaderMode, id};
use crate::shader::{AttributeBuffer, GeometryPipeline, OutputVertex, PrimitiveAssembler, ShaderEngine, ShaderSetup};
use crate::wide_screen::{WideScales, WideScreen};
use bytemuck::Zeroable;
use cal3ds_api::{PAddr, State, StateError, StateReader, StateWriter};
use cal3ds_common::checked_gpu_side;
use cal3ds_mem::GuestMemory;
use commands::{ListWords, Run};
use delay::DelayGenerator;
use std::path::PathBuf;
use std::sync::Arc;

/// State that rasterizers read. They clear the bits in `dirty` that they took over.
pub struct PicaState {
    pub regs: Regs,
    pub lcd: LcdRegs,
    pub vs: ShaderSetup,
    pub gs: ShaderSetup,
    pub luts: Luts,
    pub dirty: DirtyRegs,
    /// Of the draw that is made now.
    pub wide: WideScales,
    /// Whether the top screen has another shape than the console's, so that any draw may have scales.
    pub draws_wide: bool,
    pub draw: DrawSetup,
    /// Default values of vertex attributes.
    pub default_attributes: crate::AttributeBuffer,
    /// See [`PicaCore::command_site`]. Kept up to date at each draw.
    pub command_site: u64,
}

/// What the registers do not tell of the draw that is made now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrawSetup {
    /// No vertices of an earlier draw wait in the assembler. If some do, nothing is known of what the draw covers.
    pub assembler_empty: bool,
    // The rest is known once `draw_facts::hints` is called.
    /// The host is to run the vertex shader.
    pub accelerated: bool,
    pub overwrites_colour: bool,
    pub overwrites_depth: bool,
}

/// What the command processor calls while a list runs.
pub struct ListContext<'a> {
    pub rasterizer: &'a mut dyn Rasterizer,
    pub judge: &'a mut dyn DrawJudge,
    /// The list asked for the P3D interrupt; the value is the delay in ns.
    pub interrupts: &'a mut Vec<u64>,
    /// Copies of the list and of those it calls, made by the emulation thread.
    pub list_copy: Option<&'a [u8]>,
    pub called: &'a [CalledList],
    pub called_bytes: &'a [u8],
}

/// Called lists that were decoded from the copies made at hand-over, and those that were not.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CalledListFigures {
    pub from_copy: u32,
    /// Of those, that the game has written to since.
    pub rewritten: u32,
    pub past_the_copies: u32,
    pub another_list: u32,
}

/// Vertices that come one attribute at a time through the default attribute registers.
struct Immediate {
    vertex: AttributeBuffer,
    /// Next attribute of `vertex`.
    attribute: u32,
    reset_geometry_pipeline: bool,
    queue: PackedAttribute,
}
impl Immediate {
    fn reset(&mut self) {
        self.attribute = 0;
        self.reset_geometry_pipeline = true;
        self.queue.reset();
    }
}

/// Draws shaded on the CPU that follow each other (sprites, a quad each) are drawn by the host together: their triangles
/// stay here until something the drawing itself goes by is about to change. That is any register below the vertex
/// pipeline's (targets, textures, blending, lighting; the pipeline's, the vertex shader's and the geometry shader's only
/// decide what the triangles are), a draw that is not added to them, or the end of the list.
#[derive(Default)]
struct SoftwareBatch {
    triangles: Vec<OutputVertex>,
    open: bool,
    draws: u32,
}

/// Where the command processor is.
#[derive(Clone, Copy, Default)]
struct Position {
    addr: PAddr,
    /// In words.
    len: u32,
    index: u32,
}

/// What the command processor keeps for itself.
struct Processor {
    at: Position,
    delay: DelayGenerator,
    immediate: Immediate,
    assembler: PrimitiveAssembler,
    geometry: GeometryPipeline,
    batch: SoftwareBatch,
    /// Vertices on their way from the geometry shader to the assembler. Here for its room.
    emitted: Vec<(bool, AttributeBuffer)>,

    engine: Box<dyn ShaderEngine>,
    jit: bool,
    hardware_shaders: bool,

    wide: WideScreen,
    caches: FactCaches,
    programs: ProgramAnalysis,
    measures: measure::Measuring,
    /// Geometry shaders that the frame dump has had.
    dumped_programs: crate::debug::DumpedPrograms,

    run_ahead_suppressed: bool,
    /// The next of the copies of called lists. They are in the order of the jumps.
    called_next: usize,
    called: CalledListFigures,
    told_rewritten: u32,
    told_nowhere: u32,
}

pub struct PicaCore {
    pub state: PicaState,
    memory: Arc<GuestMemory>,
    processor: Processor,
    repeat: ListRepeat,
    /// The user's `load` folder.
    load_dir: PathBuf,
}

/// Registers as the GSP service sets them up.
fn initial_registers() -> Regs {
    let mut regs = Regs::default();
    let misc = &mut regs.internal.misc;
    misc.set_irq_autostop(1);
    misc.set_irq_mask(0xFFFF_FFF0);
    // Older versions of libctru do not set this. Without it they show a black screen for ever. The console does not need
    // it, because software that ran before has set it.
    misc.set_irq_compare(0x1234_5678);

    // From nn::gx::Initialize.
    let [top, bottom] = &mut regs.screens;
    top.set_address_left1(PAddr(0x181E_6000));
    top.set_address_left2(PAddr(0x1822_C800));
    top.set_address_right1(PAddr(0x1827_3000));
    top.set_address_right2(PAddr(0x182B_9800));
    bottom.set_address_left1(PAddr(0x1848_F000));
    bottom.set_address_left2(PAddr(0x184C_7800));
    for (screen, height) in [(top, 400), (bottom, 320)] {
        screen.set_width(240);
        screen.set_height(height);
        screen.set_stride(3 * 240);
        screen.set_color_format(PixelFormat::RGB8);
        screen.set_active_fb(0);
    }

    // Tales of the Abyss expects these.
    regs.internal.gs.set_max_input_attribute_index(1);
    regs.internal.gs.set_shader_mode(ShaderMode::VS);
    regs
}

impl PicaCore {
    pub fn new(memory: Arc<GuestMemory>) -> Self {
        let state = PicaState {
            regs: initial_registers(),
            lcd: LcdRegs::default(),
            vs: ShaderSetup::new(),
            gs: ShaderSetup::new(),
            luts: Luts::new(),
            dirty: DirtyRegs::ALL,
            wide: WideScales::default(),
            draws_wide: false,
            draw: DrawSetup::default(),
            default_attributes: AttributeBuffer::zeroed(),
            command_site: 0,
        };
        let mut wide = WideScreen::default();
        (wide.factor, wide.enabled) = (1.0, true);
        let processor = Processor {
            at: Position::default(),
            delay: DelayGenerator::default(),
            immediate: Immediate {
                vertex: AttributeBuffer::zeroed(),
                attribute: 0,
                reset_geometry_pipeline: true,
                queue: PackedAttribute::default(),
            },
            assembler: PrimitiveAssembler::default(),
            geometry: GeometryPipeline::new(),
            batch: SoftwareBatch::default(),
            emitted: Vec::new(),
            // Until `apply_settings`.
            engine: crate::shader::engine(false),
            jit: false,
            hardware_shaders: true,
            wide,
            caches: FactCaches::default(),
            programs: ProgramAnalysis::default(),
            measures: measure::Measuring::default(),
            dumped_programs: Default::default(),
            run_ahead_suppressed: false,
            called_next: 0,
            called: CalledListFigures::default(),
            told_rewritten: 0,
            told_nowhere: 0,
        };
        Self { state, memory, processor, repeat: ListRepeat::default(), load_dir: PathBuf::new() }
    }

    /// `ignore` only keeps the interrupt: the frame is not drawn.
    pub fn process_list(&mut self, list: PAddr, len: u32, ignore: bool, cx: &mut ListContext<'_>) {
        checked_gpu_side!("PicaCore::process_list");
        let Self { state, memory, processor, repeat, .. } = self;
        if ignore {
            cx.interrupts.push(processor.delay.take());
            return;
        }
        let words = match cx.list_copy {
            Some(copy) => ListWords::Copy(copy),
            // A command may have parameters behind the end of its list.
            None if memory.phys_len_from(list) != 0 => ListWords::in_memory(memory, list),
            None => {
                log::error!(target: "HW.GPU", "A command list at {:08X} is not in the emulated memory", list.0);
                return;
            }
        };
        processor.called_next = 0;

        // A list that is sent again unchanged need not be drawn again.
        let followed = !processor.run_ahead_suppressed
            && !crate::frame_state::is_active()
            && cx.rasterizer.list_results().is_some();
        if followed {
            let whole: Vec<u32> = (0..len / 4).map(|index| words.word(index)).collect();
            if repeat.try_repeat(memory, state, list, &whole, cx) {
                return;
            }
        }
        processor.at = Position { addr: list, len: len / 4, index: 0 };
        let recorder = followed.then_some(&mut *repeat);
        Run { memory, state, processor, cx, words, stop: false, repeat: recorder }.commands();
        if followed {
            repeat.end_list(memory, state, cx);
        }
        state.command_site = processor.at.site();
    }
    pub fn scan_state(&self) -> ListScanState {
        ListScanState::of(&self.state.regs.internal)
    }
    /// List address and position, to name the draw that is running.
    pub fn command_site(&self) -> u64 {
        self.state.command_site
    }
    /// Viewport height (the raw register) and colour buffer of the first draw, without running the list. `None` if there
    /// is no draw among the first 256 commands.
    pub fn guess_render_target(&self, list: PAddr, len: u32) -> Option<(u32, PAddr)> {
        const MOST_COMMANDS: u32 = 0x100;
        let regs = &self.state.regs.internal;
        let mut height = (regs.rasterizer.viewport_size_y(), false);
        let mut colour = (regs.framebuffer.framebuffer().color_buffer_address(), false);
        let mut draws = false;

        let mut words = ListWords::in_memory(&self.memory, list);
        let (mut len, mut index) = (len / 4, 0);
        for _ in 0..MOST_COMMANDS {
            if index >= len {
                break;
            }
            index += index % 2;
            let header = CommandHeader(words.word(index + 1));
            let mut value = words.word(index);
            index += 2;
            for i in 0..=header.extra() {
                if i != 0 {
                    value = words.word(index);
                    index += 1;
                }
                match header.id() + if header.sequential() { i } else { 0 } {
                    id::VIEWPORT_SIZE_Y => height = (value, true),
                    id::COLOR_BUFFER_ADDRESS => colour = (value, true),
                    id::TRIGGER_DRAW | id::TRIGGER_DRAW_INDEXED => draws = true,
                    // As the registers are before the list. Good enough for a guess.
                    register @ 0x23C..=0x23D => {
                        let channel = (register - id::COMMAND_BUFFER_TRIGGER[0]) as usize;
                        let addr = regs.pipeline.command_buffer().physical_address(channel);
                        if self.memory.phys_len_from(addr) != 0 {
                            words = ListWords::in_memory(&self.memory, addr);
                            (len, index) = (regs.pipeline.command_buffer().size(channel) / 4, 0);
                        }
                    }
                    _ => {}
                }
                if height.1 && colour.1 && draws {
                    return Some((height.0, crate::regs::decode_address(colour.0)));
                }
            }
        }
        draws.then(|| (height.0, crate::regs::decode_address(colour.0)))
    }
    pub fn set_run_ahead_suppressed(&mut self, on: bool) {
        self.processor.run_ahead_suppressed = on;
    }
    pub fn take_called_list_figures(&mut self) -> CalledListFigures {
        std::mem::take(&mut self.processor.called)
    }
    /// What `Experiment::MeasureCommandLists` counted, for the hitch tracker.
    pub fn take_measures(&mut self) -> ListMeasures {
        self.processor.measures.take()
    }
    pub fn note_fill(&mut self, start: PAddr, end: PAddr, value: u32, mode: u32) {
        self.repeat.note_fill(start, end, value, mode);
    }
    pub fn note_transfer(&mut self) {
        self.repeat.note_transfer();
    }
    pub fn take_repeat_figures(&mut self) -> ListRepeatFigures {
        self.repeat.take_figures()
    }
    pub fn reset_heuristics(&mut self, rasterizer: &mut dyn Rasterizer, wide_too: bool) {
        self.repeat.forget(rasterizer);
        self.processor.programs.reset();
        self.processor.caches.blur = Default::default();
        if wide_too {
            self.reset_wide();
        }
    }
    /// Forgets what is known of the game. The factor stays.
    fn reset_wide(&mut self) {
        let wide = &mut self.processor.wide;
        let factor = wide.factor;
        *wide = WideScreen::default();
        (wide.factor, wide.enabled) = (factor, true);
        self.state.wide = WideScales::default();
        self.state.draws_wide = false;
    }
    /// Where [`Self::load_wide_patch`] looks: `UserDirs::get(UserPath::LoadDir)`.
    pub fn set_load_dir(&mut self, folder: PathBuf) {
        self.load_dir = folder;
    }
    pub fn load_wide_patch(&mut self, program_id: u64) {
        let file = self.load_dir.join(format!("mods/{program_id:016X}/widescreen.txt"));
        self.processor.wide.load_patch(&file);
    }
    pub fn set_wide_factor(&mut self, factor: f32) {
        self.processor.wide.factor = factor;
    }
    pub fn apply_settings(&mut self, settings: &cal3ds_api::Settings) {
        let processor = &mut self.processor;
        processor.hardware_shaders = settings.use_hw_shader;
        if processor.jit != settings.use_shader_jit {
            processor.jit = settings.use_shader_jit;
            processor.engine = crate::shader::engine(processor.jit);
            self.state.vs.cached_shader = None;
            self.state.gs.cached_shader = None;
        }
    }
}

impl State for PicaCore {
    fn save(&self, w: &mut StateWriter<'_>) {
        let Self { state, processor, .. } = self;
        w.pod(&state.lcd);
        w.pod(&state.regs);
        state.vs.save(w);
        state.gs.save(w);
        state.luts.save(w);
        w.pod(&state.default_attributes);
        let Immediate { vertex, attribute, reset_geometry_pipeline, queue } = &processor.immediate;
        w.pod(vertex);
        w.pod(attribute);
        w.flag(*reset_geometry_pipeline);
        w.pod(queue);
        processor.delay.save(w);
        processor.geometry.save(w);
        processor.assembler.save(w);
        let Position { addr, len, index } = processor.at;
        w.pod(&[addr.0, len, index]);
    }
    /// Marks everything dirty.
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let Self { state, processor, .. } = self;
        state.lcd = r.pod()?;
        state.regs = r.pod()?;
        state.vs.load(r)?;
        state.gs.load(r)?;
        state.luts.load(r)?;
        state.default_attributes = r.pod()?;
        let immediate =
            Immediate { vertex: r.pod()?, attribute: r.pod()?, reset_geometry_pipeline: r.flag()?, queue: r.pod()? };
        if immediate.attribute as usize >= immediate.vertex.len() || immediate.queue.index > 3 {
            return Err(StateError::Invalid("immediate mode"));
        }
        processor.immediate = immediate;
        processor.delay.load(r)?;
        processor.geometry.load(r)?;
        processor.assembler.load(r)?;
        let [addr, len, index] = r.pod()?;
        processor.at = Position { addr: PAddr(addr), len, index };
        state.command_site = processor.at.site();

        state.dirty = DirtyRegs::ALL;
        // The shaders of the state are others than those that were compiled.
        state.vs.cached_shader = None;
        state.gs.cached_shader = None;
        Ok(())
    }
}
