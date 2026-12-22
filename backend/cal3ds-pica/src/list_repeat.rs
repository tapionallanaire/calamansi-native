// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-list-repeat`: Shader program analysis and command-list repeat (reuse of unchanged render results).
//!
//! Command lists that draw the same as before: their picture is kept and put back.
//!
//! `pica-core` calls this where the C++ keeps its books (`pica_core.cpp` 382-636) and leaves the rest to this unit, which
//! may therefore change the signatures here and the places in `core.rs`, `core/commands.rs` and `core/draw.rs` that call
//! them. What they do not allow for yet:
//!
//! - A check (`RunListChecking`) runs the list with its draws keyed instead of made and its interrupts held, stops at the
//!   first difference, and then puts back what the run changed: assembler, geometry pipeline, immediate mode, delay and
//!   the next called list.
//! - `note_draw` has to say whether the draw is skipped, and `end_list` to know whether assembler and geometry pipeline are
//!   empty. A vertex in immediate mode ends the following of a list.
//! - The lighting tables are hashed again when `PicaState::luts.lighting_writes` has changed, not by their dirty bits,
//!   which the rasterizer clears.

use crate::core::{ListContext, PicaState};
use bytemuck::{Pod, Zeroable};
use cal3ds_api::PAddr;
use cal3ds_mem::GuestMemory;

/// Why a list was not repeated. Printed in the statistics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum RepeatEnd {
    Same,
    Differed,
    FirstRun,
    ShadowOrFlipped,
    AssemblerBusy,
    ScissorExcluding,
    FirstNotOverwriting,
    FirstNotCovering,
    OtherTarget,
    OutsideArea,
    DepthNotKept,
    TooManyVertices,
    IndexData,
    VertexData,
    ShadowTexture,
    OwnDepthRead,
    OwnColourRead,
    OwnColourOutside,
    TooManyTextureBytes,
    TextureData,
    Immediate,
    Jumped,
    NoDraws,
    AssemblerAtEnd,
    CaptureFailed,
    NotFollowed,
    BackedOff,
    GsUniformInput,
    GsBusyAtEnd,
    FewDraws,
    NoRoom,
    OverBudget,
    DrawLeftOut,
}
impl RepeatEnd {
    pub const COUNT: usize = Self::DrawLeftOut as usize + 1;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct ListRepeatFigures {
    pub repeated: u32,
    pub draws_left_out: u32,
    pub different: u32,
    pub not_put_back: u32,
    pub kept: u32,
    /// By [`RepeatEnd`]: of all lists, and of those for the bottom screen.
    pub ends: [[u32; RepeatEnd::COUNT]; 2],
    pub verified: u32,
    pub verified_different: u32,
}
impl Default for ListRepeatFigures {
    fn default() -> Self {
        Self::zeroed()
    }
}

/// Records of lists and the slots of kept pictures.
#[derive(Default)]
pub struct ListRepeat {
    _private: (),
}
impl ListRepeat {
    /// Before a list: puts its picture back if nothing it reads has changed. `true` if the draws may be
    /// skipped; the registers are then set as the list leaves them.
    pub fn try_repeat(
        &mut self,
        memory: &GuestMemory,
        pica: &mut PicaState,
        list: PAddr,
        words: &[u32],
        cx: &mut ListContext<'_>,
    ) -> bool {
        todo!("pica-list-repeat")
    }
    /// Per draw while a list is recorded.
    pub fn note_draw(&mut self, memory: &GuestMemory, pica: &mut PicaState, indexed: bool, cx: &mut ListContext<'_>) {
        todo!("pica-list-repeat")
    }
    pub fn end_list(&mut self, memory: &GuestMemory, pica: &mut PicaState, cx: &mut ListContext<'_>) {
        todo!("pica-list-repeat")
    }
    /// What covered the target before the list, instead of its first draw.
    pub fn note_fill(&mut self, start: PAddr, end: PAddr, value: u32, mode: u32) {
        todo!("pica-list-repeat")
    }
    pub fn note_transfer(&mut self) {
        todo!("pica-list-repeat")
    }
    pub fn forget(&mut self, rasterizer: &mut dyn crate::Rasterizer) {
        todo!("pica-list-repeat")
    }
    pub fn take_figures(&mut self) -> ListRepeatFigures {
        todo!("pica-list-repeat")
    }
}
