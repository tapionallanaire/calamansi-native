// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-work-rules`: Work rules that leave out repeated eye passes and second scene passes.
//!
//! Rules for frames that are drawn twice with the 3D slider at 0.

use crate::work_rules::{RuleVerify, WorkRule};

/// The second eye repeats the first draw by draw.
pub fn repeated_eye(verify: Option<Box<dyn RuleVerify>>) -> Box<dyn WorkRule> {
    todo!("raster-cache-work-rules")
}
/// A run of draws repeats an earlier run of the frame.
pub fn repeated_run(verify: Option<Box<dyn RuleVerify>>) -> Box<dyn WorkRule> {
    todo!("raster-cache-work-rules")
}
/// Two passes that give the same picture in two buffers.
pub fn twin_pass(verify: Option<Box<dyn RuleVerify>>) -> Box<dyn WorkRule> {
    todo!("raster-cache-work-rules")
}
