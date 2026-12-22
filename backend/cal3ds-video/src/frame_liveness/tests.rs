// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-liveness`: tests of the rule through registers, as the GPU gives them to it.

use super::explain::Difference;
use super::steps::texture_bytes;
use super::*;
use crate::work_rules::WorkRules;
use crate::work_rules::tests::TestFacts;
use cal3ds_pica::facts::{DrawJudge, DrawTextureRows};
use cal3ds_pica::regs::{
    ColorFormat, DepthFormat, DisplayTransferConfig, LogicOp, MemoryFillConfig, PixelFormat, RegsInternal, ScalingMode,
    ScissorMode, TextureType, WrapMode,
};

mod simulation;

/// Stands in for the one of `pica-draw-facts`: units that are on count as sampled.
pub(super) fn sampled_units(regs: &RegsInternal) -> u32 {
    let units = regs.texturing.textures();
    let first_is_off = units[0].config.texture_type() == TextureType::DISABLED;
    let on = units.iter().enumerate().fold(0, |on, (unit, texture)| on | u32::from(texture.enabled) << unit);
    if first_is_off { on & !1 } else { on }
}

/// float24 of a whole number.
pub(super) fn f24(value: u32) -> u32 {
    if value == 0 {
        return 0;
    }
    let bits = (value as f32).to_bits();
    ((bits >> 23) - 127 + 63) << 16 | (bits & 0x7F_FFFF) >> 7
}

pub(super) const LEFT: u32 = 0x1800_0000;
pub(super) const RIGHT: u32 = 0x1810_0000;
pub(super) const DEPTH: u32 = 0x1820_0000;
pub(super) const SHOW_LEFT: [u32; 2] = [0x2000_0000, 0x2010_0000];
pub(super) const SHOW_RIGHT: [u32; 2] = [0x2020_0000, 0x2030_0000];
pub(super) const SHOW_BOTTOM: u32 = 0x2040_0000;
const SCREEN_BYTES: u32 = 240 * 400 * 4;

/// A draw of a mesh over the rows `rows` (from the bottom) of a target of 240 columns, without depth.
pub(super) fn draw(colour: u32, height: u32, rows: (u32, u32)) -> TestFacts {
    let mut facts = TestFacts { spans_target: true, ..Default::default() };
    let regs = &mut facts.regs;
    regs.pipeline.set_num_vertices(300);
    let target = regs.framebuffer.framebuffer_mut();
    target.set_color_buffer_address(colour / 8);
    target.set_width(240);
    target.set_height_minus_1(height - 1);
    target.set_color_format(ColorFormat::RGBA8);
    target.set_allow_color_write(0xF);
    let merger = regs.framebuffer.output_merger_mut();
    merger.set_red_enable(true);
    merger.set_green_enable(true);
    merger.set_blue_enable(true);
    merger.set_alpha_enable(true);
    merger.set_logic_op(LogicOp::COPY);
    regs.rasterizer.set_viewport_size_x(f24(120));
    regs.rasterizer.viewport_corner_mut().set_y(rows.0 as i32);
    // Half the height, which may end in .5
    let doubled = f24(rows.1 - rows.0);
    regs.rasterizer.set_viewport_size_y(doubled - (1 << 16));
    facts
}
pub(super) fn with_depth(mut facts: TestFacts, depth: u32, writes: bool) -> TestFacts {
    let target = facts.regs.framebuffer.framebuffer_mut();
    target.set_depth_buffer_address(depth / 8);
    target.set_depth_format(DepthFormat::D24S8);
    target.set_allow_depth_stencil_write(if writes { 3 } else { 0 });
    facts.regs.framebuffer.output_merger_mut().set_depth_test_enable(true);
    facts.regs.framebuffer.output_merger_mut().set_depth_write_enable(writes);
    facts
}
/// Samples `texture`, of 240 columns, with unit 0.
pub(super) fn with_texture(mut facts: TestFacts, texture: u32, height: u32) -> TestFacts {
    let texturing = &mut facts.regs.texturing;
    texturing.main_config_mut().set_texture0_enable(true);
    texturing.texture0_mut().set_address(texture / 8);
    texturing.texture0_mut().set_width(240);
    texturing.texture0_mut().set_height(height);
    facts
}
/// A quad over all of its viewport that lets nothing of the target through.
pub(super) fn as_clear(mut facts: TestFacts) -> TestFacts {
    facts.regs.pipeline.set_num_vertices(4);
    facts.overwrites_colour = true;
    facts.covers_viewport = true;
    facts
}

/// A display transfer of RGBA8 without scaling.
pub(super) fn transfer(from: u32, to: u32, rows: u32) -> DisplayTransferConfig {
    let mut config = DisplayTransferConfig::default();
    config.set_input_address(from / 8);
    config.set_output_address(to / 8);
    config.set_input_width(240);
    config.set_input_height(rows);
    config.set_output_width(240);
    config.set_output_height(rows);
    config
}
pub(super) fn copy(from: u32, to: u32, bytes: u32) -> DisplayTransferConfig {
    let mut config = transfer(from, to, 0);
    config.set_is_texture_copy(true);
    config.texture_copy_mut().set_size(bytes);
    config
}
pub(super) fn fill(from: u32, to: u32) -> MemoryFillConfig {
    let mut config = MemoryFillConfig::default();
    config.set_address_start(from / 8);
    config.set_address_end(to / 8);
    config
}

