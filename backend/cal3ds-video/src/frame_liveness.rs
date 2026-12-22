// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-liveness`: FrameLiveness and WorkRules: leaving out GPU work nobody sees.
//!
//! The rule "nobody sees its result", made from the solver in `liveness`.

use crate::work_rules::WorkRule;
use cal3ds_api::PAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The part other threads use. The rule itself is in `WorkRules`.
#[derive(Default)]
pub struct FrameLiveness {
    skip_suppressed_handover: AtomicBool,
}
impl FrameLiveness {
    pub fn rule(self: &Arc<Self>) -> Box<dyn WorkRule> {
        todo!("video-root-liveness")
    }
    /// The CPU reads what the GPU drew: that work is needed.
    pub fn note_guest_read(&self, addr: PAddr, len: u32) {
        todo!("video-root-liveness")
    }
    pub fn note_display(&self, screens: &[cal3ds_pica::regs::FramebufferConfig; 2]) {
        todo!("video-root-liveness")
    }
    pub fn note_suppressed_vblank(&self) {
        todo!("video-root-liveness")
    }
    pub fn set_run_ahead_suppressed(&self, on: bool) {
        todo!("video-root-liveness")
    }
    pub fn reset_run_ahead_skip(&self) {
        todo!("video-root-liveness")
    }
    /// The whole hand-over of a suppressed frame may be left out.
    pub fn skips_suppressed_handover(&self) -> bool {
        self.skip_suppressed_handover.load(Ordering::Acquire)
    }
    /// Text of `frame_liveness_explain`: why each step of the last frame was kept.
    pub fn explain(&self) -> String {
        todo!("video-root-liveness")
    }
}
