// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-work-rules`: the cases of `work_rules.cpp`, and more of what a game would show.

use super::*;
use crate::draw_record::{
    DrawRecord, EyeBuffers, MAX_SAME_SHIFT, ShownBuffers, differing_registers, keep_state_registers,
};
use crate::work_rules::WorkRules;
use cal3ds_pica::F24;
use cal3ds_pica::facts::{
    DrawFacts, DrawJudge, DrawTextureRows, FillFacts, FrameFacts, TransferFacts, UniformSet, Vote,
};
use cal3ds_pica::regs::{DisplayTransferConfig, FramebufferConfig, MemoryFillConfig, RegsInternal};
use cal3ds_pica::shader::FloatUniforms;
use parking_lot::Mutex;
use std::sync::Arc;

mod oracle;

/// Facts that say what a test wants.
#[derive(Clone)]
struct Facts {
    regs: RegsInternal,
    immediate: bool,
    may_colour: bool,
    may_depth: bool,
    covers: bool,
    exact: bool,
    costly: bool,
    state_hash: u64,
    clear_hash: u64,
    hash_but_lights: u64,
    output_hash: Option<u64>,
    uniforms: [[f32; 4]; 96],
    uniforms_read: UniformSet,
    zero_sign: UniformSet,
    copy: Option<DrawPixelCopy>,
    rows: [Option<(f32, f32)>; 3],
}
impl Facts {
    /// A draw of a few triangles to a target of 240x400 pixels.
    fn to(target: u32) -> Box<Self> {
        let mut facts = Box::new(Self {
            regs: RegsInternal::default(),
            immediate: false,
            may_colour: false,
            may_depth: false,
            covers: false,
            exact: false,
            costly: false,
            state_hash: 1,
            clear_hash: 1,
            hash_but_lights: 1,
            output_hash: None,
            uniforms: [[0.0; 4]; 96],
            uniforms_read: [1, 0],
            zero_sign: [0; 2],
            copy: None,
            rows: [None; 3],
        });
        facts.uniforms[0] = [1.0, 0.0, 0.0, 1.0];
        let words = facts.regs.words_mut();
        words[0x41] = 0x45_E000; // float24 of 120
        words[0x43] = 0x46_9000; // 200
        words[0x11D] = target / 8;
        words[0x11E] = 240 | 399 << 12;
        words[0x1C6] = 1;
        words[0x228] = 12;
        facts
    }
    fn hashed(target: u32, hash: u64) -> Box<Self> {
        let mut facts = Self::to(target);
        (facts.state_hash, facts.clear_hash, facts.hash_but_lights) = (hash, hash, hash);
        facts
    }
    fn clear(target: u32, hash: u64) -> Box<Self> {
        let mut facts = Self::hashed(target, hash);
        facts.regs.pipeline.set_num_vertices(4);
        (facts.may_colour, facts.may_depth, facts.covers, facts.exact) = (true, true, true, true);
        facts
    }
    fn quad_of(&mut self, texture: u32) {
        self.regs.pipeline.set_num_vertices(4);
        self.regs.texturing.main_config_mut().set_texture0_enable(true);
        self.regs.texturing.texture0_mut().set_address(texture / 8);
        let size = &mut self.regs.words_mut()[0x82];
        *size = 512 | 240 << 16;
    }
}
impl DrawFacts for Facts {
    fn regs(&self) -> &RegsInternal {
        &self.regs
    }
    fn is_immediate(&self) -> bool {
        self.immediate
    }
    fn may_overwrite_colour(&mut self) -> bool {
        self.may_colour
    }
    fn may_overwrite_depth(&mut self) -> bool {
        self.may_depth
    }
    fn may_overwrite_depth_values(&mut self) -> bool {
        self.may_depth
    }
    fn covers_viewport(&mut self) -> bool {
        self.covers
    }
    fn covers_viewport_exactly(&mut self) -> bool {
        self.exact
    }
    fn cover_test_is_costly(&self) -> bool {
        self.costly
    }
    fn viewport_spans_target(&mut self) -> bool {
        true
    }
    fn texture_rows(&mut self) -> Option<DrawTextureRows> {
        Some(DrawTextureRows { units: self.rows, span: None })
    }
    fn copies_pixels(&mut self) -> Option<DrawPixelCopy> {
        self.copy
    }
    fn state_hash(&mut self, as_clear: bool) -> u64 {
        if as_clear { self.clear_hash } else { self.state_hash }
    }
    fn state_hash_but_light_vectors(&mut self) -> u64 {
        self.hash_but_lights
    }
    fn for_state_registers(&self, _: bool, range: &mut dyn FnMut(u32, u32)) {
        range(0x40, 0x42);
        if self.regs.words()[0x80] & 1 != 0 {
            range(0x81, 0x83);
        }
        range(0x100, 0x104);
    }
    fn uniforms(&self) -> &FloatUniforms {
        bytemuck::cast_ref::<[[f32; 4]; 96], [[F24; 4]; 96]>(&self.uniforms)
    }
    fn uniforms_read(&mut self) -> UniformSet {
        self.uniforms_read
    }
    fn uniforms_zero_sign(&mut self) -> UniformSet {
        self.zero_sign
    }
    fn output_hash(&mut self) -> Option<u64> {
        self.output_hash
    }
}

