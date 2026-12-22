// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-liveness`: FrameLiveness and WorkRules: leaving out GPU work nobody sees.
//!
//! Rules that vote on each piece of GPU work before it runs.

use cal3ds_api::PAddr;
use cal3ds_pica::facts::{DrawFacts, DrawJudge, DrawPixelCopy, FillFacts, FrameFacts, TransferFacts, Vote};

pub trait WorkRule: Send {
    fn name(&self) -> &'static str;
    /// For the statistics: what it means that this rule left work out.
    fn why(&self) -> &'static str;
    fn on_draw(&mut self, facts: &mut dyn DrawFacts) -> Vote;
    fn on_fill(&mut self, facts: &FillFacts<'_>) -> Vote {
        Vote::Carry
    }
    fn on_transfer(&mut self, facts: &TransferFacts<'_>) -> Vote {
        Vote::Carry
    }
    /// The work it voted on ran.
    fn on_done(&mut self) {}
    /// Another rule left the work out as unseen.
    fn on_unseen(&mut self) {}
    /// Something ran that no rule was asked about.
    fn on_other_work(&mut self) {}
    fn on_frame_end(&mut self, facts: &FrameFacts<'_>) {}
    fn on_game_access(&mut self, from: PAddr, to: PAddr, write: bool) {}
    fn on_settle(&mut self) {}
}

/// Checks a rule now and then by doing the work anyway and comparing memory.
pub trait RuleVerify: Send {
    fn due(&mut self) -> bool;
    /// Keeps what is in the range now.
    fn keep(&mut self, start: PAddr, end: PAddr) -> bool;
    fn differs(&mut self, rule: &'static str, start: PAddr, end: PAddr) -> bool;
    fn apart(&mut self, rule: &'static str, copy: &DrawPixelCopy);
}

#[derive(Default)]
pub struct WorkRules {
    rules: Vec<Box<dyn WorkRule>>,
    last_why: &'static str,
}
impl WorkRules {
    /// Rules vote in the order they are added.
    pub fn add(&mut self, rule: Box<dyn WorkRule>) {
        self.rules.push(rule);
    }
    pub fn leaves_out_fill(&mut self, facts: &FillFacts<'_>) -> bool {
        todo!("video-root-liveness")
    }
    pub fn leaves_out_transfer(&mut self, facts: &TransferFacts<'_>) -> bool {
        todo!("video-root-liveness")
    }
    pub fn end_frame(&mut self, facts: &FrameFacts<'_>) {
        todo!("video-root-liveness")
    }
    pub fn game_access(&mut self, from: PAddr, to: PAddr, write: bool) {
        todo!("video-root-liveness")
    }
    pub fn settle(&mut self) {
        todo!("video-root-liveness")
    }
    pub fn last_why(&self) -> &'static str {
        self.last_why
    }
    pub fn take_statistics(&mut self, vblanks: u32) -> String {
        todo!("video-root-liveness")
    }
}
impl DrawJudge for WorkRules {
    fn leaves_out_draw(&mut self, facts: &mut dyn DrawFacts) -> bool {
        todo!("video-root-liveness")
    }
    fn other_work(&mut self) {
        todo!("video-root-liveness")
    }
}
