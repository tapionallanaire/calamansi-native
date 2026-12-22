// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-fastinterp-exec-thumb`: FastInterp Thumb and fused handlers.

use crate::fast_decode::handler;
use crate::fast_exec_arm::Handler;

/// Fills the numbers from `handler::THUMB_BASE` on: Thumb-1, `BL` pairs and fused pairs.
pub fn install(table: &mut [Handler; handler::COUNT]) {
    todo!("arm-fastinterp-exec-thumb")
}