fn copy_of(source: u32, dest: u32, row_bytes: u32, stride_bytes: u32, rows: u32) -> DrawPixelCopy {
    DrawPixelCopy { source: PAddr(source), dest: PAddr(dest), row_bytes, stride_bytes, rows }
}

#[derive(Default)]
struct Asked {
    due: bool,
    differs: bool,
    kept: Vec<(PAddr, PAddr)>,
    compared: u32,
    apart: Vec<PAddr>,
}
#[derive(Clone, Default)]
struct Check(Arc<Mutex<Asked>>);
impl Check {
    fn boxed(&self) -> Verify {
        Some(Box::new(self.clone()))
    }
    fn answer(&self, due: bool, differs: bool) {
        let mut asked = self.0.lock();
        (asked.due, asked.differs) = (due, differs);
    }
    /// Images kept and compared.
    fn counts(&self) -> (usize, u32) {
        let asked = self.0.lock();
        (asked.kept.len(), asked.compared)
    }
}
impl RuleVerify for Check {
    fn due(&mut self) -> bool {
        self.0.lock().due
    }
    fn keep(&mut self, start: PAddr, end: PAddr) -> bool {
        self.0.lock().kept.push((start, end));
        true
    }
    fn differs(&mut self, _: &'static str, _: PAddr, _: PAddr) -> bool {
        let mut asked = self.0.lock();
        asked.compared += 1;
        asked.differs
    }
    fn apart(&mut self, _: &'static str, copy: &DrawPixelCopy) {
        self.0.lock().apart.push(copy.source);
    }
}

const LEFT: u32 = 0x1820_0000;
const RIGHT: u32 = 0x1830_0000;
const SIZE: u32 = 240 * 400 * 4;

