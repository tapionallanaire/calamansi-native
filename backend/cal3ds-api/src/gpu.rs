// SPDX-License-Identifier: GPL-3.0-or-later
//! The GPU as memory, kernel and services see it. `cal3ds_video::Gpu` implements it.

use crate::host::{Display, NativeWindow};
use crate::{KResult, PAddr, Settings, StateError, StateReader, StateWriter, VAddr};
use std::sync::Arc;

/// Cycles of one console frame.
pub const FRAME_TICKS: u64 = 4_481_136;

/// `GSP::InterruptId`; the numbers go into shared memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GspInterrupt {
    Psc0 = 0,
    Psc1 = 1,
    Pdc0 = 2,
    Pdc1 = 3,
    Ppf = 4,
    P3d = 5,
    Dma = 6,
}

/// Work that finished, to be delivered `delay_ns` after `submitted` (guest cycles).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RaisedInterrupt {
    pub id: GspInterrupt,
    pub submitted: i64,
    pub delay_ns: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FillUnit {
    pub start: VAddr,
    pub value: u32,
    pub end: VAddr,
    pub control: u16,
}

/// A GX command, decoded from the queue in GSP shared memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GxCommand {
    Dma { src: VAddr, dst: VAddr, len: u32 },
    CommandList { addr: VAddr, len: u32, flags: u32, flush: bool },
    Fill([FillUnit; 2]),
    DisplayTransfer { src: VAddr, dst: VAddr, src_dim: u32, dst_dim: u32, flags: u32 },
    TextureCopy { src: VAddr, dst: VAddr, len: u32, src_gap: u32, dst_gap: u32, flags: u32 },
    CacheFlush([(VAddr, u32); 3]),
}

/// `GSP::FrameBufferInfo`: what a game puts in shared memory for a buffer swap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct FramebufferInfo {
    pub active: u32,
    pub left: VAddr,
    pub right: VAddr,
    pub stride: u32,
    pub format: u32,
    pub shown: u32,
    pub unknown: u32,
}

/// Why the emulation thread waits for the decoder thread. The figures per reason tell which guard costs
/// time, so give the closest one; `COUNT` sizes the tables.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GpuWait {
    Other = 0,
    Command,
    Register,
    BufferSwap,
    VBlank,
    MemoryAccess,
    MapPages,
    NothingToRun,
    ReadGpuNewer,
    ReadGpuWritten,
    ReadWatched,
    WriteSurface,
    WriteWatched,
    WriteVertexData,
    WriteIndexData,
    WriteTexture,
    WriteCalledList,
    WriteOtherReference,
    WriteBesideReference,
    WriteGpuWritten,
    BesideGpuWritten,
}

impl GpuWait {
    pub const COUNT: usize = Self::BesideGpuWritten as usize + 1;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetReason {
    ClearAll,
    StateLoad,
    TitleSwitch,
    RendererReset,
}

/// Calls of guest memory into the GPU. For the emulation thread only: the decoder thread already holds
/// the `GpuCore` lock and calls its `Rasterizer` directly.
///
/// The C++ `MemorySystem` also asks for pending work and notes accesses, so those are here and not in
/// [`GpuPort`].
pub trait RasterizerHooks: Send + Sync {
    /// Writes cached surfaces back to guest memory.
    fn flush(&self, addr: PAddr, len: u32);
    /// Guest memory is about to change: drops cached surfaces there.
    fn invalidate(&self, addr: PAddr, len: u32);
    fn flush_and_invalidate(&self, addr: PAddr, len: u32);
    fn has_pending(&self) -> bool;
    /// Returns once the queue is empty. Never call it with a guard or page-mark lock held.
    fn wait_idle(&self, why: GpuWait);
    /// Counts an access that did not have to wait, for the figures.
    fn note_access(&self, why: GpuWait);
    /// The game is about to read or write memory a surface covers and the queue is empty: work that the
    /// rules put off there is done first.
    fn note_game_access(&self, addr: PAddr, len: u32, write: bool);
    /// GPU registers mapped in the IO area.
    fn read_reg(&self, addr: VAddr) -> u32;
    fn write_reg(&self, addr: VAddr, value: u32);
}

/// A picture of the screens, RGBA8, top row first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Screenshot {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub trait GpuPort: RasterizerHooks {
    fn submit(&self, now: i64, command: &GxCommand) -> KResult;
    fn set_buffer_swap(&self, screen: u32, info: &FramebufferInfo);
    /// LCD fill of both screens (`SetLcdForceBlack`): RGB, and an enable bit at 24.
    fn set_color_fill(&self, fill: u32);
    /// The console's VBlank: shows the frame and settles the frame's bookkeeping.
    fn vblank(&self, now: i64);
    /// The GPU's part of a frame's end (`EndGpuFrame`): waits until the host GPU is at most one frame of the game behind,
    /// and governs the resolution. `Machine::end_frame` calls it, before it waits for the time of the frame. Does nothing
    /// where the decoder thread composes, which then does this itself after `vblank`.
    fn end_frame(&self);
    /// Whether finished work may be reported before the host GPU has done it.
    fn completes_early(&self) -> bool;
    fn take_interrupts(&self, out: &mut Vec<RaisedInterrupt>);

    /// Loads shaders and caches of another title (`gsp` calls it when an application starts).
    fn switch_disk_resources(&self, title_id: u64);
    /// The last load of the disk cache ended in a crash, so the cache was dropped.
    fn disk_resources_load_crashed(&self) -> bool;
    /// Settings that depend on the title are the implementor's to look up (`GSP_GPU::ApplyPerProgramSettings`): the right
    /// eye, accurate multiplication and the shader fixup. Forgets what the policies learnt only for another title.
    fn apply_settings(&self, settings: &Arc<Settings>, title_id: u64);
    /// Forgets what the policies learnt about the game's work.
    fn reset_heuristics(&self, reason: ResetReason);

    /// Returns only after the old window is out of use.
    fn set_window(&self, display: Display, window: Option<NativeWindow>);
    fn resize(&self, display: Display, width: u32, height: u32, portrait: bool);
    fn set_visible(&self, display: Display, visible: bool);
    /// Draws the last frame again, while the emulation is paused.
    fn redraw(&self);
    /// `None` if the renderer cannot.
    fn screenshot(&self) -> Option<Screenshot>;
    /// Free camera of the RPC server: a transform of every vertex position. `skip_2d` leaves vertices
    /// with w near 1 as they are.
    fn set_free_camera(&self, matrix: &[f32; 16], skip_2d: bool);
    /// Host GPU time of the last frame, in nanoseconds, once `want_gpu_time(true)` was called.
    fn last_gpu_time(&self) -> Option<u64>;
    fn want_gpu_time(&self, on: bool);

    /// A replay runs: do not present and do not count its frames.
    fn set_run_ahead_suppressed(&self, suppressed: bool);
    /// Memory pages that a Run-Ahead restore changed back.
    fn invalidate_run_ahead_pages(&self, pages: &[PAddr]);

    /// Waits for idle first. In `RunAhead` mode surfaces stay on the host GPU.
    fn save(&self, w: &mut StateWriter<'_>);
    fn load(&self, r: &mut StateReader<'_>) -> Result<(), StateError>;
    /// After the timing was loaded: the next VBlank is at `ticks`, which paces early completions.
    fn sync_next_vblank(&self, ticks: i64);
}
