// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-work-rules`: Work rules that leave out repeated eye passes and second scene passes.
//!
//! Rules for images that are drawn twice: once for each eye with the 3D slider at 0, or a part of a pixel apart.
//!
//! All of them vote `Redundant`. A profiling build may switch them off while a game runs (`KeepRepeatedPass`,
//! `KeepSecondScenePass`, `KeepSceneCopy`), and has them say more on why a run was no repetition (`ExplainScenePasses`).
//! `verify` checks now and then that what they would leave out gives what they take it to give; without it that is
//! never checked.

mod repeated_eye;
mod repeated_run;
#[cfg(test)]
mod tests;
mod twin_pass;

use crate::work_rules::{RuleVerify, WorkRule};
use cal3ds_api::PAddr;
use cal3ds_common::logging::Experiment;
use cal3ds_pica::facts::{DrawPixelCopy, TransferFacts};
use std::ops::Range;

type Verify = Option<Box<dyn RuleVerify>>;
/// Carries out what a draw that copies pixels would have done.
pub type PixelCopier = Box<dyn FnMut(&DrawPixelCopy) + Send>;

/// Frames in a row in which a second run was the first until it is left out.
const FRAMES_ALIKE: u32 = 4;
/// Frames for which nothing is left out after a check found a second run to make another image than the first.
const HELD_AFTER_CHECK: u32 = 1800;
/// Counts of frames in a row stop here.
const MOST_FRAMES: u32 = 1 << 20;

/// The second eye repeats the first draw by draw.
pub fn repeated_eye(verify: Option<Box<dyn RuleVerify>>) -> Box<dyn WorkRule> {
    Box::new(repeated_eye::RepeatedEye::new(verify))
}
/// A run of draws repeats an earlier run of the frame.
pub fn repeated_run(verify: Option<Box<dyn RuleVerify>>) -> Box<dyn WorkRule> {
    Box::new(repeated_run::RepeatedRun::new(verify))
}
/// Two passes that give the same picture in two buffers. [`twin_pass_with_copy`] is the rule of the C++. Without someone to carry it out later, the copy between the two
/// is never put off: [`twin_pass_with_copy`] saves that as well.
pub fn twin_pass(verify: Option<Box<dyn RuleVerify>>) -> Box<dyn WorkRule> {
    Box::new(twin_pass::TwinPass::new(None, verify))
}
/// The same, which also puts off the copy between the passes. `copy` is called from inside of the rule. What it is given
/// has to be done, in that order, before the piece of work the rule was just asked or told about. It is the copy of
/// `GPU::CarryOutPixelCopy`, and must not ask or tell the rules anything.
pub fn twin_pass_with_copy(copy: PixelCopier, verify: Option<Box<dyn RuleVerify>>) -> Box<dyn WorkRule> {
    Box::new(twin_pass::TwinPass::new(Some(copy), verify))
}

/// Lines written to say why a second run was no repetition.
fn most_lines() -> u32 {
    if Experiment::ExplainScenePasses.on() { 12 } else { 2 }
}
fn source_of(facts: &TransferFacts<'_>) -> Range<PAddr> {
    facts.source..facts.source_end
}
fn dest_of(facts: &TransferFacts<'_>) -> Range<PAddr> {
    facts.dest..facts.dest_end
}