fn draw(rule: &mut dyn WorkRule, mut facts: Box<Facts>) -> bool {
    rule.on_draw(&mut *facts) == Vote::Redundant
}
fn with_transfer<R>(size: u32, source: u32, dest: u32, tell: impl FnOnce(&TransferFacts<'_>) -> R) -> R {
    let [source, source_end, dest, dest_end] = [source, source + size, dest, dest + size].map(PAddr);
    tell(&TransferFacts { source, source_end, dest, dest_end, config: &DisplayTransferConfig::default() })
}
fn transfer(rule: &mut dyn WorkRule, source: u32, dest: u32) {
    assert_eq!(with_transfer(SIZE, source, dest, |facts| rule.on_transfer(facts)), Vote::Carry);
}
fn screen() -> FramebufferConfig {
    let mut screen = FramebufferConfig::default();
    screen.set_address_left1(PAddr(LEFT));
    screen.set_address_left2(PAddr(LEFT));
    screen.set_address_right1(PAddr(RIGHT));
    screen.set_address_right2(PAddr(RIGHT));
    screen
}
fn end_frame(rule: &mut dyn WorkRule, allowed: bool) {
    rule.on_frame_end(&FrameFacts { top_screen: &screen(), second_eye_rules: allowed });
}

#[test]
fn right_eye_that_repeats_the_left() {
    const TARGET: u32 = 0x180B_B880;
    fn frame(rule: &mut dyn WorkRule, allowed: bool, shift: f32) -> u32 {
        assert!(!draw(rule, Facts::clear(TARGET, 100)));
        assert!(!draw(rule, Facts::hashed(TARGET, 200)));
        transfer(rule, TARGET, LEFT);
        let mut shifted = Facts::hashed(TARGET, 200);
        shifted.uniforms[0][0] += shift;
        let left_out = [Facts::clear(TARGET, 100), shifted].map(|facts| u32::from(draw(rule, facts)));
        transfer(rule, TARGET, RIGHT);
        end_frame(rule, allowed);
        left_out.iter().sum()
    }
    let check = Check::default();
    let mut rule = repeated_eye(check.boxed());
    let rule = &mut *rule;
    end_frame(rule, true);
    for _ in 0..4 {
        assert_eq!(frame(rule, true, 0.0), 0, "learning");
    }
    assert_eq!(frame(rule, true, 0.0), 2);
    assert_eq!(frame(rule, true, 1e-7), 2, "too little to show");

    // A check that finds the same image draws the second run once.
    check.answer(true, false);
    assert_eq!(frame(rule, true, 0.0), 0);
    assert_eq!(check.counts(), (1, 1));
    check.answer(false, false);
    assert_eq!(frame(rule, true, 0.0), 2);

    // One that finds another image holds the rule back for 1800 frames.
    check.answer(true, true);
    assert_eq!(frame(rule, true, 0.0), 0);
    assert_eq!(check.0.lock().compared, 2);
    check.answer(false, false);
    for _ in 0..1799 {
        assert_eq!(frame(rule, true, 0.0), 0);
    }
    assert_eq!(frame(rule, true, 0.0), 2);

    let mut gated = repeated_eye(None);
    end_frame(&mut *gated, false);
    for _ in 0..6 {
        assert_eq!(frame(&mut *gated, false, 0.0), 0);
    }
}

#[test]
fn right_eye_whose_run_begins_with_fills() {
    const BUFFER: u32 = 0x1808_CA00;
    const OTHER: u32 = 0x1710_CA00;
    fn fill(rule: &mut dyn WorkRule) -> bool {
        let mut config = MemoryFillConfig::default();
        config.set_value_32bit(0xFF00_0000);
        config.set_control(0x200);
        let facts = FillFacts { start: PAddr(BUFFER), end: PAddr(BUFFER + SIZE), config: &config };
        rule.on_fill(&facts) == Vote::Redundant
    }
    fn frame(rule: &mut dyn WorkRule, blends: Option<bool>) -> u32 {
        let mut left_out = 0;
        for eye in [LEFT, RIGHT] {
            left_out += u32::from(fill(rule));
            left_out += u32::from(draw(rule, Facts::hashed(BUFFER, 300)));
            if let Some(blends) = blends {
                let mut other = Facts::hashed(OTHER, 301);
                other.regs.framebuffer.output_merger_mut().set_alphablend_enable(blends);
                left_out += u32::from(draw(rule, other));
            }
            assert!(eye == RIGHT || left_out == 0);
            transfer(rule, BUFFER, eye);
        }
        end_frame(rule, true);
        left_out
    }
    let check = Check::default();
    let mut rule = repeated_run(check.boxed());
    let rule = &mut *rule;
    end_frame(rule, true);
    // The first finds the runs alike by their hash, and four put them on record.
    for _ in 0..5 {
        assert_eq!(frame(rule, None), 0);
    }
    assert_eq!(frame(rule, None), 2);

    check.answer(true, true);
    assert_eq!(frame(rule, None), 0);
    assert_eq!(check.counts(), (1, 1));
    check.answer(false, false);
    for _ in 0..6 {
        assert_eq!(frame(rule, None), 0);
    }

    // Metal Gear Solid 3D, 1808CA00: a run that blends into a buffer nobody cleared takes what the first run left there
    // into the second. One that only overwrites it does not.
    for (blends, expected) in [(true, 0), (false, 3)] {
        let mut rule = repeated_run(None);
        end_frame(&mut *rule, true);
        let last = (0..8).map(|_| frame(&mut *rule, Some(blends))).last();
        assert_eq!(last, Some(expected), "blends: {blends}");
    }
}

/// Draws `run` for each eye, the second time as `again` changes it. Draws of the second run left out.
fn eyes_frame(rule: &mut dyn WorkRule, run: &[Box<Facts>], again: impl Fn(&mut Facts)) -> usize {
    let target = run[0].regs.framebuffer.framebuffer().color_buffer_physical_address().0;
    assert!(run.iter().all(|facts| !draw(rule, facts.clone())));
    transfer(rule, target, LEFT);
    let left_out = run.iter().enumerate().filter(|(place, facts)| {
        let mut facts = (*facts).clone();
        if *place == 0 {
            again(&mut facts);
        }
        draw(rule, facts)
    });
    let left_out = left_out.count();
    transfer(rule, target, RIGHT);
    end_frame(rule, true);
    left_out
}
/// The first frame in which all of the run is left out.
fn frames_to_learn(rule: &mut dyn WorkRule, run: &[Box<Facts>], again: impl Fn(&mut Facts)) -> Option<u32> {
    (0..40).find(|_| eyes_frame(rule, run, &again) == run.len())
}

#[test]
fn a_clear_that_differs_only_in_its_shader() {
    // The Legend of Zelda: A Link Between Worlds, indoors.
    let run = |lit: bool| {
        let mut clear = Facts::clear(SCENE, 1);
        clear.output_hash = Some(9);
        clear.regs.lighting.set_disable(!lit);
        [clear, Facts::hashed(SCENE, 2)]
    };
    let learns = |lit: bool, again: fn(&mut Facts)| {
        let mut rule = repeated_eye(None);
        end_frame(&mut *rule, true);
        frames_to_learn(&mut *rule, &run(lit), again)
    };
    assert_eq!(learns(false, |clear| clear.state_hash = 5), Some(4));
    assert_eq!(learns(true, |clear| clear.state_hash = 5), None, "lit");
    assert_eq!(learns(false, |clear| (clear.state_hash, clear.output_hash) = (5, Some(8))), None, "puts out other");
    assert_eq!(learns(false, |clear| (clear.state_hash, clear.clear_hash) = (5, 6)), None, "other fragments");
}

#[test]
fn a_backdrop_is_a_clear() {
    // Mario Kart 7, which draws the bottom screen into the same buffer, so that nothing but the sky tells where a run
    // begins. Whether that covers the viewport is asked in one frame of sixteen, and then believed for eight.
    let mut sky = Facts::hashed(SCENE, 1);
    (sky.may_colour, sky.may_depth, sky.costly, sky.covers) = (true, true, true, true);
    let run = [sky, Facts::hashed(SCENE, 2)];
    let mut open = run.clone();
    open[0].covers = false;
    let mut bottom = Facts::hashed(SCENE, 3);
    bottom.regs.words_mut()[0x43] += 1;
    let mut rule = repeated_eye(None);
    end_frame(&mut *rule, true);
    let mut frame = |run: &[Box<Facts>]| {
        assert!(!draw(&mut *rule, bottom.clone()));
        eyes_frame(&mut *rule, run, |_| ())
    };
    assert_eq!((1..16).map(|_| frame(&open)).sum::<usize>(), 0);
    // It is seen in frame 16, and has to be so until frame 24 comes.
    let left_out: Vec<_> = (16..26).map(|number| frame(if number < 20 { &run } else { &open })).collect();
    assert_eq!(left_out, [0, 0, 0, 0, 2, 2, 2, 2, 0, 0]);
}

#[test]
fn eyes_without_a_clear() {
    // Captain Toad. The first frame shows that the target is drawn twice.
    let run = [Facts::hashed(SCENE, 1), Facts::hashed(SCENE, 2)];
    for (away, expected) in [(126, 4), (127, 5)] {
        let mut rule = repeated_eye(None);
        end_frame(&mut *rule, true);
        assert_eq!(frames_to_learn(&mut *rule, &run, |_| ()), Some(5));
        // At the 128th frame after the last with that it has to be shown again.
        (0..away).for_each(|_| end_frame(&mut *rule, true));
        assert_eq!(frames_to_learn(&mut *rule, &run, |_| ()), Some(expected));
    }
}

#[test]
fn a_run_from_a_fill_is_forgotten() {
    const FILLED: u32 = 0x1808_CA00;
    // `buffers`: how many others it draws to. `written`: what a copy writes to before the second run.
    let frame = |rule: &mut dyn WorkRule, buffers: u32, written: Option<u32>| {
        let mut left_out = 0;
        for eye in [LEFT, RIGHT] {
            let mut config = MemoryFillConfig::default();
            config.set_control(0x200);
            let fill = FillFacts { start: PAddr(FILLED), end: PAddr(FILLED + SIZE), config: &config };
            left_out += u32::from(rule.on_fill(&fill) == Vote::Redundant);
            for n in 0..=buffers {
                left_out += u32::from(draw(rule, Facts::hashed(FILLED + n * 0x10_0000, n.into())));
            }
            transfer(rule, FILLED, eye);
            if let (Some(written), LEFT) = (written, eye) {
                transfer(rule, 0x1700_0000, written);
            }
        }
        end_frame(rule, true);
        left_out
    };
    let learns =
        |rule: &mut dyn WorkRule, buffers, written| (0..20).find(|_| frame(rule, buffers, written) == buffers + 2);
    let new = || {
        let mut rule = repeated_run(None);
        end_frame(&mut *rule, true);
        rule
    };
    for (away, expected) in [(127, 4), (128, 5)] {
        let mut rule = new();
        assert_eq!(learns(&mut *rule, 0, None), Some(5));
        (0..away).for_each(|_| end_frame(&mut *rule, true));
        assert_eq!(learns(&mut *rule, 0, None), Some(expected), "away for {away} frames");
    }
    // Something written between the runs is all right as long as neither goes by it, which is known of 24 buffers.
    const ELSEWHERE: u32 = 0x1500_0000;
    assert_eq!(learns(&mut *new(), 1, Some(ELSEWHERE)), Some(5));
    assert_eq!(learns(&mut *new(), 1, Some(FILLED + 0x10_0000)), None);
    assert_eq!(learns(&mut *new(), 23, Some(ELSEWHERE)), Some(5));
    assert_eq!(learns(&mut *new(), 24, Some(ELSEWHERE)), None);
}

#[derive(Debug, Default, PartialEq)]
struct TwinFrame {
    second: u32,
    copy: bool,
    blending: bool,
}
const SCENE: u32 = 0x180D_4800;
const KEEP: u32 = 0x1807_0800;
const COPY: DrawPixelCopy =
    DrawPixelCopy { source: PAddr(SCENE), dest: PAddr(KEEP), row_bytes: 7680, stride_bytes: 8192, rows: 50 };
/// `between` comes after the second draw of the second pass.
fn twin_frame(rule: &mut dyn WorkRule, between: impl FnOnce(&mut dyn WorkRule)) -> TwinFrame {
    twin_frame_with(rule, KEEP, COPY, between)
}
fn twin_frame_with(
    rule: &mut dyn WorkRule,
    keep: u32,
    copy: DrawPixelCopy,
    between: impl FnOnce(&mut dyn WorkRule),
) -> TwinFrame {
    let mut found = TwinFrame::default();
    for i in 0..4 {
        assert!(!draw(rule, Facts::hashed(SCENE, 500 + i)));
    }
    let mut quad = Facts::hashed(keep, 900);
    quad.quad_of(SCENE);
    quad.copy = Some(copy);
    quad.rows[0] = Some((1.0 / 512.0, 112.0 / 512.0));
    found.copy = draw(rule, quad);
    let mut between = Some(between);
    for i in 0..4 {
        let mut twin = Facts::hashed(SCENE, 500 + i);
        twin.uniforms[0][0] += 0.005;
        found.second += u32::from(draw(rule, twin));
        if i == 1 {
            between.take().unwrap()(rule);
        }
    }
    let mut blend = Facts::hashed(SCENE, 901);
    blend.quad_of(keep);
    blend.regs.framebuffer.output_merger_mut().set_alphablend_enable(true);
    blend.regs.words_mut()[0x101] = 0x0076_0000;
    found.blending = draw(rule, blend);
    transfer(rule, SCENE, LEFT);
    end_frame(rule, true);
    found
}
const NOTHING: TwinFrame = TwinFrame { second: 0, copy: false, blending: false };
const ALL: TwinFrame = TwinFrame { second: 4, copy: true, blending: true };

type Copies = Arc<Mutex<Vec<DrawPixelCopy>>>;
/// A rule that has seen enough frames.
fn taught_twin_rule(check: &Check) -> (Box<dyn WorkRule>, Copies) {
    let copies = Copies::default();
    let to = copies.clone();
    let mut rule = twin_pass_with_copy(Box::new(move |copy| to.lock().push(*copy)), check.boxed());
    // The first shows the pattern, and four that every draw has its twin.
    for _ in 0..5 {
        assert_eq!(twin_frame(&mut *rule, |_| ()), NOTHING);
    }
    (rule, copies)
}

#[test]
fn scene_drawn_twice() {
    let check = Check::default();
    let (mut rule, copies) = taught_twin_rule(&check);
    assert_eq!(twin_frame(&mut *rule, |_| ()), ALL);
    assert!(copies.lock().is_empty(), "nobody reads the copy");

    // To be measured both passes are drawn, and the first image is kept before the second.
    check.answer(true, false);
    assert_eq!(twin_frame(&mut *rule, |_| ()), NOTHING);
    let asked = check.0.lock();
    assert_eq!(asked.kept, [(COPY.source, COPY.source.offset(49 * 8192 + 7680))]);
    assert_eq!(asked.apart, [COPY.source]);
}

#[test]
fn a_copy_put_off_is_made_before_anyone_can_tell() {
    let check = Check::default();
    let (mut rule, copies) = taught_twin_rule(&check);
    // The game reads rows 3 and 4 of 50: all are copied at once, and the two at their place from then on.
    let from = COPY.dest.offset(3 * 8192 + 100);
    let found = twin_frame(&mut *rule, |rule| rule.on_game_access(from, from.offset(8192), false));
    assert_eq!(found, ALL);
    assert_eq!(std::mem::take(&mut *copies.lock()), [COPY]);
    assert_eq!(twin_frame(&mut *rule, |_| ()), ALL);
    let rows = |first: u32, rows| DrawPixelCopy {
        source: COPY.source.offset(first * 8192),
        dest: COPY.dest.offset(first * 8192),
        rows,
        ..COPY
    };
    assert_eq!(std::mem::take(&mut *copies.lock()), [rows(3, 2)]);
    // A read of what lies between two rows is none.
    let gap = COPY.dest.offset(7 * 8192 + 7680);
    twin_frame(&mut *rule, |rule| rule.on_game_access(gap, gap.offset(512), true));
    assert_eq!(std::mem::take(&mut *copies.lock()), [rows(3, 2)]);

    // A draw that is no twin: it finds the copy made, and the blending is drawn.
    let found = twin_frame(&mut *rule, |rule| assert!(!draw(rule, Facts::hashed(SCENE, 77))));
    assert_eq!(found, TwinFrame { second: 2, copy: true, blending: false });
    assert_eq!(std::mem::take(&mut *copies.lock()), [rows(3, 2), rows(0, 3), rows(5, 45)]);
}

#[test]
fn a_texture_larger_than_its_image() {
    // Monster Hunter 4 gives the scene's buffer as 512 rows where it has 400, and the kept image lies in the other 112.
    const BEHIND: u32 = SCENE + SIZE;
    let scaled = |rows: Option<(f32, f32)>, vertices| {
        let mut glow = Facts::hashed(0x1700_0000, 7);
        glow.quad_of(SCENE);
        glow.regs.pipeline.set_num_vertices(vertices);
        glow.rows[0] = rows;
        let copies = Copies::default();
        let to = copies.clone();
        let mut rule = twin_pass_with_copy(Box::new(move |copy| to.lock().push(*copy)), None);
        let copy = DrawPixelCopy { dest: PAddr(BEHIND), stride_bytes: 7680, ..COPY };
        for _ in 0..6 {
            twin_frame_with(&mut *rule, BEHIND, copy, |_| ());
            draw(&mut *rule, glow.clone());
        }
        let copies = copies.lock();
        copies.iter().map(|copy| copy.rows).sum::<u32>()
    };
    // Rows of tiles read of the kept image. A target of 400 rows takes the texture from row 112 to 512.
    let line = |from: f32| Some(((512.0 - from) / 512.0 / 400.0, from / 512.0));
    assert_eq!(scaled(line(112.0), 4), 0);
    assert_eq!(scaled(line(111.9), 4), 1);
    assert_eq!(scaled(line(80.0), 4), 4);
    assert_eq!(scaled(line(0.0), 4), 14);
    assert_eq!(scaled(None, 4), 14);
    assert_eq!(scaled(line(112.0), 12), 14, "too many vertices to know");
}

#[test]
fn without_a_copier_the_copy_stays() {
    let mut rule = twin_pass(None);
    for _ in 0..5 {
        assert_eq!(twin_frame(&mut *rule, |_| ()), NOTHING);
    }
    assert_eq!(twin_frame(&mut *rule, |_| ()), TwinFrame { copy: false, ..ALL });
}

/// Leaves out what is copied to `COPIED`, while it is told to.
struct CopyVoter(Arc<Mutex<bool>>);
const COPIED: u32 = 0x181D_ED00;
impl WorkRule for CopyVoter {
    fn name(&self) -> &'static str {
        "copy voter"
    }
    fn why(&self) -> &'static str {
        "unseen copy"
    }
    fn on_draw(&mut self, _: &mut dyn DrawFacts) -> Vote {
        Vote::Carry
    }
    fn on_transfer(&mut self, facts: &TransferFacts<'_>) -> Vote {
        if *self.0.lock() && facts.dest == PAddr(COPIED) { Vote::Unseen } else { Vote::Carry }
    }
}
#[test]
fn an_unseen_copy_within_the_second_run_does_not_count() {
    const TARGET: u32 = 0x180F_8000;
    for voter_first in [true, false] {
        let unseen = Arc::new(Mutex::new(true));
        let mut rules = WorkRules::default();
        let mut both: [Box<dyn WorkRule>; 2] = [Box::new(CopyVoter(unseen.clone())), repeated_eye(None)];
        if !voter_first {
            both.reverse();
        }
        both.into_iter().for_each(|rule| rules.add(rule));
        let end = |rules: &mut WorkRules| {
            rules.end_frame(&FrameFacts { top_screen: &screen(), second_eye_rules: true });
        };
        end(&mut rules);
        let mut frame = || {
            let mut left_out = 0;
            for eye in [LEFT, RIGHT] {
                for (place, mut facts) in
                    [Facts::clear(TARGET, 100), Facts::hashed(TARGET, 200), Facts::hashed(TARGET, 300)]
                        .into_iter()
                        .enumerate()
                {
                    if eye == RIGHT && place == 2 {
                        let copy =
                            with_transfer(0x2_0000, TARGET + 0xAF80, COPIED, |facts| rules.leaves_out_transfer(facts));
                        assert_eq!(copy, *unseen.lock());
                    }
                    left_out += u32::from(rules.leaves_out_draw(&mut *facts));
                }
                assert!(!with_transfer(SIZE, TARGET, eye, |facts| rules.leaves_out_transfer(facts)));
            }
            end(&mut rules);
            left_out
        };
        for _ in 0..4 {
            assert_eq!(frame(), 0);
        }
        assert_eq!(frame(), 3);
        // Once the copy is made, the draw after it is drawn, and nothing is left out in the frames that follow.
        *unseen.lock() = false;
        assert_eq!((frame(), frame()), (2, 0));
    }
}

