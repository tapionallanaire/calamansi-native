// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-liveness`: FrameLiveness and WorkRules: leaving out GPU work nobody sees.
//!
//! Work a game sends to the GPU that need not be carried out, and the rules that find it.
//!
//! A game in stereoscopic mode renders the top screen twice, and with one eye on display one of the two is for nothing.
//! Games also render things twice for other reasons. No one way of telling covers all games: they keep the eyes in one
//! buffer or in two, share a depth buffer between them or not, clear with fills, with a quad or with a box around the
//! scene, pass one eye's image through the other's buffer, or draw the bottom screen over what an eye left behind. So
//! there are several rules, each for the cases it can be sure of:
//!
//! - A rule is a [`WorkRule`] with its own state, added in one place (`Gpu::new`). Nothing else knows the rules by name.
//! - Every rule is told of every draw, fill, transfer and copy, whatever the others make of it, and votes. Work is left
//!   out if any rule votes for that. So the order of the rules does not matter, and what a rule covers does not change
//!   when another is added or switched off.
//! - [`Vote::Unseen`]: nobody gets to see the result, and what the work would have written is stale from then on.
//!   [`Vote::Redundant`]: the result is there already, memory is as if the work had been carried out. A rule keeps its
//!   own books as if work that another left out had been carried out. The watch over stale memory is kept by the one
//!   rule that votes `Unseen` ([`FrameLiveness`](crate::frame_liveness::FrameLiveness)); a second one of that kind would
//!   have to report what it leaves stale to that watch, which is not provided for. Where one votes `Unseen` and another
//!   `Redundant`, nothing is stale, and all of them are told ([`WorkRule::on_done`]).
//! - What costs something to find out about a draw is worked out when [`DrawFacts`] is first asked for it. A rule asks
//!   only once the cheap facts leave the question open, and returns at once if it is not in the middle of something.
//! - What each rule leaves out and what it costs is counted here, the same way for all, and logged ("Work rules, a
//!   frame: ..."), so that coverage can be checked game by game after a change.
//!
//! To add a rule, find out what the game does (a frame dump, or the frame in outline that `FrameLiveness` writes when a
//! transfer is left out but none of the draws before it), write it, add it in `Gpu::new`, and run the coverage check
//! over all games.
//!
//! Two things that leave work out are not rules: `RightEyeDisabler`, which goes by the order of command lists, and
//! `cal3ds_pica::list_repeat`, which goes by whole lists and tells the rules with [`DrawJudge::other_work`].

use cal3ds_api::PAddr;
use cal3ds_common::checked_gpu_side;
use cal3ds_common::logging::PROFILING;
use cal3ds_pica::facts::{DrawFacts, DrawJudge, DrawPixelCopy, FillFacts, FrameFacts, TransferFacts, Vote};
use std::fmt::Write;
use std::time::{Duration, Instant};