pub(super) struct Console {
    pub liveness: Arc<FrameLiveness>,
    pub rules: WorkRules,
    pub screens: [FramebufferConfig; 2],
    pub settings: Settings,
}
impl Console {
    pub fn new() -> Self {
        let liveness = Arc::new(FrameLiveness::default());
        let mut rules = WorkRules::default();
        rules.add(liveness.rule());
        let mut screens = [FramebufferConfig::default(); 2];
        for (screen, rows) in screens.iter_mut().zip([400, 320]) {
            screen.set_width(240);
            screen.set_height(rows);
            screen.set_stride(240 * 4);
        }
        screens[0].set_address_left1(PAddr(SHOW_LEFT[0]));
        screens[0].set_address_left2(PAddr(SHOW_LEFT[1]));
        screens[0].set_address_right1(PAddr(SHOW_RIGHT[0]));
        screens[0].set_address_right2(PAddr(SHOW_RIGHT[1]));
        screens[1].set_address_left1(PAddr(SHOW_BOTTOM));
        screens[1].set_address_left2(PAddr(SHOW_BOTTOM));
        let console = Self { liveness, rules, screens, settings: Settings::default() };
        console.apply_settings();
        console
    }
    pub fn apply_settings(&self) {
        self.liveness.apply_settings(&self.settings);
    }
    pub fn draw(&mut self, mut facts: TestFacts) -> bool {
        !self.rules.leaves_out_draw(&mut facts)
    }
    pub fn transfer(&mut self, config: &DisplayTransferConfig) -> bool {
        let [source, dest] = [config.physical_input_address(), config.physical_output_address()];
        !self.rules.leaves_out_transfer(&TransferFacts { source, source_end: source, dest, dest_end: dest, config })
    }
    pub fn fill(&mut self, config: &MemoryFillConfig) -> bool {
        let (start, end) = (config.start_address(), config.end_address());
        !self.rules.leaves_out_fill(&FillFacts { start, end, config })
    }
    pub fn swap(&mut self, buffer: usize) {
        self.screens[0].set_active_fb(buffer as u32);
        self.liveness.note_screens(&self.screens);
        self.rules.end_frame(&FrameFacts { top_screen: &self.screens[0], second_eye_rules: true });
    }
    pub fn vblank(&mut self) {
        self.liveness.note_display(&self.screens);
    }
    pub fn state(&self) -> parking_lot::MutexGuard<'_, State> {
        self.liveness.state.lock()
    }
    pub fn wrong_guesses(&self) -> u32 {
        self.state().trust.wrong_guesses()
    }
}

/// Frames until what is not needed is left out: the first one that ends switches the rule on.
const LEARNS_FOR: usize = 1 + Trust::REQUIRED_UNNEEDED as usize + 1;

/// Each eye drawn into a buffer of its own and sent to the screen.
fn stereo_frame(console: &mut Console, number: usize) -> [bool; 6] {
    let buffer = number % 2;
    let mut left_out = [false; 6];
    for (eye, (target, show)) in [(LEFT, SHOW_LEFT), (RIGHT, SHOW_RIGHT)].into_iter().enumerate() {
        left_out[eye * 3] = !console.fill(&fill(target, target + SCREEN_BYTES));
        left_out[eye * 3 + 1] = !console.draw(draw(target, 400, (0, 400)));
        left_out[eye * 3 + 2] = !console.transfer(&transfer(target, show[buffer], 400));
    }
    console.swap(buffer);
    console.vblank();
    left_out
}
const NOTHING: [bool; 6] = [false; 6];
const RIGHT_EYE: [bool; 6] = [false, false, false, true, true, true];
fn learn(console: &mut Console) -> usize {
    // The two buffers take turns, so each transfer comes up in every other frame, but in every look.
    let mut frame = 0;
    while stereo_frame(console, frame) != RIGHT_EYE {
        frame += 1;
        assert!(frame < 40, "the right eye is not left out");
    }
    frame + 1
}

#[test]
fn the_eye_that_is_not_shown_is_left_out_after_a_while() {
    let mut console = Console::new();
    for frame in 0..LEARNS_FOR {
        assert_eq!(stereo_frame(&mut console, frame), NOTHING, "{frame}");
    }
    for frame in LEARNS_FOR..LEARNS_FOR + 700 {
        assert_eq!(stereo_frame(&mut console, frame), RIGHT_EYE, "{frame}");
    }
    assert_eq!(console.wrong_guesses(), 0);
    assert_eq!(console.rules.last_why(), "nobody sees its result");
}

#[test]
fn a_stale_eye_on_display_is_a_wrong_guess_and_costs_more_each_time() {
    let mut console = Console::new();
    let mut frame = learn(&mut console);
    for distrust in [150, 300] {
        // The user has the right eye shown.
        console.settings.mono_render_option = MonoRenderOption::RightEye;
        console.apply_settings();
        console.vblank();
        assert_eq!(console.state().trust.distrust(), distrust);
        assert!(console.state().unseen.stale.is_empty());
        console.settings.mono_render_option = MonoRenderOption::LeftEye;
        console.apply_settings();
        for _ in 0..distrust {
            assert_eq!(stereo_frame(&mut console, frame), NOTHING, "{frame}");
            frame += 1;
        }
        // The right eye was a place for display for a moment, and is for as long as that is remembered.
        while stereo_frame(&mut console, frame) != RIGHT_EYE {
            frame += 1;
        }
        frame += 1;
    }
    assert_eq!(console.wrong_guesses(), 2);
}

#[test]
fn what_the_game_reads_is_needed() {
    let mut console = Console::new();
    for frame in 0..80 {
        assert_eq!(stereo_frame(&mut console, frame), NOTHING);
        console.liveness.note_guest_read(PAddr(SHOW_RIGHT[0]), 4);
        console.liveness.note_guest_read(PAddr(SHOW_RIGHT[1] + 0x1000), 4);
    }
    // Nor is memory the GPU never wrote worth a step.
    let steps = console.state().current.len();
    console.liveness.note_guest_read(PAddr(0x2700_0000), 0x1000);
    console.liveness.note_guest_read(PAddr(SHOW_RIGHT[1] + 0x1000), 4);
    console.liveness.note_guest_read(PAddr(SHOW_RIGHT[1]), 0);
    assert_eq!((steps, console.state().current.len()), (2, 2));

    let mut console = Console::new();
    let frame = learn(&mut console);
    console.liveness.note_guest_read(PAddr(RIGHT + SCREEN_BYTES), u32::MAX);
    assert_eq!(console.wrong_guesses(), 1, "up to the end of memory, where the image for the screen is");
    assert_eq!(stereo_frame(&mut console, frame), NOTHING);
}