#[test]
fn uniforms_that_differ() {
    let mut facts = Facts::to(SCENE);
    facts.uniforms_read = [0b11111, 1 << 31];
    facts.uniforms[2] = [0.0, 2.0, 4.0, 0.0];
    let record = DrawRecord::of(&mut *facts);
    assert!(record.is_other_eye_of(&record.clone()));
    let compare = |facts: &mut Facts| record.compare_uniforms(facts, 96, f32::INFINITY);
    assert_eq!(compare(&mut facts).differing, 0);

    // One that the shader does not read.
    facts.uniforms[9][1] = 5.0;
    assert_eq!(compare(&mut facts).differing, 0);
    // A zero with the other sign counts only for a shader that takes a reciprocal of it.
    facts.uniforms[1][0] = -0.0;
    assert_eq!(compare(&mut facts).differing, 0);
    facts.zero_sign = [0b10, 0];
    assert_eq!((compare(&mut facts).differing, compare(&mut facts).first), (1, 1));
    facts.zero_sign = [0; 2];

    // The share is of the largest value within three registers, here the 4 of register 2.
    facts.uniforms[4][3] = 1.0;
    let found = compare(&mut facts);
    assert_eq!((found.differing, found.largest_shift, found.first), (1, 0.25, 4));
    assert_eq!((found.was, found.is), ([0.0; 4], [0.0, 0.0, 0.0, 1.0]));
    // Nothing is around the last one: a value next to nothing is a large shift.
    facts.uniforms[95][0] = 1e-4;
    assert_eq!(compare(&mut facts).largest_shift, 1.0);
    for part in 0..4 {
        let kept = std::mem::replace(&mut facts.uniforms[4][part], f32::NAN);
        assert_eq!(compare(&mut facts).largest_shift, f32::INFINITY, "part {part}");
        let record = DrawRecord::of(&mut *facts);
        facts.uniforms[4][part] = kept;
        assert_eq!(record.compare_uniforms(&mut *facts, 96, 1.0).largest_shift, f32::INFINITY, "was, part {part}");
    }
    facts.uniforms[4][3] = f32::NAN;
    assert_eq!(record.compare_uniforms(&mut *facts, 0, 1.0).differing, 1, "gives up");
    assert!(record.visible_difference(&mut *facts).is_some());

    let mut facts = Facts::to(SCENE);
    facts.output_hash = Some(3);
    let record = DrawRecord::of(&mut *facts);
    facts.uniforms[0][0] = 1.0 + 10.0 * MAX_SAME_SHIFT;
    assert!(record.visible_difference(&mut *facts).is_none(), "puts out the same");
    facts.output_hash = Some(4);
    assert!(record.visible_difference(&mut *facts).is_some());
}