pub trait WorkRule: Send {
    fn name(&self) -> &'static str;
    /// For the statistics: what it means that this rule left work out.
    fn why(&self) -> &'static str;
    fn on_draw(&mut self, facts: &mut dyn DrawFacts) -> Vote;
    fn on_fill(&mut self, _facts: &FillFacts<'_>) -> Vote {
        Vote::Carry
    }
    fn on_transfer(&mut self, _facts: &TransferFacts<'_>) -> Vote {
        Vote::Carry
    }
    /// The work just voted on counts as done, whatever this rule made of it: one of the rules found its result to be
    /// there already.
    fn on_done(&mut self) {}
    /// The work just voted on was left out as unseen, and no rule found its result to be there already.
    fn on_unseen(&mut self) {}
    /// Something that no rule was asked about is about to write what the GPU draws to: the result of a command list is
    /// put back in place of its draws.
    fn on_other_work(&mut self) {}
    fn on_frame_end(&mut self, _facts: &FrameFacts<'_>) {}
    /// The game is about to read or write this memory, and the decoder has been waited for: what the rule put off of
    /// what lies there has to be carried out first.
    fn on_game_access(&mut self, _from: PAddr, _to: PAddr, _write: bool) {}
    /// What the GPU drew is about to be written to memory and its surfaces dropped (a state is saved): nothing may stay
    /// put off.
    fn on_settle(&mut self) {}
}

/// The check of a rule that votes [`Vote::Redundant`]. Such a rule goes by what it can compare and takes the rest to be
/// the same; nothing tells it when that was wrong. So now and then it has the image kept that it says the run would only
/// make again, carries the run out after all, and has the two compared.
///
/// Only for the switch `VerifyListRepeat` of a profiling build: the work is done twice, and reading back waits for the
/// GPU.
pub trait RuleVerify: Send {
    /// Whether to make a check this time.
    fn due(&mut self) -> bool;
    /// Keeps what the GPU has drawn in the range, as the console would hold it there. False if it cannot.
    fn keep(&mut self, start: PAddr, end: PAddr) -> bool;
    /// Whether what is there now is another image than what was kept.
    fn differs(&mut self, rule: &'static str, start: PAddr, end: PAddr) -> bool;
    /// For a rule that knows the picture is not quite the same: logs how far apart what is at `copy.source` now is from
    /// what was kept of it.
    fn apart(&mut self, rule: &'static str, copy: &DrawPixelCopy);
}

/// Frames between two lines in the log on what the rules left out.
const REPORT_FRAMES: u32 = 300;
/// One frame in this many has the calls of its draws timed.
const TIMED_EVERY: u32 = 64;

#[derive(Clone, Copy)]
enum Kind {
    Draws,
    Fills,
    Transfers,
}
/// Per [`Kind`].
type Counts = [u32; 3];

struct Entry {
    rule: Box<dyn WorkRule>,
    /// Left out since the last line in the log.
    left_out: Counts,
    /// Left out since [`WorkRules::take_statistics`].
    draws_taken: u64,
    /// What `on_draw` took in the frames that were timed, and how many calls that was.
    timed: Duration,
    timed_calls: u32,
}

/// The rules, asked one after the other.
///
/// The C++ has a flag that keeps an access of the game from reaching a rule that is being asked. Here `&mut self` does.
#[derive(Default)]
pub struct WorkRules {
    rules: Vec<Entry>,
    last_why: &'static str,
    /// Sent by the game, and left out by any rule, since the last line in the log.
    seen: Counts,
    left_out: Counts,
    frames: u32,
    frames_reported: u32,
    /// Whether the draws of this frame are timed.
    timed: bool,
    /// What reading the clock twice takes by itself, on some devices more than an idle rule.
    clock: Duration,
}
impl WorkRules {
    /// Rules vote in the order they are added.
    pub fn add(&mut self, rule: Box<dyn WorkRule>) {
        self.rules.push(Entry { rule, left_out: [0; 3], draws_taken: 0, timed: Duration::ZERO, timed_calls: 0 });
    }

    /// Every rule is asked, also once one has voted: each follows what the game does by what it is told here.
    fn leaves_out(&mut self, kind: Kind, mut ask: impl FnMut(&mut Entry) -> Vote) -> bool {
        let mut any = false;
        let mut done = false;
        self.last_why = "";
        for entry in &mut self.rules {
            let vote = ask(entry);
            if vote == Vote::Carry {
                continue;
            }
            done |= vote == Vote::Redundant;
            entry.left_out[kind as usize] += 1;
            if matches!(kind, Kind::Draws) {
                entry.draws_taken += 1;
            }
            if !any {
                any = true;
                self.last_why = entry.rule.why();
            }
        }
        if any {
            self.left_out[kind as usize] += 1;
            for entry in &mut self.rules {
                if done { entry.rule.on_done() } else { entry.rule.on_unseen() }
            }
        }
        self.seen[kind as usize] += 1;
        any
    }

    /// Whether to leave it out. Ask once about each piece of work, as it comes, also if it is carried out in any case.
    pub fn leaves_out_fill(&mut self, facts: &FillFacts<'_>) -> bool {
        checked_gpu_side!("WorkRules::leaves_out_fill");
        self.leaves_out(Kind::Fills, |entry| entry.rule.on_fill(facts))
    }
    /// The same for display transfers and texture copies.
    pub fn leaves_out_transfer(&mut self, facts: &TransferFacts<'_>) -> bool {
        checked_gpu_side!("WorkRules::leaves_out_transfer");
        self.leaves_out(Kind::Transfers, |entry| entry.rule.on_transfer(facts))
    }
    /// The game swapped the buffers of the top screen.
    pub fn end_frame(&mut self, facts: &FrameFacts<'_>) {
        checked_gpu_side!("WorkRules::end_frame");
        for entry in &mut self.rules {
            entry.rule.on_frame_end(facts);
        }
        self.frames = self.frames.wrapping_add(1);
        if !PROFILING {
            return;
        }
        self.timed = self.frames.is_multiple_of(TIMED_EVERY);
        if self.timed {
            self.clock = (0..8).map(|_| Instant::now().elapsed()).min().unwrap_or_default();
        }
        if self.frames.wrapping_sub(self.frames_reported) >= REPORT_FRAMES {
            let report = self.report();
            log::info!(target: "HW.GPU", "{report}");
        }
    }
    /// Before the game reads or writes memory that a surface covers, with the decoder waited for. Not from inside of a
    /// rule.
    pub fn game_access(&mut self, from: PAddr, to: PAddr, write: bool) {
        checked_gpu_side!("WorkRules::game_access");
        for entry in &mut self.rules {
            entry.rule.on_game_access(from, to, write);
        }
    }
    /// Before the surfaces of the GPU are written out and dropped.
    pub fn settle(&mut self) {
        for entry in &mut self.rules {
            entry.rule.on_settle();
        }
    }
    /// Why the last piece of work asked about is left out, by the first rule that voted for it. Empty if it is not.
    pub fn last_why(&self) -> &'static str {
        self.last_why
    }
    /// The draws each rule left out since this was last asked, as `"; 1.5 draws a vblank left out by 'name'"`.
    pub fn take_statistics(&mut self, vblanks: u32) -> String {
        let mut text = String::new();
        for entry in &mut self.rules {
            let draws = std::mem::take(&mut entry.draws_taken);
            if draws != 0 && vblanks != 0 {
                let per_vblank = draws as f64 / f64::from(vblanks);
                let _ = write!(text, "; {per_vblank:.1} draws a vblank left out by '{}'", entry.rule.name());
            }
        }
        text
    }

    /// What each rule left out and what asking it cost, per frame since the last report. Starts the counts over.
    fn report(&mut self) -> String {
        let frames = f64::from(self.frames.wrapping_sub(self.frames_reported));
        let per_frame = |counts: &mut Counts| std::mem::take(counts).map(|count| f64::from(count) / frames);
        let [draws, fills, transfers] = per_frame(&mut self.seen);
        let mut text =
            format!("Work rules, a frame: {draws:.0} draws, {fills:.1} fills, {transfers:.1} transfers and copies");
        let [draws, fills, transfers] = per_frame(&mut self.left_out);
        let _ = write!(text, ", of them left out {draws:.0}, {fills:.1}, {transfers:.1}");
        for entry in &mut self.rules {
            let [draws, fills, transfers] = per_frame(&mut entry.left_out);
            let name = entry.rule.name();
            let _ = write!(text, "; '{name}' {draws:.0} draws {fills:.1} fills {transfers:.1} transfers");
            let (timed, calls) = (std::mem::take(&mut entry.timed), std::mem::take(&mut entry.timed_calls));
            if calls != 0 {
                let _ = write!(text, " ({} ns a draw)", timed.as_nanos() / u128::from(calls));
            }
        }
        self.frames_reported = self.frames;
        text
    }
}
impl DrawJudge for WorkRules {
    fn leaves_out_draw(&mut self, facts: &mut dyn DrawFacts) -> bool {
        checked_gpu_side!("WorkRules::leaves_out_draw");
        let clock = self.timed.then_some(self.clock);
        let left_out = self.leaves_out(Kind::Draws, |entry| {
            let Some(clock) = clock else {
                return entry.rule.on_draw(facts);
            };
            let before = Instant::now();
            let vote = entry.rule.on_draw(facts);
            entry.timed += before.elapsed().saturating_sub(clock);
            entry.timed_calls += 1;
            vote
        });
        // The vertices of an immediate draw are with the rasterizer already.
        left_out && !facts.is_immediate()
    }
    fn other_work(&mut self) {
        for entry in &mut self.rules {
            entry.rule.on_other_work();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