#[test]
fn a_texture_that_is_brought_in_for_a_draw_is_no_read_of_the_game() {
    let mut console = Console::new();
    stereo_frame(&mut console, 0);
    console.draw(draw(LEFT, 400, (0, 400)));
    console.draw(with_texture(draw(RIGHT, 400, (0, 400)), LEFT, 400));
    console.liveness.note_guest_read(PAddr(LEFT), 0x100);
    assert_eq!(console.state().current.len(), 2);
    console.liveness.note_guest_read(PAddr(SHOW_LEFT[0]), 0x100);
    console.liveness.note_guest_read(PAddr(LEFT), 0x100);
    assert_eq!(console.state().current.len(), 2, "of what the GPU wrote since it is watched");
}

#[test]
fn settings_and_titles_that_need_both_eyes() {
    let mut console = Console::new();
    let mut frame = learn(&mut console);
    let mut expect = |console: &mut Console, active: bool| {
        console.apply_settings();
        stereo_frame(console, frame);
        frame += 1;
        assert_eq!(console.state().active, active);
        if !active {
            assert_eq!(stereo_frame(console, frame), NOTHING);
            assert!(console.state().previous.is_empty() && console.state().written.ranges.is_empty());
        }
    };
    console.settings.disable_right_eye_render = false;
    expect(&mut console, false);
    console.settings.disable_right_eye_render = true;
    expect(&mut console, true);
    console.settings.render_3d = StereoRenderOption::SideBySide;
    expect(&mut console, true); // on no display
    console.settings.render_3d_which_display = StereoWhichDisplay::Both;
    expect(&mut console, false);
    // Run-Ahead learns what it may leave out also then, but no eye is left out.
    console.settings.run_ahead_frames = 1;
    expect(&mut console, true);
    assert!(!console.state().right_eye_active);
    console.settings.render_3d = StereoRenderOption::Off;
    expect(&mut console, true);
    assert!(console.state().right_eye_active);
    console.liveness.set_allowed(false);
    expect(&mut console, true);
    assert!(!console.state().right_eye_active);
    console.settings.run_ahead_frames = 0;
    expect(&mut console, false);
}

#[test]
fn an_immediate_draw_is_noted_but_does_not_count_as_shown() {
    // Castlevania: Lords of Shadow - Mirror of Fate
    let mut console = Console::new();
    for frame in 0..60 {
        for (target, show) in [(LEFT, SHOW_LEFT), (RIGHT, SHOW_RIGHT)] {
            let left_out = target == RIGHT && frame >= LEARNS_FOR;
            assert_eq!(console.draw(draw(target, 400, (0, 400))), !left_out, "{frame}");
            assert!(console.draw(TestFacts { immediate: true, ..draw(target, 400, (0, 40)) }));
            console.transfer(&transfer(target, show[0], 400));
        }
        console.swap(0);
        console.vblank();
    }
    assert_eq!(console.wrong_guesses(), 0);
}

#[test]
fn done_after_unseen_restores_what_was_stale() {
    let mut console = Console::new();
    let mut rule = console.liveness.rule();
    let mut frame = 0;
    // One draw is the first thing in each frame, so that it always goes with the same step before it.
    let mut run = |console: &mut Console, rule: &mut Box<dyn WorkRule>, done: bool| {
        let vote = rule.on_draw(&mut draw(RIGHT, 400, (0, 400)));
        if done && vote == Vote::Unseen {
            assert!(!console.state().unseen.stale.is_empty());
            rule.on_done();
            assert!(console.state().unseen.stale.is_empty());
            assert!(console.state().last_carried_out);
            // The same once more, which no other rule finds done
            assert_eq!(rule.on_draw(&mut draw(RIGHT, 400, (0, 400))), Vote::Unseen);
            assert!(!console.state().unseen.stale.is_empty());
        }
        console.transfer(&transfer(RIGHT, SHOW_RIGHT[0], 400));
        console.draw(draw(LEFT, 400, (0, 400)));
        console.transfer(&transfer(LEFT, SHOW_LEFT[0], 400));
        console.swap(0);
        console.vblank();
        frame += 1;
        vote
    };
    while run(&mut console, &mut rule, false) == Vote::Carry {}
    console.state().unseen.stale.clear();
    assert_eq!(run(&mut console, &mut rule, true), Vote::Unseen);
    // Without anything left out there is nothing to restore.
    rule.on_done();
}

#[test]
fn draws_like_the_one_before_are_answered_from_the_memo() {
    let mut console = Console::new();
    let mut texture = 0x2600_0000;
    console.swap(0);
    console.transfer(&transfer(LEFT, SHOW_LEFT[0], 400));
    for _ in 0..60 {
        for (target, show) in [(LEFT, SHOW_LEFT), (RIGHT, SHOW_RIGHT)] {
            let votes: Vec<bool> = (0..200)
                .map(|_| {
                    texture += 0x1000;
                    console.draw(with_texture(with_depth(draw(target, 400, (0, 400)), DEPTH, true), texture, 64))
                })
                .collect();
            assert!(votes.iter().all(|&vote| vote == votes[0]));
            // Something the GPU wrote, a scissor, and the mask of the colour each make another draw of it
            let steps = console.state().current.len();
            console.draw(with_texture(with_depth(draw(target, 400, (0, 400)), DEPTH, true), SHOW_LEFT[0], 400));
            let mut masked = with_depth(draw(target, 400, (0, 400)), DEPTH, true);
            masked.regs.rasterizer.scissor_test_mut().set_mode(ScissorMode::INCLUDE);
            masked.regs.rasterizer.scissor_test_mut().set_y2(99);
            console.draw(masked);
            assert_eq!(console.state().current.len(), steps + 2);
            console.transfer(&transfer(target, show[0], 400));
        }
        console.swap(0);
        console.vblank();
    }
    let state = console.state();
    assert_eq!(state.log.memo_differences, 0);
    assert_eq!(state.left_out, [0; 5], "of the frame under way");
    // 199 of 200 are like the one before, of which one in 64 is compared.
    let (asked, repeated) = (state.log.draws_asked, state.log.draws_repeated);
    if !PROFILING {
        assert_eq!((asked, repeated), (60 * 404, 60 * 398 - 60 * 398 / 64));
    }
}