#[test]
fn the_rows_around_a_uniform_are_three_each_way() {
    let mut facts = Facts::to(SCENE);
    facts.uniforms_read = [u64::MAX; 2];
    facts.uniforms[20][1] = 4.0;
    let record = DrawRecord::of(&mut *facts);
    for (register, shift) in [(16, 1e4), (17, 0.25), (23, 0.25), (24, 1e4)] {
        facts.uniforms[register][0] = 1.0;
        let found = record.compare_uniforms(&mut *facts, 96, f32::INFINITY).largest_shift;
        assert!((found / shift - 1.0).abs() < 1e-6, "register {register}: {found}");
        facts.uniforms[register][0] = 0.0;
    }
}

/// One frame of a run that is a fill and `draws` draws, for each eye. The last draw of the second is another if `breaks`.
fn filled_frame(rule: &mut dyn WorkRule, draws: u32, breaks: bool) -> u32 {
    let mut left_out = 0;
    for eye in [LEFT, RIGHT] {
        let config = MemoryFillConfig::default();
        let fill = FillFacts { start: PAddr(SCENE), end: PAddr(SCENE + SIZE), config: &config };
        left_out += u32::from(rule.on_fill(&fill) == Vote::Redundant);
        for n in 1..=draws {
            let other = breaks && eye == RIGHT && n == draws;
            left_out += u32::from(draw(rule, Facts::hashed(SCENE, if other { 0 } else { n.into() })));
        }
        transfer(rule, SCENE, eye);
    }
    end_frame(rule, true);
    left_out
}
#[test]
fn a_run_that_broke_off_is_believed_later() {
    let mut rule = repeated_run(None);
    end_frame(&mut *rule, true);
    for expected in [5, 16, 64, 256, 256] {
        assert_eq!((0..1000).find(|_| filled_frame(&mut *rule, 2, false) == 3), Some(expected));
        assert_eq!(filled_frame(&mut *rule, 2, true), 2);
    }
}

