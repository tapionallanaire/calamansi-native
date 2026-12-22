// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-liveness`: tests of the chain with rules made up for them.

use super::*;
use cal3ds_pica::F24;
use cal3ds_pica::facts::{DrawTextureRows, UniformSet};
use cal3ds_pica::regs::{DisplayTransferConfig, FramebufferConfig, MemoryFillConfig, RegsInternal};
use cal3ds_pica::shader::FloatUniforms;
use parking_lot::Mutex;
use std::sync::Arc;

/// Facts that say what a test wants.
#[derive(Default)]
pub(crate) struct TestFacts {
    pub regs: RegsInternal,
    pub immediate: bool,
    pub overwrites_colour: bool,
    pub overwrites_depth: bool,
    pub overwrites_depth_values: bool,
    pub covers_viewport: bool,
    pub cover_is_costly: bool,
    pub spans_target: bool,
    pub texture_rows: Option<DrawTextureRows>,
    pub copy: Option<DrawPixelCopy>,
    pub state_hash: u64,
    pub output_hash: Option<u64>,
    /// All 0 if not given.
    pub uniforms: Option<FloatUniforms>,
    pub uniforms_read: UniformSet,
    /// Times `covers_viewport` was asked.
    pub cover_tests: u32,
}
impl DrawFacts for TestFacts {
    fn regs(&self) -> &RegsInternal {
        &self.regs
    }
    fn is_immediate(&self) -> bool {
        self.immediate
    }
    fn may_overwrite_colour(&mut self) -> bool {
        self.overwrites_colour
    }
    fn may_overwrite_depth(&mut self) -> bool {
        self.overwrites_depth
    }
    fn may_overwrite_depth_values(&mut self) -> bool {
        self.overwrites_depth_values
    }
    fn covers_viewport(&mut self) -> bool {
        self.cover_tests += 1;
        self.covers_viewport
    }
    fn covers_viewport_exactly(&mut self) -> bool {
        self.covers_viewport
    }
    fn cover_test_is_costly(&self) -> bool {
        self.cover_is_costly
    }
    fn viewport_spans_target(&mut self) -> bool {
        self.spans_target
    }
    fn texture_rows(&mut self) -> Option<DrawTextureRows> {
        self.texture_rows
    }
    fn copies_pixels(&mut self) -> Option<DrawPixelCopy> {
        self.copy
    }
    fn state_hash(&mut self, _: bool) -> u64 {
        self.state_hash
    }
    fn state_hash_but_light_vectors(&mut self) -> u64 {
        self.state_hash
    }
    fn for_state_registers(&self, _: bool, _: &mut dyn FnMut(u32, u32)) {}
    fn uniforms(&self) -> &FloatUniforms {
        static ZERO: FloatUniforms = [[F24::ZERO; 4]; 96];
        self.uniforms.as_ref().unwrap_or(&ZERO)
    }
    fn uniforms_read(&mut self) -> UniformSet {
        self.uniforms_read
    }
    fn uniforms_zero_sign(&mut self) -> UniformSet {
        [0; 2]
    }
    fn output_hash(&mut self) -> Option<u64> {
        self.output_hash
    }
}