#[test]
fn one_transfer_of_both_eyes_is_followed_by_rows() {
    // Both eyes in one buffer, the left one in the upper half of its memory
    let mut console = Console::new();
    let show = SHOW_LEFT[0];
    for screen in &mut console.screens {
        screen.set_address_left1(PAddr(show));
        screen.set_address_left2(PAddr(show));
        screen.set_address_right1(PAddr(show + SCREEN_BYTES));
        screen.set_address_right2(PAddr(show + SCREEN_BYTES));
    }
    console.screens[1] = FramebufferConfig::default();
    for frame in 0..60 {
        // Rows count from the bottom, and the bottom row is the last one in memory.
        assert!(console.draw(draw(LEFT, 800, (400, 800))));
        // A frame later than elsewhere: these draws come before the first image that is put on display, by which work
        // is counted.
        assert_eq!(console.draw(draw(LEFT, 800, (0, 400))), frame <= LEARNS_FOR, "{frame}");
        assert!(console.transfer(&transfer(LEFT, show, 800)));
        console.swap(0);
        console.vblank();
    }
    assert_eq!(console.wrong_guesses(), 0);
    let text = console.liveness.explain();
    assert!(text.contains(" draw into 18000000-1805DC00 rows 0-400: needed for rows 0-400, read at"), "{text}");
    assert!(text.contains("rows 400-800: not needed"), "{text}");
}

/// The step that `work` makes, in a console whose GPU has written all of its memory.
fn step_of(work: impl FnOnce(&mut Console)) -> Step {
    let mut console = Console::new();
    console.swap(0);
    console.state().written.add(&MemoryRange::new(PAddr(0x1000_0000), PAddr(0x3000_0000), 0));
    work(&mut console);
    let state = console.state();
    assert_eq!(state.current.len(), 1);
    state.current[0].clone()
}
fn step_of_draw(facts: TestFacts) -> Step {
    step_of(|console| assert!(console.draw(facts)))
}
fn span(range: &MemoryRange) -> (u32, u32) {
    (range.start.0, range.end.0)
}

#[test]
fn a_transfer_reads_as_many_rows_as_it_puts_out() {
    // Kid Icarus: Uprising
    let mut config = transfer(LEFT + 0x1_0000, SHOW_LEFT[0], 400);
    config.set_input_height(1024);
    config.set_input_width(256);
    let step = step_of(|console| assert!(console.transfer(&config)));
    let bytes = (399 * 256 + 240) * 4;
    assert_eq!(span(&step.reads[0].0), (LEFT + 0x1_0000, LEFT + 0x1_0000 + bytes));
    assert_eq!(span(&step.writes[0]), (SHOW_LEFT[0], SHOW_LEFT[0] + SCREEN_BYTES));
    assert_eq!(step.rows, (0, 400));
    let link = |scale, offset, rows| {
        Some(Link::Mapped { scale, offset, row_bytes: 1024, rows, edge: crate::liveness::Edge::Stops })
    };
    use crate::liveness::Link;
    assert_eq!(step.reads[0].1, link(1.0, 0.0, 400));

    config.set_scaling(ScalingMode::SCALE_XY);
    config.set_flip_vertically(true);
    config.set_output_format(PixelFormat::RGB565);
    let step = step_of(|console| assert!(console.transfer(&config)));
    assert_eq!(span(&step.writes[0]), (SHOW_LEFT[0], SHOW_LEFT[0] + 120 * 200 * 2));
    assert_eq!((step.rows, step.row_bytes[0]), ((0, 200), 240));
    assert_eq!(step.reads[0].1, link(-2.0, 400.0, 400));

    // Formats that do not exist, and nothing at all
    config.set_output_format(PixelFormat(7));
    let step = step_of(|console| assert!(console.transfer(&config)));
    assert_eq!(span(&step.writes[0]), (SHOW_LEFT[0], SHOW_LEFT[0] + 120 * 200 * 4));
    let mut console = Console::new();
    console.swap(0);
    assert!(console.transfer(&transfer(LEFT, RIGHT, 0)));
    assert!(console.fill(&fill(LEFT, LEFT)));
    assert!(console.state().current.is_empty());
}

#[test]
fn a_copy_writes_lines_with_gaps() {
    let mut config = copy(LEFT, RIGHT, 0x1000 * 4 + 15);
    let step = step_of(|console| assert!(console.transfer(&config)));
    assert_eq!((span(&step.reads[0].0), span(&step.writes[0])), ((LEFT, LEFT + 0x4000), (RIGHT, RIGHT + 0x4000)));
    assert!(step.replaces && step.renews && step.lines.line == 0);

    config.texture_copy_mut().set_output_width(0x100);
    config.texture_copy_mut().set_output_gap(0x10);
    config.texture_copy_mut().set_input_width(0x80);
    config.texture_copy_mut().set_input_gap(0x8);
    let step = step_of(|console| assert!(console.transfer(&config)));
    assert_eq!(span(&step.reads[0].0), (LEFT, LEFT + 8 * 0x880 - 0x80));
    assert_eq!(span(&step.writes[0]), (RIGHT, RIGHT + 4 * 0x1100 - 0x100));
    assert!(!step.replaces && step.renews);
    assert_eq!((step.lines.origin.0, step.lines.line, step.lines.gap), (RIGHT, 0x1000, 0x100));

    // Of a last line that is cut short the rest is not written.
    config.texture_copy_mut().set_size(0x4010);
    let step = step_of(|console| assert!(console.transfer(&config)));
    assert_eq!((step.lines.line, span(&step.writes[0])), (0, (RIGHT, RIGHT + 5 * 0x1100 - 0x100)));

    config.texture_copy_mut().set_size(0);
    let mut console = Console::new();
    console.swap(0);
    assert!(console.transfer(&config));
    assert!(console.state().current.is_empty());
}

