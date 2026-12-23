// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/video_core/gpu.cpp and src/audio_core/hle/hle.cpp. Copyright Citra / Azahar Emulator
// Project contributors.
//! Unit `core-root-system`: the VBlank and the clock of the DSP.

use cal3ds_api::gpu::FRAME_TICKS;
use cal3ds_api::host::HostEvent;
use cal3ds_common::hitch_tracker::{GpuCall, note_gpu_calls};
use cal3ds_hle::bundled_mods::BundledMods;
use cal3ds_hle::gsp::Gsp;
use cal3ds_kernel::Machine;
use cal3ds_kernel::svc::wait_trace;
use cal3ds_kernel::timing::EventId;
use cal3ds_video::gpu::Gpu;
use std::sync::Arc;

pub(super) const VBLANK: &str = "VBlank";
/// Cycles to the first tick after the DSP was made or a state was loaded.
const FIRST_DSP_TICK: i64 = 1_310_720;

/// In [`Machine::ext`]: numbers of the events.
#[derive(Clone, Copy)]
struct Events {
    vblank: EventId,
    dsp_tick: EventId,
}
/// In [`Machine::ext`]: a VBlank was, and the run loop has not ended its frame yet.
pub(super) struct VBlankPassed;

pub(super) fn register(m: &mut Machine) {
    let vblank = m.register_event(VBLANK, run_vblank);
    let dsp_tick = m.register_event("DSP tick", tick_dsp);
    m.timing.schedule(FRAME_TICKS as i64, vblank, 0, Some(0));
    m.timing.schedule(FIRST_DSP_TICK, dsp_tick, 0, Some(0));
    m.ext.insert(Events { vblank, dsp_tick });
}

/// After GPU and timing were loaded. A save state does not keep how far the DSP was, so its clock begins anew.
pub(crate) fn after_load(m: &mut Machine, restart_dsp: bool) {
    let Some(&Events { vblank, dsp_tick }) = m.ext.get() else { return };
    match m.timing.time_left(vblank, 0) {
        Some(left) => m.gpu.sync_next_vblank(m.timing.ticks_of(0) + left),
        None => {
            log::error!("The state has no VBlank to come");
            m.timing.schedule(FRAME_TICKS as i64, vblank, 0, Some(0));
        }
    }
    if restart_dsp {
        m.timing.unschedule_all(dsp_tick);
        m.timing.schedule(FIRST_DSP_TICK, dsp_tick, 0, Some(0));
    }
}

fn run_vblank(m: &mut Machine, _: u64, late: i64) {
    let due = m.timing.ticks() - late;
    // What a game swaps through shared memory would appear a frame late otherwise.
    m.with::<Gsp, _>(|gsp, m| gsp.show_framebuffers(m));
    m.gpu.vblank(due);
    m.pump_ports();
    for hook in m.hooks.vblank.clone() {
        hook(m);
    }
    wait_trace::note_vblank(m);
    m.collect();
    let [reads, writes] = m.mem.take_announced();
    note_gpu_calls(GpuCall::MemoryRead, reads);
    note_gpu_calls(GpuCall::MemoryWrite, writes);
    m.ext.insert(VBlankPassed);

    // The screen of a title with a 60 fps mod may run at a multiple of 60 Hz. The loader decides that, also for a title
    // that another one starts.
    let multiplier = m.ext.get::<BundledMods>().map_or(1, BundledMods::refresh_multiplier).max(1);
    let period = m.ext.get::<Arc<Gpu>>().map_or(FRAME_TICKS as i64, |gpu| {
        if gpu.set_refresh_multiplier(multiplier) != multiplier {
            m.host.event(HostEvent::Refresh(60.0 * multiplier as f32));
        }
        gpu.vblank_period()
    });
    if let Some(&Events { vblank, .. }) = m.ext.get() {
        m.timing.schedule(period - late, vblank, 0, None);
    }
}

fn tick_dsp(m: &mut Machine, _: u64, late: i64) {
    let next = m.dsp.tick(m.pacing.stable_frame_time_scale.get());
    m.pump_ports();
    if let Some(&Events { dsp_tick, .. }) = m.ext.get() {
        m.timing.schedule((next - late).max(0), dsp_tick, 0, None);
    }
}