type Told = Arc<Mutex<Vec<(&'static str, &'static str)>>>;
/// Votes the same each time and writes down what it is told.
struct Voter {
    name: &'static str,
    vote: Vote,
    told: Told,
}
impl Voter {
    fn tell(&self, what: &'static str) {
        self.told.lock().push((self.name, what));
    }
}
impl WorkRule for Voter {
    fn name(&self) -> &'static str {
        self.name
    }
    fn why(&self) -> &'static str {
        self.name
    }
    fn on_draw(&mut self, _: &mut dyn DrawFacts) -> Vote {
        self.tell("draw");
        self.vote
    }
    fn on_transfer(&mut self, _: &TransferFacts<'_>) -> Vote {
        self.tell("transfer");
        self.vote
    }
    fn on_done(&mut self) {
        self.tell("done");
    }
    fn on_unseen(&mut self) {
        self.tell("unseen");
    }
    fn on_other_work(&mut self) {
        self.tell("other");
    }
    fn on_frame_end(&mut self, _: &FrameFacts<'_>) {
        self.tell("end");
    }
    fn on_game_access(&mut self, _: PAddr, _: PAddr, write: bool) {
        self.tell(if write { "write" } else { "read" });
    }
    fn on_settle(&mut self) {
        self.tell("settle");
    }
}
fn rules(votes: &[(&'static str, Vote)]) -> (WorkRules, Told) {
    let told = Told::default();
    let mut rules = WorkRules::default();
    for &(name, vote) in votes {
        rules.add(Box::new(Voter { name, vote, told: told.clone() }));
    }
    (rules, told)
}
fn end_frame(rules: &mut WorkRules) {
    rules.end_frame(&FrameFacts { top_screen: &FramebufferConfig::default(), second_eye_rules: true });
}

#[test]
fn all_are_asked_and_redundant_beats_unseen() {
    let (mut chain, told) = rules(&[("a", Vote::Carry), ("b", Vote::Unseen), ("c", Vote::Redundant)]);
    assert!(chain.leaves_out_draw(&mut TestFacts::default()));
    // So the one that voted unseen does not take the target to be stale.
    let expected = [("a", "draw"), ("b", "draw"), ("c", "draw"), ("a", "done"), ("b", "done"), ("c", "done")];
    assert_eq!(std::mem::take(&mut *told.lock()), expected);
    assert_eq!(chain.last_why(), "b", "the first that voted for it");

    let (mut chain, told) = rules(&[("a", Vote::Unseen), ("b", Vote::Carry)]);
    assert!(chain.leaves_out_draw(&mut TestFacts::default()));
    assert_eq!(told.lock()[2..], [("a", "unseen"), ("b", "unseen")]);

    let (mut chain, told) = rules(&[("a", Vote::Carry), ("b", Vote::Carry)]);
    assert!(!chain.leaves_out_draw(&mut TestFacts::default()));
    assert_eq!((told.lock().len(), chain.last_why()), (2, ""));
}

#[test]
fn an_immediate_draw_is_never_left_out() {
    let (mut chain, told) = rules(&[("a", Vote::Redundant)]);
    assert!(!chain.leaves_out_draw(&mut TestFacts { immediate: true, ..Default::default() }));
    assert_eq!(*told.lock(), [("a", "draw"), ("a", "done")]);
}

#[test]
fn everything_else_reaches_every_rule() {
    let (mut chain, told) = rules(&[("a", Vote::Carry), ("b", Vote::Unseen)]);
    let zero = PAddr(0);
    let config = DisplayTransferConfig::default();
    assert!(chain.leaves_out_transfer(&TransferFacts {
        source: zero,
        source_end: zero,
        dest: zero,
        dest_end: zero,
        config: &config
    }));
    // Without an answer of its own a rule carries a fill out.
    assert!(!chain.leaves_out_fill(&FillFacts { start: zero, end: zero, config: &MemoryFillConfig::default() }));
    chain.other_work();
    chain.game_access(zero, PAddr(4), true);
    chain.settle();
    end_frame(&mut chain);
    let told = told.lock();
    let to_b: Vec<_> = told.iter().filter(|(name, _)| *name == "b").map(|(_, what)| *what).collect();
    assert_eq!(to_b, ["transfer", "unseen", "other", "write", "settle", "end"]);
    assert_eq!(told.len(), 12);
}

#[test]
fn statistics_and_report() {
    let (mut chain, _) = rules(&[("eye", Vote::Unseen), ("idle", Vote::Carry), ("twin", Vote::Redundant)]);
    chain.timed = true;
    for _ in 0..3 {
        chain.leaves_out_draw(&mut TestFacts::default());
    }
    assert_eq!(chain.rules[1].timed_calls, 3);
    chain.timed = false;
    chain.leaves_out_fill(&FillFacts { start: PAddr(0), end: PAddr(0), config: &MemoryFillConfig::default() });
    chain.rules[1].timed = Duration::from_nanos(300);
    chain.frames = 2;
    let report = chain.report();
    assert!(
        report.starts_with(
            "Work rules, a frame: 2 draws, 0.5 fills, 0.0 transfers and copies, of them left out 2, 0.0, 0.0; 'eye' 2 \
             draws 0.0 fills 0.0 transfers ("
        ),
        "{report}"
    );
    assert!(report.contains("'idle' 0 draws 0.0 fills 0.0 transfers (100 ns a draw)"), "{report}");
    chain.frames = 3;
    assert!(chain.report().ends_with(
        "left out 0, 0.0, 0.0; 'eye' 0 draws 0.0 fills 0.0 transfers; 'idle' 0 draws 0.0 \
                                      fills 0.0 transfers; 'twin' 0 draws 0.0 fills 0.0 transfers"
    ));

    let expected = "; 1.5 draws a vblank left out by 'eye'; 1.5 draws a vblank left out by 'twin'";
    assert_eq!(chain.take_statistics(2), expected);
    assert_eq!(chain.take_statistics(2), "");
}

#[test]
fn only_a_profiling_build_times_and_reports() {
    let (mut chain, _) = rules(&[("a", Vote::Carry)]);
    for frame in 1..=600 {
        end_frame(&mut chain);
        assert_eq!(chain.timed, PROFILING && frame % 64 == 0);
    }
    assert_eq!(chain.frames_reported, if PROFILING { 600 } else { 0 });
}