#[test]
fn rows_of_a_draw() {
    let rows = |change: &dyn Fn(&mut TestFacts)| {
        let mut facts = as_clear(draw(LEFT, 400, (0, 400)));
        // Not one that replaces its target whatever its rows are
        facts.regs.pipeline.set_num_vertices(12);
        change(&mut facts);
        let step = step_of_draw(facts);
        (step.rows, step.replaces)
    };
    let viewport = |facts: &mut TestFacts, bottom: i32, height: u32| {
        facts.regs.rasterizer.viewport_corner_mut().set_y(bottom);
        facts.regs.rasterizer.set_viewport_size_y(f24(height) - (1 << 16));
    };
    let scissor = |facts: &mut TestFacts, y1, y2| {
        let scissor = facts.regs.rasterizer.scissor_test_mut();
        scissor.set_mode(ScissorMode::INCLUDE);
        scissor.set_y1(y1);
        scissor.set_y2(y2);
    };
    assert_eq!(rows(&|_| {}), ((0, 400), true));
    assert_eq!(rows(&|facts| viewport(facts, 80, 160)), ((160, 320), true));
    // Not in whole tiles, past the target, or cut by the scissor: it does not overwrite all of those rows.
    assert_eq!(rows(&|facts| viewport(facts, 80, 156)), ((160, 320), false));
    assert_eq!(rows(&|facts| viewport(facts, 81, 159)), ((160, 320), false));
    assert_eq!(rows(&|facts| viewport(facts, -8, 416)), ((0, 400), false));
    assert_eq!(rows(&|facts| scissor(facts, 0, 199)), ((200, 400), false));
    assert_eq!(rows(&|facts| scissor(facts, 0, 399)), ((0, 400), true));
    // An empty or senseless one may write anywhere.
    assert_eq!(rows(&|facts| scissor(facts, 300, 100)), ((0, 400), false));
    assert_eq!(rows(&|facts| facts.regs.rasterizer.set_viewport_size_y(0x7F_FFFF)), ((0, 400), false));
    assert_eq!(rows(&|facts| facts.spans_target = false), ((0, 400), false));
    assert_eq!(rows(&|facts| facts.covers_viewport = false), ((0, 400), false));

    // Where the vertices lie, if there are few of them and they sample what the GPU drew
    let vertices = |bottom, top| {
        move |facts: &mut TestFacts| {
            facts.regs.pipeline.set_num_vertices(4);
            facts.regs.framebuffer.output_merger_mut().set_alphablend_enable(true);
            facts.regs.texturing.main_config_mut().set_texture0_enable(true);
            facts.regs.texturing.texture0_mut().set_address(RIGHT / 8);
            facts.regs.texturing.texture0_mut().set_width(240);
            facts.regs.texturing.texture0_mut().set_height(400);
            facts.texture_rows = Some(DrawTextureRows { units: [None; 3], span: Some((bottom, top)) });
        }
    };
    assert_eq!(rows(&vertices(200.0, 400.0)), ((0, 200), false));
    assert_eq!(rows(&vertices(0.0, 100.5)), ((296, 400), false));
    assert_eq!(rows(&vertices(0.4, 399.6)), ((0, 400), true));
}

#[test]
fn a_quad_replaces_its_target_only_if_nothing_is_let_through() {
    let replaces = |change: &dyn Fn(&mut TestFacts)| {
        let mut facts = draw(LEFT, 401, (0, 401)); // no whole tiles, so that only this way counts
        facts.regs.pipeline.set_num_vertices(6);
        facts.covers_viewport = true;
        change(&mut facts);
        step_of_draw(facts).replaces
    };
    assert!(replaces(&|_| {}));
    assert!(replaces(&|facts| {
        // One and zero, which is what a copy is
        facts.regs.framebuffer.output_merger_mut().set_alphablend_enable(true);
        facts.regs.framebuffer.output_merger_mut().0[1] = 0x0101_0000;
    }));
    let not: [&dyn Fn(&mut TestFacts); 13] = [
        &|facts| facts.covers_viewport = false,
        &|facts| facts.regs.pipeline.set_num_vertices(7),
        &|facts| facts.regs.framebuffer.output_merger_mut().alpha_test_mut().set_enable(true),
        &|facts| facts.regs.framebuffer.output_merger_mut().set_depth_test_enable(true),
        &|facts| facts.regs.framebuffer.output_merger_mut().stencil_test_mut().set_enable(true),
        &|facts| facts.regs.framebuffer.output_merger_mut().set_green_enable(false),
        &|facts| facts.regs.framebuffer.output_merger_mut().set_alphablend_enable(true),
        &|facts| facts.regs.framebuffer.output_merger_mut().set_logic_op(LogicOp::XOR),
        &|facts| facts.regs.rasterizer.scissor_test_mut().set_mode(ScissorMode::EXCLUDE),
        &|facts| facts.regs.rasterizer.viewport_corner_mut().set_x(1),
        &|facts| facts.regs.rasterizer.viewport_corner_mut().set_y(1),
        &|facts| facts.regs.rasterizer.set_viewport_size_x(f24(119)),
        &|facts| facts.regs.rasterizer.set_viewport_size_y(f24(200)),
    ];
    for (index, change) in not.iter().enumerate() {
        assert!(!replaces(change), "{index}");
    }
}

