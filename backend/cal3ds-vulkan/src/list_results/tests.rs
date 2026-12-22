// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer-policies`: pictures that are kept and put back, by hand and by the repeated lists of the core.

use super::*;
use crate::clear_substitution::tests::{ALL, Bench, DEPTH, DRAW, HEIGHT, TARGET, WIDTH, quad, raw, set_depth};
use crate::depth_first::Mode;
use cal3ds_pica::regs::{CompareFunc, StencilAction};

const WHOLE: Rect<i32> = Rect { left: 0, top: HEIGHT as i32, right: WIDTH as i32, bottom: 0 };
const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];

fn scene(bench: &mut Bench) {
    set_depth(bench.regs(), Some(CompareFunc::ALWAYS));
    bench.draw_quad(ALL, 0.75, RED);
    bench.draw_quad([4, 4, 40, 20], 0.5, GREEN);
}

#[test]
fn a_result_comes_back() {
    for scale in [1.0, 2.0] {
        let Some(mut bench) = Bench::new(Mode::Never, scale) else { return };
        scene(&mut bench);
        let area = Rect { left: 2, top: 30, right: 50, bottom: 3 };
        for (slot, area, depth) in [(0, WHOLE, true), (5, area, true), (6, area, false)] {
            assert!(!bench.gpu.restore(&bench.core.state, slot, &area, depth), "nothing is there");
            assert_eq!(bench.gpu.verify(&bench.core.state, slot, &area), None);
            assert!(bench.gpu.fits(&bench.core.state, slot, &area, depth));
            assert!(bench.gpu.capture(&bench.core.state, slot, &area, depth));
            assert_eq!(bench.gpu.verify(&bench.core.state, slot, &area), Some(0));
        }
        let want = bench.pictures();
        // Over the lower half: 5 rows of guest pixels of the smaller area.
        bench.draw_quad([0, 0, 64, 8], 0.1, [1.0; 4]);
        let pixels = (scale * scale) as u32;
        assert_eq!(bench.gpu.verify(&bench.core.state, 0, &WHOLE), Some(64 * 8 * pixels));
        assert_eq!(bench.gpu.verify(&bench.core.state, 5, &area), Some(48 * 5 * pixels));
        // Not of this size.
        assert_eq!(bench.gpu.verify(&bench.core.state, 5, &WHOLE), None);
        assert!(!bench.gpu.restore(&bench.core.state, 5, &WHOLE, true));
        assert!(!bench.gpu.restore(&bench.core.state, 6, &area, true), "its depth is not kept");

        // The colour alone, and then all.
        let over = bench.pictures();
        assert!(bench.gpu.restore(&bench.core.state, 6, &area, false));
        let part = bench.pictures();
        assert!(part[0] != over[0] && part[0] != want[0] && part[1] == over[1]);
        assert!(bench.gpu.restore(&bench.core.state, 0, &WHOLE, true));
        assert!(bench.pictures() == want);
        // The depth that waits is there for a draw that tests it.
        bench.draw_quad(ALL, 0.1, [1.0; 4]);
        assert!(bench.gpu.restore(&bench.core.state, 0, &WHOLE, true));
        set_depth(bench.regs(), Some(CompareFunc::LESS_THAN));
        bench.draw_quad(ALL, 0.6, RED);
        assert!(bench.read(TARGET) == want[0]);

        bench.gpu.release(0);
        assert!(!bench.gpu.restore(&bench.core.state, 0, &WHOLE, true));
        bench.gpu.release(63);
        // The next picture of a slot takes the place of the one before, of another size.
        assert!(bench.gpu.capture(&bench.core.state, 5, &WHOLE, false));
        assert!(bench.gpu.results.slots[5][1].is_none());
        assert!(!bench.gpu.capture(&bench.core.state, 64, &WHOLE, false));
        let nothing = Rect { right: 0, ..WHOLE };
        assert!(!bench.gpu.capture(&bench.core.state, 7, &nothing, false));
        assert_eq!(bench.gpu.results.told, 1 << 3);
        bench.tick();
        bench.finish();
    }
}

/// 6 MiB, which are read back in stripes.
#[test]
fn a_large_picture_is_compared_whole() {
    let Some(mut bench) = Bench::new(Mode::Never, 4.0) else { return };
    let regs = bench.regs();
    let config = regs.framebuffer.framebuffer_mut();
    config.set_width(240);
    config.set_height_minus_1(399);
    regs.rasterizer.set_viewport_size_x(raw(120.0));
    regs.rasterizer.set_viewport_size_y(raw(200.0));
    let whole = Rect { left: 0, top: 400, right: 240, bottom: 0 };
    bench.draw_quad([0, 0, 240, 400], 0.5, RED);
    assert!(bench.gpu.capture(&bench.core.state, 0, &whole, false));
    assert_eq!(bench.gpu.verify(&bench.core.state, 0, &whole), Some(0));
    for (bottom, sum) in [(0, 10), (390, 20)] {
        bench.draw_quad([0, bottom, 1, bottom + 10], 0.5, GREEN);
        assert_eq!(bench.gpu.verify(&bench.core.state, 0, &whole), Some(sum * 16));
    }
    bench.finish();
}

