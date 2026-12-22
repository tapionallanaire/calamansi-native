// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-core`: PicaCore: command processor, draws, GPU timing, list hand-over to a decoder thread, save state.
//!
//! The command processor: register writes and what they start.
//!
//! The rasterizer, the judge and the interrupts are arguments, because the GPU unit owns them beside
//! this. That way a draw can borrow registers and rasterizer at once.

use crate::facts::DrawJudge;
use crate::list_handover::{CalledList, ListScanState};
use crate::list_repeat::ListRepeatFigures;
use crate::rasterizer::Rasterizer;
use crate::regs::{DirtyRegs, LcdRegs, Regs};
use crate::shader::ShaderSetup;
use crate::wide_screen::WideScales;
use cal3ds_api::{PAddr, State, StateError, StateReader, StateWriter};
use cal3ds_mem::GuestMemory;
use std::sync::Arc;

/// State that rasterizers read. They clear the bits in `dirty` that they took over.
pub struct PicaState {
    pub regs: Regs,
    pub lcd: LcdRegs,
    pub vs: ShaderSetup,
    pub gs: ShaderSetup,
    pub luts: Luts,
    pub dirty: DirtyRegs,
    pub wide: WideScales,
    /// Default values of vertex attributes.
    pub default_attributes: crate::AttributeBuffer,
}

/// Tables that registers fill through a port.
#[derive(Clone, Debug, Default)]
pub struct Luts {
    /// 24 tables of 256 raw entries.
    pub lighting: Vec<[u32; 256]>,
    pub fog: Vec<u32>,
    pub proctex_noise: Vec<u32>,
    pub proctex_color_map: Vec<u32>,
    pub proctex_alpha_map: Vec<u32>,
    pub proctex_color: Vec<u32>,
    pub proctex_diff: Vec<u32>,
    /// Bit per table that changed: 0 to 23 lighting, then in the order above.
    pub dirty: u32,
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

pub struct PicaCore {
    pub state: PicaState,
    memory: Arc<GuestMemory>,
}

impl PicaCore {
    pub fn new(memory: Arc<GuestMemory>) -> Self {
        todo!("pica-core")
    }
    /// `ignore` only keeps the interrupt: the frame is not drawn.
    pub fn process_list(&mut self, list: PAddr, len: u32, ignore: bool, cx: &mut ListContext<'_>) {
        todo!("pica-core")
    }
    pub fn scan_state(&self) -> ListScanState {
        todo!("pica-core")
    }
    /// List address and position, to name the draw that is running.
    pub fn command_site(&self) -> u64 {
        todo!("pica-core")
    }
    /// Viewport height and colour buffer of the first draw, without running the list.
    pub fn guess_render_target(&self, list: PAddr, len: u32) -> Option<(u32, PAddr)> {
        todo!("pica-core")
    }
    pub fn set_run_ahead_suppressed(&mut self, on: bool) {
        todo!("pica-core")
    }
    pub fn note_fill(&mut self, start: PAddr, end: PAddr, value: u32, mode: u32) {
        todo!("pica-core")
    }
    pub fn note_transfer(&mut self) {
        todo!("pica-core")
    }
    pub fn take_repeat_figures(&mut self) -> ListRepeatFigures {
        todo!("pica-core")
    }
    pub fn reset_heuristics(&mut self, rasterizer: &mut dyn Rasterizer, wide_too: bool) {
        todo!("pica-core")
    }
    pub fn load_wide_patch(&mut self, program_id: u64) {
        todo!("pica-core")
    }
    pub fn set_wide_factor(&mut self, factor: f32) {
        todo!("pica-core")
    }
    pub fn apply_settings(&mut self, settings: &cal3ds_api::Settings) {
        todo!("pica-core")
    }
}
impl State for PicaCore {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("pica-core")
    }
    /// Marks everything dirty.
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("pica-core")
    }
}