#[test]
fn depth_and_stencil_are_two_images_in_one_buffer() {
    let make_layout = crate::liveness::make_layout;
    use crate::liveness::{LayoutKind, Link};
    let backdrop = || {
        let mut facts = with_depth(draw(LEFT, 400, (0, 400)), DEPTH, true);
        facts.covers_viewport = true;
        facts
    };
    let facts = |depth, values| TestFacts { overwrites_depth: depth, overwrites_depth_values: values, ..backdrop() };
    let flags = |step: &Step| (step.replaces_depth, step.replaces_stencil);
    let step = step_of_draw(facts(false, false));
    assert_eq!(flags(&step), (false, false));
    let read = |step: &Step| step.reads.iter().map(|(_, link)| link.unwrap()).collect::<Vec<_>>();
    assert_eq!(read(&step), [Link::Rows { buffer: 0 }, Link::Rows { buffer: 1 }]);
    assert_eq!(step.writes[1].layout, make_layout(LayoutKind::Depth, 240, 32));
    assert!(step.writes[2].is_empty());
    assert_eq!(flags(&step_of_draw(facts(false, true))), (true, false));

    let with_stencil = |mut facts: TestFacts| {
        facts.regs.framebuffer.output_merger_mut().stencil_test_mut().set_enable(true);
        facts
    };
    let step = step_of_draw(with_stencil(facts(false, true)));
    assert_eq!(flags(&step), (true, false));
    assert_eq!(read(&step), [Link::Rows { buffer: 0 }, Link::Rows { buffer: 2 }]);
    assert_eq!(step.writes[2].layout, make_layout(LayoutKind::Stencil, 240, 32));
    assert_eq!(flags(&step_of_draw(with_stencil(facts(true, true)))), (true, true));

    // Without stencil bits it is all of the buffer; without writes, nothing.
    let mut plain = with_stencil(facts(false, true));
    plain.regs.framebuffer.framebuffer_mut().set_depth_format(DepthFormat::D16);
    let step = step_of_draw(plain);
    assert_eq!((flags(&step), span(&step.writes[1])), ((true, true), (DEPTH, DEPTH + 240 * 400 * 2)));
    let mut read_only = with_stencil(facts(true, true));
    read_only.regs.framebuffer.framebuffer_mut().set_allow_depth_stencil_write(0);
    let step = step_of_draw(read_only);
    assert!(flags(&step) == (false, false) && step.writes[1].is_empty() && step.reads.len() == 3);
    // A format that does not exist does not end the program.
    let mut unknown = facts(false, false);
    unknown.regs.framebuffer.framebuffer_mut().set_depth_format(DepthFormat(1));
    assert_eq!(span(&step_of_draw(unknown).writes[1]), (DEPTH, DEPTH + SCREEN_BYTES));
    // Nor does a draw with an unknown colour format count as one that writes nothing.
    let mut unknown = facts(false, false);
    unknown.regs.framebuffer.framebuffer_mut().set_color_format(ColorFormat(6));
    assert_eq!(span(&step_of_draw(unknown).writes[0]), (LEFT, LEFT + SCREEN_BYTES));
}

#[test]
fn a_costly_cover_test_is_made_only_for_shared_depth() {
    // Kirby: Planet Robobot
    let mut console = Console::new();
    console.swap(0);
    let mesh = |target| {
        let facts = with_depth(draw(target, 400, (0, 400)), DEPTH, true);
        TestFacts { overwrites_depth_values: true, covers_viewport: true, cover_is_costly: true, ..facts }
    };
    let mut asked = |facts: &mut TestFacts| {
        console.rules.leaves_out_draw(facts);
        let replaces = console.state().current.last().unwrap().replaces_depth;
        (facts.cover_tests != 0, replaces)
    };
    assert_eq!(asked(&mut mesh(LEFT)), (false, false));
    assert_eq!(asked(&mut mesh(RIGHT)), (true, true));
    assert_eq!(asked(&mut TestFacts { cover_is_costly: false, ..mesh(RIGHT) }), (true, true));
}

#[test]
fn a_viewport_as_wide_as_what_is_in_use_overwrites_rows() {
    let mut console = Console::new();
    let clear = || {
        let mut facts = as_clear(draw(LEFT, 400, (0, 400)));
        facts.regs.framebuffer.framebuffer_mut().set_width(256);
        facts.spans_target = false;
        facts
    };
    let frame_replaces = |console: &mut Console| {
        console.draw(clear());
        let replaces = console.state().current.last().is_some_and(|step| step.replaces);
        console.swap(0);
        replaces
    };
    let known_from = (0..200).position(|_| frame_replaces(&mut console)).expect("known after a while");
    assert_eq!(known_from, 1 + 65, "more than 64 frames after the first one it was seen in");
    console.fill(&fill(LEFT, LEFT + 0x1000));
    assert!(!frame_replaces(&mut console), "a fill writes all columns");
}

#[test]
fn textures_are_followed_by_rows_where_they_go_in_a_line() {
    use crate::liveness::{Edge, Link};
    let link = |change: &dyn Fn(&mut TestFacts), line: (f32, f32)| {
        let mut facts = with_texture(draw(LEFT, 400, (0, 400)), RIGHT, 200);
        facts.regs.pipeline.set_num_vertices(4);
        facts.texture_rows = Some(DrawTextureRows { units: [Some(line), None, None], span: None });
        change(&mut facts);
        step_of_draw(facts).reads.last().unwrap().1.unwrap()
    };
    let mapped = |scale, offset, edge| Link::Mapped { scale, offset, row_bytes: 960, rows: 200, edge };
    // Both from the bottom up: row 0 of the target takes from row 0 of the texture, also in memory
    assert_eq!(link(&|_| {}, (1.0 / 400.0, 0.0)), mapped(0.5, 0.0, Edge::Stops));
    assert_eq!(link(&|_| {}, (-1.0 / 400.0, 1.0)), mapped(-0.5, 200.0, Edge::Stops));
    let wrap = |mode| move |facts: &mut TestFacts| facts.regs.texturing.texture0_mut().set_wrap_t(mode);
    assert_eq!(link(&wrap(WrapMode::REPEAT2), (2.0 / 400.0, 0.0)), mapped(1.0, -200.0, Edge::Repeats));
    assert_eq!(link(&wrap(WrapMode::MIRRORED_REPEAT), (1.0 / 400.0, 0.0)), mapped(0.5, 0.0, Edge::Mirrors));
    assert_eq!(link(&wrap(WrapMode::CLAMP_TO_EDGE2), (1.0 / 400.0, 0.0)), mapped(0.5, 0.0, Edge::Stops));
    // Any of it: the odd modes past the edge, one row for all, levels, a mesh, coordinates that are no number
    assert_eq!(link(&wrap(WrapMode::CLAMP_TO_EDGE2), (2.0 / 400.0, 0.0)), Link::Whole);
    assert_eq!(link(&|_| {}, (0.0, 0.5)), Link::Whole);
    assert_eq!(link(&|_| {}, (1.0 / 400.0, f32::NAN)), Link::Whole);
    let levels = |facts: &mut TestFacts| facts.regs.texturing.texture0_mut().lod_mut().set_max_level(1);
    assert_eq!(link(&levels, (1.0 / 400.0, 0.0)), Link::Whole);
    assert_eq!(link(&|facts| facts.regs.pipeline.set_num_vertices(7), (1.0 / 400.0, 0.0)), Link::Whole);
}