#[test]
fn there_is_a_budget() {
    let Some(mut bench) = Bench::new(Mode::Never, 10.0) else { return };
    scene(&mut bench);
    let each = u64::from(WIDTH * HEIGHT * 100 * 4 * 2);
    let room = (BUDGET / each) as u32;
    assert!(room < SLOTS as u32);
    for slot in 0..room {
        assert!(bench.gpu.fits(&bench.core.state, slot, &WHOLE, true));
        assert!(bench.gpu.capture(&bench.core.state, slot, &WHOLE, true));
    }
    assert!(!bench.gpu.fits(&bench.core.state, room, &WHOLE, true));
    assert!(!bench.gpu.capture(&bench.core.state, room, &WHOLE, true));
    // The one that is there does not count for its own slot.
    assert!(bench.gpu.fits(&bench.core.state, 0, &WHOLE, true));
    bench.gpu.release(3);
    assert!(bench.gpu.fits(&bench.core.state, room, &WHOLE, true));
    bench.finish();
}

/// Depth that nothing reads is not stored any more after a while. The first list that is to be kept then finds none.
#[test]
fn depth_that_was_not_stored_is_not_kept() {
    let Some(mut bench) = Bench::new(Mode::Never, 1.0) else { return };
    let begin = |bench: &mut Bench| {
        let stencil = bench.regs().framebuffer.output_merger_mut().stencil_test_mut();
        stencil.set_enable(true);
        stencil.set_func(CompareFunc::ALWAYS);
        stencil.set_action_depth_pass(StencilAction::REPLACE);
        stencil.set_write_mask(0xFF);
        scene(bench);
        bench.tick();
    };
    for _ in 0..100 {
        begin(&mut bench);
    }
    assert!(!bench.gpu.capture(&bench.core.state, 0, &WHOLE, true));
    assert_eq!(bench.gpu.results.told, 1 << 7);
    assert!(!bench.gpu.restore(&bench.core.state, 0, &WHOLE, false), "nothing of it is left");
    // From here on it is.
    for _ in 0..3 {
        begin(&mut bench);
        assert!(bench.gpu.capture(&bench.core.state, 0, &WHOLE, true));
    }
    let want = bench.pictures();
    bench.draw_quad(ALL, 0.1, GREEN);
    assert!(bench.pictures() != want);
    assert!(bench.gpu.restore(&bench.core.state, 0, &WHOLE, true));
    assert!(bench.pictures() == want);

    bench.regs().framebuffer.framebuffer_mut().set_depth_buffer_address(0);
    assert!(!bench.gpu.capture(&bench.core.state, 1, &WHOLE, true));
    assert_eq!(bench.gpu.results.told, 1 << 7 | 1 << 1);
    bench.finish();
}

/// A list that sets the registers of the bench and draws a quad, for each quad.
fn list(bench: &mut Bench, quads: u32) -> Vec<u32> {
    let mut list = Vec::new();
    for n in 0..quads {
        let area = if n == 0 { ALL } else { [n * 5, n, n * 5 + 20, n + 12] };
        bench.put_quad(&quad(area, (WIDTH, HEIGHT), 0.9 - n as f32 / 16.0, [n as f32 / 8.0, 1.0, 0.5, 1.0]), n);
        set_depth(bench.regs(), Some(if n == 0 { CompareFunc::ALWAYS } else { CompareFunc::LESS_THAN_OR_EQUAL }));
        // Only what is replaced with its stencil is known before the list.
        let stencil = bench.regs().framebuffer.output_merger_mut().stencil_test_mut();
        stencil.set_enable(n == 0);
        stencil.set_func(CompareFunc::ALWAYS);
        stencil.set_action_depth_pass(StencilAction::REPLACE);
        stencil.set_write_mask(0xFF);
        let words = *bench.regs().words();
        for (first, last) in [(0x40, 0x6F), (0x80, 0x9F), (0xC0, 0xE0), (0xF0, 0xFD), (0x100, 0x13F), (0x200, 0x22A)] {
            list.extend((first..=last).flat_map(|word| [words[word], word as u32 | 0xF << 16]));
        }
        list.extend(DRAW);
    }
    list
}

/// The lists of a game that draws the same again and again, with other pictures in between.
#[test]
fn lists_that_repeat() {
    let run = |keeps: bool| {
        let mut bench = Bench::new(Mode::Never, 2.0)?;
        bench.keeps_results = keeps;
        let list = list(&mut bench, 8);
        let mut pictures = Vec::new();
        let mut repeated = 0;
        for turn in 0..24 {
            bench.send(&list);
            if turn % 5 != 4 {
                pictures.push(bench.pictures());
            }
            if turn % 3 == 0 {
                // Something else goes into the target.
                let other = vec![turn as u8; (WIDTH * HEIGHT * 4) as usize];
                bench.put(TARGET, &other);
                bench.put(DEPTH, &other);
            }
            let figures = bench.core.take_repeat_figures();
            repeated += figures.repeated[0];
            bench.tick();
        }
        bench.finish();
        Some((pictures, repeated))
    };
    let Some((want, never)) = run(false) else { return };
    let (got, repeated) = run(true).unwrap();
    assert!(got == want);
    assert_eq!(never, 0);
    assert!(repeated > 5, "{repeated} were put back");
}