/// The first frame in which the second pass, of `draws` draws, is left out. Of each twin `differing` uniforms are off.
fn frames_to_learn_twins(draws: u64, differing: usize) -> Option<u32> {
    fn pass(rule: &mut dyn WorkRule, draws: u64, shifted: usize) -> u64 {
        let twins = (0..draws).filter(|&n| {
            let mut facts = Facts::hashed(SCENE, n);
            facts.uniforms_read = [u64::MAX; 2];
            facts.uniforms[..20].fill([1.0; 4]);
            facts.uniforms[..shifted].iter_mut().for_each(|uniform| uniform[2] += 0.005);
            draw(rule, facts)
        });
        twins.count() as u64
    }
    let mut rule = twin_pass(None);
    (0..12).find(|_| {
        assert_eq!(pass(&mut *rule, draws, 0), 0);
        let mut quad = Facts::to(KEEP);
        quad.quad_of(SCENE);
        assert!(!draw(&mut *rule, quad));
        let twins = pass(&mut *rule, draws, differing);
        let mut blend = Facts::to(SCENE);
        blend.quad_of(KEEP);
        blend.regs.framebuffer.output_merger_mut().set_alphablend_enable(true);
        blend.regs.words_mut()[0x101] = 0x0076_0000;
        assert_eq!(draw(&mut *rule, blend), twins == draws);
        transfer(&mut *rule, SCENE, LEFT);
        twins == draws
    })
}
#[test]
fn runs_have_a_length_up_to_which_they_are_followed() {
    for (draws, eyes, filled, twins) in
        [(1023, Some(4), Some(5), Some(5)), (1024, Some(4), None, Some(5)), (1025, None, None, None)]
    {
        let mut run = vec![Facts::hashed(SCENE, 2); draws as usize];
        run[0] = Facts::clear(SCENE, 1);
        let mut rule = repeated_eye(None);
        end_frame(&mut *rule, true);
        assert_eq!((0..8).find(|_| eyes_frame(&mut *rule, &run, |_| ()) == run.len()), eyes, "{draws} for each eye");
        let mut rule = repeated_run(None);
        end_frame(&mut *rule, true);
        assert_eq!(
            (0..8).find(|_| filled_frame(&mut *rule, draws, false) == draws + 1),
            filled,
            "{draws} after a fill"
        );
        assert_eq!(frames_to_learn_twins(draws.into(), 1), twins, "{draws} in a pass");
    }
}
#[test]
fn a_twin_has_twelve_other_uniforms_at_the_most() {
    assert_eq!([4, 12, 13].map(|differing| frames_to_learn_twins(4, differing)), [Some(5), Some(5), None]);
}