#[test]
fn a_cube_is_read_from_six_places() {
    let mut facts = with_texture(draw(LEFT, 400, (0, 400)), RIGHT, 64);
    facts.regs.texturing.texture0_mut().set_width(64);
    facts.regs.texturing.texture0_mut().set_texture_type(TextureType::TEXTURE_CUBE);
    for (face, address) in facts.regs.texturing.cube_address_mut().iter_mut().enumerate() {
        *address = ((RIGHT + 0x4000 * (face as u32 + 1)) / 8) & 0x3F_FFFF;
    }
    let step = step_of_draw(facts);
    let starts: Vec<u32> = step.reads[1..].iter().map(|(read, _)| read.start.0).collect();
    assert_eq!(starts, [0, 1, 2, 3, 4, 5].map(|face| RIGHT + 0x4000 * face));
    assert_eq!(span(&step.reads[6].0), (RIGHT + 0x1_4000, RIGHT + 0x1_8000));
}

#[test]
fn bytes_of_textures_with_levels() {
    assert_eq!(texture_bytes(64, 64, 32, 0), 64 * 64 * 4);
    assert_eq!(texture_bytes(64, 64, 4, 3), (64 * 64 + 32 * 32 + 16 * 16 + 8 * 8) / 2);
    assert_eq!(texture_bytes(64, 64, 4, 15), texture_bytes(64, 64, 4, 3), "a tile is the smallest");
    assert_eq!(texture_bytes(32, 8, 16, 2), 32 * 8 * 2);
}

#[test]
fn work_is_counted_from_the_last_image_and_not_from_the_frame() {
    // A game that draws without waiting: a frame ends at any point of what it does.
    let mut console = Console::new();
    let mut keys = Vec::new();
    let mut left_out = 0;
    for round in 0..120 {
        for (target, show) in [(LEFT, SHOW_LEFT), (RIGHT, SHOW_RIGHT)] {
            for pass in 0..3 {
                if pass < 2 {
                    // A scratch buffer that is cleared for each pass
                    console.fill(&fill(DEPTH, DEPTH + 0x1000));
                    if (4..8).contains(&round) {
                        keys.push(console.state().anchor);
                    }
                    console.draw(with_texture(draw(target, 400, (0, 400)), DEPTH, 8));
                } else {
                    let carried_out = console.transfer(&transfer(target, show[0], 400));
                    left_out += u32::from(target == RIGHT && round > 100 && !carried_out);
                }
                // With one image for display between any two of these
                if target == RIGHT && pass == round % 3 {
                    console.swap(0);
                    console.vblank();
                }
            }
        }
    }
    let first = keys[..4].to_vec();
    assert_eq!(first.iter().collect::<std::collections::HashSet<_>>().len(), 4, "each has a name of its own");
    assert!(keys.chunks(4).all(|round| round == first), "and the same one in each round");
    assert_eq!((left_out, console.wrong_guesses()), (19, 0));
}

#[test]
fn occurrences_end_at_255_and_frames_at_4096_steps() {
    let mut console = Console::new();
    learn(&mut console);
    console.swap(0);
    let mut keys = std::collections::HashSet::new();
    for index in 0..5000 {
        assert!(console.fill(&fill(0x2700_0000, 0x2700_1000)));
        // (Between the same two fills, or only one is noted)
        console.fill(&fill(0x2700_1000, 0x2700_2000 + index % 2 * 8));
        keys.insert(console.state().occurrences[0].1);
    }
    assert_eq!(keys.len(), 256);
    let (steps, too_many) = {
        let state = console.state();
        (state.current.len(), state.too_many_steps)
    };
    assert_eq!((steps, too_many), (MAX_STEPS, true));
    // Nothing is known after such a frame, nor after the next one.
    let mut frame = 1;
    console.swap(0);
    while stereo_frame(&mut console, frame) == NOTHING {
        frame += 1;
        assert!(frame < 100);
    }
    assert!((30..=34).contains(&frame), "{frame}");
}

#[test]
fn places_for_display_age() {
    let mut places = Vec::new();
    let place = |index: u32| MemoryRange::new(PAddr(index << 20), PAddr((index << 20) + 4), 0);
    for index in 0..16 {
        note_place(&mut places, place(index), index);
    }
    note_place(&mut places, place(0), 20);
    note_place(&mut places, place(16), 21);
    assert_eq!(places.len(), MAX_SHOWN_PLACES);
    assert!(places.contains(&(place(0), 20)) && places.contains(&(place(16), 21)), "{places:?}");
    assert!(!places.iter().any(|(known, _)| *known == place(1)), "the oldest makes room");

    let mut console = Console::new();
    stereo_frame(&mut console, 0);
    for screen in &mut console.screens {
        *screen = FramebufferConfig::default();
    }
    for _ in 0..1024 {
        console.swap(0);
        console.vblank();
    }
    let state = console.state();
    assert!(state.shown_places.is_empty() && state.unseen_places.is_empty());
}

