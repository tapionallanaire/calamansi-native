// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer-policies`: scenes with their depth drawn first, and as they come.

use super::*;
use crate::clear_substitution::tests::{ALL, Bench, DEPTH, HEIGHT, Random, TARGET, WIDTH, set_depth};
use cal3ds_pica::regs::{CompareFunc, StencilAction};
use std::time::Duration;

/// Draws at random, as scenes have them: many solid ones with "less or equal", and between them those that end a run or stay
/// where they are in it.
fn scenes(bench: &mut Bench) -> Vec<[Vec<u8>; 2]> {
    let mut random = Random(17);
    let mut pictures = Vec::new();
    for _ in 0..120 {
        bench.put(TARGET, &vec![random.below(256) as u8; (WIDTH * HEIGHT * 4) as usize]);
        bench.put(DEPTH, &vec![0xFF; (WIDTH * HEIGHT * 4) as usize]);
        for _ in 0..4 + random.below(12) {
            let kind = random.below(14);
            let regs = bench.regs();
            let func = match kind {
                0 => None,
                1 => Some(CompareFunc::LESS_THAN),
                2 => Some(CompareFunc::GREATER_THAN),
                3 => Some(CompareFunc::ALWAYS),
                _ => Some(CompareFunc::LESS_THAN_OR_EQUAL),
            };
            set_depth(regs, func);
            let merger = regs.framebuffer.output_merger_mut();
            // Blended, with and without depth written; one that writes no colour; one that writes some channels.
            merger.set_alphablend_enable(matches!(kind, 4 | 5));
            merger.alpha_blending_mut().0[0] = 0x7676_0000;
            if kind == 5 {
                merger.set_depth_write_enable(false);
            }
            let written = match kind {
                6 => 0,
                7 => 0x700,
                _ => 0xF00,
            };
            merger.set_depth_color_mask(merger.depth_color_mask() & !0xF00 | written);
            let alpha = merger.alpha_test_mut();
            alpha.set_enable(kind == 8);
            alpha.set_func(CompareFunc::GREATER_THAN);
            alpha.set_reference(128);
            let stencil = merger.stencil_test_mut();
            stencil.set_enable(kind == 9 && random.one_in(3));
            stencil.set_func(CompareFunc::ALWAYS);
            stencil.set_action_depth_pass(StencilAction::INVERT);
            stencil.set_write_mask(0xFF);
            let (x, y) = (random.below(WIDTH - 1), random.below(HEIGHT - 1));
            let area = if random.one_in(6) {
                ALL
            } else {
                [x, y, x + 1 + random.below(WIDTH - x), y + 1 + random.below(HEIGHT - y)]
            };
            // Often the very same depth.
            bench.draw_quad(area, random.below(6) as f32 / 8.0, random.colour());
        }
        pictures.push(bench.pictures());
    }
    pictures
}

#[test]
fn depth_first_draws_the_same_picture() {
    let run = |mode| {
        let mut bench = Bench::new(mode, 1.0)?;
        bench.hints = false;
        let pictures = scenes(&mut bench);
        let draws = bench.take_draws();
        bench.finish();
        Some((pictures, draws))
    };
    let Some((want, plain)) = run(Mode::Never) else { return };
    let (got, more) = run(Mode::Always).unwrap();
    for (case, (got, want)) in got.iter().zip(&want).enumerate() {
        assert!(got[0] == want[0], "colour of case {case}");
        assert!(got[1] == want[1], "depth of case {case}");
    }
    assert!(more > plain + plain / 4, "{more} draws with, {plain} without");
}

/// A frame of 14 solid draws after a backdrop, over all. Gives the draws the GPU got and whether they were held.
fn frame(bench: &mut Bench) -> (u32, bool) {
    set_depth(bench.regs(), Some(CompareFunc::LESS_THAN));
    bench.draw_quad(ALL, 0.95, [0.0, 0.0, 1.0, 1.0]);
    let held = !bench.gpu.runtime.gfx.depth_first.held.is_empty();
    set_depth(bench.regs(), Some(CompareFunc::LESS_THAN_OR_EQUAL));
    for n in 0..14 {
        bench.draw_quad([n, 0, 40 + n, 30], 0.9 - n as f32 / 32.0, [n as f32 / 14.0, 1.0, 0.0, 1.0]);
    }
    let draws = bench.take_draws();
    bench.tick();
    (draws, held)
}

#[test]
fn it_is_kept_where_it_pays() {
    let Some(mut bench) = Bench::new(Mode::ByTurns, 1.0) else { return };
    bench.hints = false;
    // Its pipelines are built in the background. Until they are there it is drawn as it is.
    bench.gpu.runtime.gfx.depth_first.forced = Some(Mode::Always);
    let start = std::time::Instant::now();
    while frame(&mut bench) != (15 + 14, true) {
        assert!(start.elapsed().as_secs() < 60, "the pipelines never came");
    }
    bench.gpu.runtime.gfx.depth_first.forced = Some(Mode::ByTurns);
    bench.gpu.runtime.gfx.depth_first.reset();
    for number in 1..=400u32 {
        let (draws, held) = frame(&mut bench);
        // The times that the GPU would tell. None are told while the target is new.
        let on = match number {
            ..=180 => false,
            181..=212 => matches!((number - 181) / 8, 0 | 3),
            _ => true,
        };
        assert_eq!((draws, held), if on { (15 + 14, true) } else { (15, false) }, "frame {number}");
        let gfx = &mut bench.gpu.runtime.gfx;
        for target in gfx.depth_first.policy.framebuffers() {
            gfx.depth_first.policy.note_pass_time(target, on, Duration::from_millis(if on { 5 } else { 6 }), 1);
        }
    }
    // Nothing is known of it anymore.
    bench.gpu.runtime.gfx.depth_first.reset();
    assert_eq!(frame(&mut bench), (15, false));
    bench.finish();
}

#[test]
fn only_passes_of_one_kind_are_counted() {
    let mut first = DepthFirst::default();
    let framebuffer = vk::Framebuffer::from_raw(7);
    for at in 1..=181 {
        first.policy.target(framebuffer, [0; 4], at);
    }
    let mut sum = PassSum { time: Duration::from_millis(1), passes: 3, ..Default::default() };
    sum.target.framebuffer = framebuffer;
    for mode in [0, 1, 1, 2, 3] {
        sum.target.depth_first = mode;
        first.note_pass_time(&sum);
    }
    assert_eq!(first.policy.passes(framebuffer), (3, 6));
    assert!(first.is_empty());
}

/// Another driver than the app's own has hung with it.
#[test]
fn it_is_off_where_the_driver_is_not_known_to_bear_it() {
    let mode = |by_default| DepthFirst::default().mode(&DepthFirstFacts { by_default, ..Default::default() });
    assert_eq!((mode(false), mode(true)), (Mode::Never, Mode::ByTurns));
}