#[test]
fn registers_that_differ() {
    let mut facts = Facts::to(SCENE);
    let mut kept = Vec::new();
    keep_state_registers(&*facts, &mut kept);
    assert_eq!(kept.len(), 6);
    assert!(differing_registers(&*facts, &kept).ends_with("vertex shader's program or its operand table"));
    facts.regs.words_mut()[0x102] = 0xAB;
    let text = differing_registers(&*facts, &kept);
    assert_eq!(text, "registers or the vertex shader differ: register 102 was 00000000 and is 000000AB");
    facts.regs.words_mut()[0x80] = 1;
    assert!(differing_registers(&*facts, &kept).contains("not the same registers"));
}

#[test]
fn buffers_of_the_eyes() {
    let mut shown = ShownBuffers::default();
    shown.remember(&screen());
    let at = |start: u32, end: u32| PAddr(start)..PAddr(end);
    // New Super Mario Bros. 2: the buffer begins within what a transfer fills.
    assert!(shown.is_left(&at(LEFT - 0x3C00, LEFT + 4)));
    assert!(!shown.is_left(&at(LEFT + 4, RIGHT)));
    assert!(shown.is_right(&at(RIGHT, RIGHT + 4)) && !shown.is_right(&at(LEFT, RIGHT + 4)));
    assert!(!shown.is_left(&at(0, LEFT + 4)));
    assert_eq!(
        (shown.left.to_string(), ShownBuffers::default().right.to_string()),
        (" 18200000".into(), " none".into())
    );

    // With the 3D effect off a game may give the left eye's buffers for both.
    let mut same = screen();
    same.set_address_right1(PAddr(LEFT));
    same.set_address_right2(PAddr(LEFT));
    let mut shown = ShownBuffers::default();
    shown.remember(&same);
    assert!(!shown.is_right(&at(LEFT, LEFT + 4)));
    // The oldest of more than eight goes.
    for n in 1..=8 {
        same.set_address_left1(PAddr(LEFT + n * 0x100));
        same.set_address_left2(PAddr(LEFT + n * 0x100));
        shown.remember(&same);
    }
    assert!(!shown.is_left(&at(LEFT, LEFT + 4)) && shown.is_left(&at(LEFT + 0x100, LEFT + 0x104)));

    let mut screen = screen();
    screen.set_stride(720);
    screen.set_height(400);
    screen.set_address_left2(PAddr(8));
    assert_eq!(EyeBuffers::of(&screen), Some(EyeBuffers { left: PAddr(LEFT), right: PAddr(RIGHT), len: 288_000 }));
    screen.set_second_fb_active(true);
    assert_eq!(EyeBuffers::of(&screen).unwrap().left, PAddr(8));
    assert_eq!(EyeBuffers::of(&FramebufferConfig::default()), None);
}