#[test]
fn memory_the_gpu_wrote() {
    let mut written = Written::default();
    let range = |start, end| MemoryRange::new(PAddr(start), PAddr(end), 0);
    written.add(&range(0x1800_FFF0, 0x1802_0010));
    written.add(&range(0xFFFF_0000, 0xFFFF_FFFF));
    written.add(&range(5, 5));
    assert!(written.intersects(&range(0x1802_000F, 0x1803_0000)));
    assert!(written.intersects(&range(0, u32::MAX)));
    assert!(!written.intersects(&range(0x1802_0010, 0x1802_0020)), "the same 64 KiB");
    assert!(!written.intersects(&range(0x1803_0000, 0x1804_0000)));
    assert!(!written.intersects(&range(0x1801_0000, 0x1801_0000)));
    assert_eq!(written.coarse.iter().map(|word| word.count_ones()).sum::<u32>(), 4);
    written.clear();
    assert!(!written.intersects(&range(0, u32::MAX)));
}

/// A frame of a game at full rate: one image for the top screen, one that stands still for the bottom one.
fn full_rate_frame(console: &mut Console, number: usize) -> [bool; 3] {
    let buffer = number % 2;
    let carried_out = [
        console.fill(&fill(LEFT, LEFT + SCREEN_BYTES)),
        console.draw(draw(LEFT, 400, (0, 400))),
        console.transfer(&transfer(LEFT, SHOW_LEFT[buffer], 400)),
    ];
    console.swap(buffer);
    carried_out
}
fn with_run_ahead() -> Console {
    let mut console = Console::new();
    console.settings.run_ahead_frames = 1;
    console.apply_settings();
    for frame in 0..50 {
        assert_eq!(full_rate_frame(&mut console, frame), [true; 3]);
        console.vblank();
    }
    console
}

#[test]
fn frames_that_run_ahead_does_not_show_are_left_out() {
    let mut console = with_run_ahead();
    assert!(!console.liveness.skips_suppressed_handover());
    for frame in 50..90 {
        let hidden = frame % 2 == 0;
        console.liveness.set_run_ahead_suppressed(hidden);
        assert_eq!(full_rate_frame(&mut console, frame), [!hidden; 3], "{frame}");
        console.liveness.set_run_ahead_suppressed(false);
        if hidden {
            console.liveness.note_suppressed_vblank();
        } else {
            console.vblank();
            assert!(console.state().replay.stale.intersects(&MemoryRange::new(
                PAddr(SHOW_LEFT[0]),
                PAddr(SHOW_LEFT[0] + 4),
                0
            )));
        }
        // 16 draws left out
        assert_eq!(console.liveness.skips_suppressed_handover(), frame >= 50 + 15 * 2, "{frame}");
    }
    assert_eq!(console.state().run_ahead_skip.stats().mispredictions, 0);

    // What was left out gets on display: only this is distrusted.
    console.screens[0].set_active_fb(0);
    console.vblank();
    assert!(!console.liveness.skips_suppressed_handover());
    assert_eq!(console.state().run_ahead_skip.distrust(), 150);
    assert_eq!((console.wrong_guesses(), console.state().trust.distrust()), (0, 0));
    console.liveness.set_run_ahead_suppressed(true);
    assert_eq!(full_rate_frame(&mut console, 90), [true; 3]);
    console.liveness.reset_run_ahead_skip();
    assert_eq!(console.state().run_ahead_skip.known_count(), 0);
}

#[test]
fn a_shown_draw_over_what_was_left_out_of_a_replay_is_a_wrong_guess() {
    let mut console = with_run_ahead();
    console.liveness.set_run_ahead_suppressed(true);
    assert_eq!(full_rate_frame(&mut console, 50), [false; 3]);
    // The same from a frame that is not shown is none.
    assert!(console.transfer(&transfer(LEFT, SHOW_BOTTOM, 320)));
    assert_eq!(console.state().run_ahead_skip.stats().mispredictions, 0);
    console.liveness.set_run_ahead_suppressed(false);
    assert!(console.transfer(&transfer(LEFT, SHOW_BOTTOM, 320)));
    assert_eq!(console.state().run_ahead_skip.stats().mispredictions, 1);
    assert!(console.state().replay.stale.is_empty());

    let mut console = with_run_ahead();
    console.liveness.set_run_ahead_suppressed(true);
    full_rate_frame(&mut console, 50);
    console.liveness.note_guest_read(PAddr(SHOW_LEFT[0]), 16);
    assert_eq!(console.state().run_ahead_skip.stats().mispredictions, 1);
}

#[test]
fn texts_for_tracing_a_wrong_guess() {
    let mut console = Console::new();
    learn(&mut console);
    let text = console.liveness.explain();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "the last frame's 6 steps by kind, last to first (6 kinds):");
    assert!(lines[1].starts_with("#11 transfer into 20") && lines[1].ends_with(": not needed"), "{text}");
    assert!(lines[4].ends_with("rows 0-400: needed for rows 0-400, on display"), "{text}");
    assert_eq!(
        lines[5],
        "#7 draw into 18000000-1805DC00 rows 0-400: needed for rows 0-400, read at 18000000-1805DC00 (layout \
         102000F0) by #8 "
            .to_owned()
            + lines[4].split_once(' ').unwrap().1.split_once(':').unwrap().0
    );
    assert!(lines[6].starts_with("#6 fill into 18000000-1805DC00: needed, read at 18000000-1805DC00"), "{text}");

    let state = console.state();
    let mut changed = state.previous.clone();
    assert_eq!(Difference::between(&state.previous, &changed), None);
    changed[1].reads[0].1 = None;
    let difference = Difference::between(&state.previous, &changed).unwrap();
    assert_eq!((difference.index, difference.what), (1, "how its reads go with its rows"));
    changed[1].key += 1;
    changed[1].writes[0].end = PAddr(0);
    let what = Difference::between(&state.previous, &changed).unwrap().what;
    assert_eq!(what, "the key and what is written");
    changed.truncate(1);
    assert_eq!(Difference::between(&state.previous, &changed).unwrap().what, "the number of steps");
}
