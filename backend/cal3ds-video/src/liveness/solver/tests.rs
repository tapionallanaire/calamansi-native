// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-liveness`: tests of the solver: those of the C++, and comparisons with models that keep
//! every byte or row on its own.

use super::super::memory_ranges::{LayoutKind, make_layout};
use super::super::test_random::Random;
use super::*;

fn range(start: u32, end: u32) -> MemoryRange {
    MemoryRange::new(PAddr(start), PAddr(end), 0)
}
fn look<'a>(solver: &'a mut Solver, frame: &[Step], shown: &[ShownPlace]) -> Look<'a> {
    let hash = Solver::hash_steps(frame);
    solver.look(frame, hash, frame, hash, shown).expect("settles")
}
fn outcome(look: &Look<'_>, key: u64) -> Outcome {
    *look.outcomes.iter().find(|outcome| outcome.key == key).expect("the key was in the frames")
}
fn needed(look: &Look<'_>, keys: &[u64]) -> Vec<bool> {
    keys.iter().map(|&key| outcome(look, key).needed).collect()
}

fn write_colour(key: u64, target: MemoryRange) -> Step {
    let writes = [target, MemoryRange::default(), MemoryRange::default()];
    Step { key, writes, replaces: true, renews: true, ..Default::default() }
}
fn transfer(key: u64, source: MemoryRange, target: MemoryRange, shown: bool) -> Step {
    let reads = vec![(source, Some(Link::Whole))];
    let base = write_colour(key, target);
    Step { kind: StepKind::Transfer, reads, shown, is_image: true, renews: false, ..base }
}

#[test]
fn unseen_eye_goes_and_a_shadow_map_stays_for_later() {
    const BYTES: u32 = 240 * 400 * 4;
    let [left, right, shadow, show_left, show_right] =
        [0x18000000, 0x18080000, 0x18100000, 0x18200000, 0x18280000].map(|start| range(start, start + BYTES));
    let shown = [(show_left, 1)];
    let frame = [
        write_colour(10, MemoryRange { end: shadow.start.offset(0x10000), ..shadow }),
        write_colour(20, left),
        transfer(21, left, show_left, true),
        write_colour(30, right),
        transfer(31, right, show_right, false),
    ];
    let mut solver = Solver::default();
    let first = look(&mut solver, &frame, &shown);
    assert!(!first.from_cache);
    assert_eq!(needed(&first, &[20, 21, 30, 31]), [true, true, false, false]);
    assert!(!outcome(&first, 20).kept_for_later);
    assert_eq!(outcome(&first, 10), Outcome { key: 10, needed: true, kept_for_later: true });
    assert_eq!(first.needed.len(), 10);
    let outcomes = first.outcomes.to_vec();
    assert_eq!((solver.looks_made(), solver.looks_repeated()), (1, 0));

    let second = look(&mut solver, &frame, &shown);
    assert!(second.from_cache);
    assert_eq!(second.outcomes, outcomes);
    assert_eq!((solver.looks_made(), solver.looks_repeated()), (1, 1));
    assert_eq!(solver.solve(&frame, &frame, &shown), Some(vec![true, true, true, false, false]));
    solver.reset();
    assert!(!look(&mut solver, &frame, &shown).from_cache);
}

const ROW_BYTES: u32 = 1024;
fn rows_draw(key: u64, start: u32, rows: (u32, u32)) -> Step {
    let mut step = write_colour(key, range(start + rows.0 * ROW_BYTES, start + rows.1 * ROW_BYTES));
    step.rows = rows;
    step.buffer_start[0] = PAddr(start);
    step.row_bytes[0] = ROW_BYTES;
    step
}
fn mapped(scale: f32, offset: f32, row_bytes: u32, rows: u32, edge: Edge) -> Link {
    Link::Mapped { buffer: 0, scale, offset, row_bytes, rows, edge }
}

#[test]
fn both_eyes_in_one_buffer_are_followed_by_rows() {
    const BOTH: u32 = 0x18000000;
    let both = range(BOTH, BOTH + 80 * ROW_BYTES);
    let link = Some(mapped(1.0, 0.0, ROW_BYTES, 80, Edge::Stops));
    let mut post = rows_draw(102, 0x18040000, (0, 40));
    post.reads = vec![(both, link)];
    post.shown = true;
    post.is_image = true;
    let unseen = range(BOTH + 40 * ROW_BYTES, BOTH + 80 * ROW_BYTES);
    let frame = [
        rows_draw(100, BOTH, (0, 40)),
        rows_draw(101, BOTH, (40, 80)),
        post,
        transfer(103, unseen, range(0x18100000, 0x18100000 + 40 * ROW_BYTES), false),
    ];
    assert_eq!(needed(&look(&mut Solver::default(), &frame, &[]), &[100, 101]), [true, false]);

    let post = &frame[2];
    let mut stale = MemoryRanges::default();
    stale.add(unseen);
    assert_eq!(post.stale_rows(&stale), None);
    stale.clear();
    stale.add(range(BOTH, BOTH + 16 * ROW_BYTES));
    assert_eq!(post.stale_rows(&stale), Some(StaleRows { first: 0, last: 16, read: &both }));

    // One transfer sends both to the memory of the screen, but only the first half is on display.
    let target = 0x18200000;
    let mut send = rows_draw(104, target, (0, 80));
    send.kind = StepKind::Transfer;
    send.reads = vec![(both, link)];
    send.shown = true;
    send.is_image = true;
    let place = (range(target, target + 40 * ROW_BYTES), 1);
    let frame = [rows_draw(100, BOTH, (0, 40)), rows_draw(101, BOTH, (40, 80)), send];
    let mut solver = Solver::default();
    assert_eq!(needed(&look(&mut solver, &frame, &[place]), &[100, 101, 104]), [true, false, true]);
}

#[test]
fn a_copy_over_the_same_lines_replaces_the_one_before() {
    // Castlevania
    const SCRATCH: u32 = 0x18300000;
    let scratch = range(SCRATCH, SCRATCH + 4 * 256);
    let lines = LinePattern { origin: PAddr(SCRATCH), line: 240, gap: 16 };
    let copy = |key, is_image| Step {
        kind: StepKind::Copy,
        lines,
        is_image,
        replaces: false,
        renews: false,
        ..write_colour(key, scratch)
    };
    let mut consumer = transfer(202, scratch, range(0x18400000, 0x18401000), true);
    consumer.replaces = false;
    let frame = [copy(200, true), copy(201, false), consumer];
    assert_eq!(needed(&look(&mut Solver::default(), &frame, &[]), &[200, 201]), [false, true]);
}

mod shared_depth {
    use super::*;

    const DEPTH: PAddr = PAddr(0x18300000);
    const BOTTOM: PAddr = PAddr(0x18000000);
    const LEFT: PAddr = PAddr(0x181DF000);
    const RIGHT: PAddr = PAddr(0x1825F000);
    const SHOW_BOTTOM: PAddr = PAddr(0x18400000);
    const SHOW_LEFT: PAddr = PAddr(0x18480000);
    const SHOW_RIGHT: PAddr = PAddr(0x18500000);
    const BYTES: u32 = 240 * 4;
    const COLOUR_LAYOUT: MemoryLayout = make_layout(LayoutKind::Colour, 240, 32);

    #[derive(Clone, Copy, PartialEq)]
    enum Stencil {
        Unused,
        Read,
        Written,
        Replaced,
    }
    fn draw(key: u64, colour: PAddr, rows: (u32, u32), clears: bool, stencil: Stencil) -> Step {
        let mut step = Step { key, rows, replaces: clears, renews: clears, ..Default::default() };
        step.replaces_depth = clears;
        step.replaces_stencil = stencil == Stencil::Replaced;
        step.buffer_start = [colour, DEPTH, DEPTH];
        step.row_bytes = [BYTES; 3];
        step.buffer_layout =
            [COLOUR_LAYOUT, make_layout(LayoutKind::Depth, 240, 32), make_layout(LayoutKind::Stencil, 240, 32)];
        let part = [0, 1, 2].map(|buffer| step.rows_of(buffer, rows.0, rows.1));
        step.writes[..2].copy_from_slice(&part[..2]);
        if matches!(stencil, Stencil::Written | Stencil::Replaced) {
            step.writes[2] = part[2];
        }
        for (buffer, &part) in part.iter().enumerate() {
            let read = if buffer < 2 { !clears } else { matches!(stencil, Stencil::Read | Stencil::Written) };
            if read {
                step.reads.push((part, Some(Link::Rows { buffer: buffer as u8 })));
            }
        }
        step
    }
    fn send(key: u64, source: PAddr, target: PAddr, rows: (u32, u32), shown: bool) -> Step {
        let source = MemoryRange::new(source.offset(rows.0 * BYTES), source.offset(rows.1 * BYTES), COLOUR_LAYOUT);
        transfer(key, source, MemoryRange::new(target, target.offset((rows.1 - rows.0) * BYTES), 0), shown)
    }
    fn places() -> [ShownPlace; 2] {
        [
            (MemoryRange::new(SHOW_BOTTOM, SHOW_BOTTOM.offset(320 * BYTES), 0), 1),
            (MemoryRange::new(SHOW_LEFT, SHOW_LEFT.offset(400 * BYTES), 0), 1),
        ]
    }

    #[test]
    fn clearing_depth_alone_frees_the_other_eye() {
        // Nintendogs + Cats: the bottom screen uses stencil, the eyes clear depth only
        let (bottom, eye) = ((96, 416), (16, 416));
        let frame = [
            draw(1, BOTTOM, bottom, true, Stencil::Replaced),
            draw(2, BOTTOM, bottom, false, Stencil::Written),
            send(3, BOTTOM, SHOW_BOTTOM, bottom, true),
            draw(10, LEFT, eye, true, Stencil::Unused),
            draw(11, LEFT, eye, false, Stencil::Unused),
            send(12, LEFT, SHOW_LEFT, eye, true),
            draw(20, RIGHT, eye, true, Stencil::Unused),
            draw(21, RIGHT, eye, false, Stencil::Unused),
            send(22, RIGHT, SHOW_RIGHT, eye, false),
        ];
        let mut solver = Solver::default();
        let found = look(&mut solver, &frame, &places());
        assert_eq!(needed(&found, &[1, 2, 10, 11, 20, 21, 22]), [true, true, true, true, false, false, false]);
    }

    #[test]
    fn clearing_depth_alone_keeps_the_stencil_that_is_read() {
        let eye = (16, 416);
        let frame = [
            draw(10, LEFT, eye, true, Stencil::Unused),
            draw(11, LEFT, eye, false, Stencil::Read),
            send(12, LEFT, SHOW_LEFT, eye, true),
            draw(20, RIGHT, eye, true, Stencil::Written),
            send(22, RIGHT, SHOW_RIGHT, eye, false),
        ];
        let mut solver = Solver::default();
        let found = look(&mut solver, &frame, &places());
        assert_eq!(needed(&found, &[10, 11, 20, 22]), [true, true, true, false]);
    }
}

#[test]
fn kept_for_later_takes_its_sources_along_but_no_fill_that_is_filled_again() {
    let [a, b, c, d] = [0x1000, 0x2000, 0x3000, 0x4000].map(|start| range(start, start + 0x100));
    let fill = |key, target| Step { kind: StepKind::Fill, ..write_colour(key, target) };
    let copy = |key, source, target| Step { is_image: false, ..transfer(key, source, target, false) };
    let frame = [
        fill(1, a),
        fill(2, a),
        // `copy` 3 is read by draw 4, which is kept; copy 5 is read by nothing
        copy(3, b, c),
        Step { reads: vec![(c, None)], ..write_colour(4, d) },
        copy(5, b, range(0x5000, 0x5100)),
    ];
    let mut solver = Solver::default();
    let found = look(&mut solver, &frame, &[]);
    assert_eq!(needed(&found, &[1, 2, 3, 4, 5]), [false, true, true, true, false]);
    assert!([2, 3, 4].iter().all(|&key| outcome(&found, key).kept_for_later));
    assert!(!outcome(&found, 1).kept_for_later && !outcome(&found, 5).kept_for_later);
}

#[test]
fn equal_hashes_do_not_make_steps_equal() {
    let shown = Step { shown: true, reads: vec![(range(0x100, 0x200), None)], ..write_colour(3, range(0, 0x10)) };
    let other = Step { reads: vec![(range(0x200, 0x300), None)], ..shown.clone() };
    let is_image = true;
    let first = Step { is_image, ..write_colour(1, range(0x100, 0x200)) };
    let second = Step { is_image, ..write_colour(2, range(0x200, 0x300)) };
    let one = [first.clone(), second.clone(), shown];
    let two = [first, second, other];
    assert_eq!(Solver::hash_steps(&one), Solver::hash_steps(&two));
    let mut solver = Solver::default();
    assert_eq!(needed(&look(&mut solver, &one, &[]), &[1, 2]), [true, false]);
    let found = look(&mut solver, &two, &[]);
    assert!(!found.from_cache);
    assert_eq!(needed(&found, &[1, 2]), [false, true]);
}

#[test]
fn keeps_four_looks_and_fewer_when_none_comes_again() {
    let frame = |key| [write_colour(key, range(0, 0x100))];
    let mut solver = Solver::default();
    for key in 0..4 {
        look(&mut solver, &frame(key), &[]);
    }
    assert!((0..4).all(|key| look(&mut solver, &frame(key), &[]).from_cache));
    look(&mut solver, &frame(4), &[]);
    assert!(!solver.kept_looks.iter().any(|kept| kept.before == frame(0)));
    // That was the first look in a row without luck. 32 are kept, then the 40th.
    for key in 5..45 {
        look(&mut solver, &frame(key), &[]);
        let kept = solver.kept_looks.iter().any(|kept| kept.before == frame(key));
        let in_a_row = key - 3;
        assert_eq!(kept, in_a_row <= 32 || in_a_row == 40, "{in_a_row}");
    }
}

#[test]
fn the_hash_is_that_of_the_cpp() {
    // Computed apart from this code, with Python's integers
    assert_eq!(mix_hash(0, 0), HASH_OF_ZERO);
    assert_eq!(mix_hash(0x0123_4567_89AB_CDEF, 0xFEDC_BA98_7654_3210), HASH_OF_PAIR);
}
const HASH_OF_ZERO: u64 = 0xD674_11C5_C06E_57A5;
const HASH_OF_PAIR: u64 = 0x5FD1_A6F4_CC5A_6164;

const SIZE: usize = 48;
const LAYOUTS: [MemoryLayout; 6] = [
    0,
    make_layout(LayoutKind::Colour, 8, 32),
    make_layout(LayoutKind::Colour, 16, 32),
    make_layout(LayoutKind::Depth, 8, 32),
    make_layout(LayoutKind::Stencil, 8, 32),
    make_layout(LayoutKind::Texture, 8, 32),
];
fn random_range(random: &mut Random, layout: MemoryLayout) -> MemoryRange {
    let start = random.below(SIZE as u32 / 4) * 4;
    let length = (random.below(4) + 1) * 4;
    MemoryRange { layout, ..range(start, (start + length).min(SIZE as u32)) }
}
fn go_back(frames: &Frames<'_>, images: bool) -> Option<Vec<bool>> {
    let mut found = Vec::new();
    frames.go_back(&[], images, &mut MemoryRanges::default(), &mut MemoryRanges::default(), &mut found).then_some(found)
}

/// Which bytes of which layout are read later, each on its own.
type Bytes = [[bool; SIZE]; LAYOUTS.len()];
fn bytes_of(range: &MemoryRange) -> std::ops::Range<usize> {
    range.start.0 as usize..range.end.0 as usize
}
/// The solver written the obvious way: `written` says which bytes of its colour range a step writes.
fn model(frames: &Frames<'_>, images: bool) -> Vec<bool> {
    let written = |step: &Step, byte: usize| {
        let LinePattern { origin, line, gap } = step.lines;
        line == 0 || (byte as u32 + 64 * (line + gap) - origin.0) % (line + gap) < line
    };
    let mut live: Bytes = [[false; SIZE]; LAYOUTS.len()];
    let mut found = vec![false; frames.len()];
    for _ in 0..64 {
        let before = live;
        for index in (0..frames.len()).rev() {
            let step = frames.step(index);
            let read_later = |write: &MemoryRange, colour: bool| {
                bytes_of(write).any(|byte| {
                    (!colour || written(step, byte))
                        && LAYOUTS
                            .iter()
                            .zip(&live)
                            .any(|(&layout, bytes)| bytes[byte] && write.same_image(&MemoryRange { layout, ..*write }))
                })
            };
            found[index] = (if images { step.is_image } else { step.shown })
                || read_later(&step.writes[0], true)
                || read_later(&step.writes[1], false)
                || read_later(&step.writes[2], false);
            if !found[index] {
                continue;
            }
            if step.replaces || step.lines.line != 0 {
                for byte in bytes_of(&step.writes[0]).filter(|&byte| step.replaces || written(step, byte)) {
                    live.iter_mut().for_each(|bytes| bytes[byte] = false);
                }
            }
            for (read, _) in &step.reads {
                let layout = LAYOUTS.iter().position(|&layout| layout == read.layout).unwrap();
                live[layout][bytes_of(read)].fill(true);
            }
        }
        if live == before {
            return found;
        }
    }
    panic!("the model does not settle");
}
#[test]
fn matches_a_model_of_every_byte() {
    let mut random = Random(2);
    let mut settled = 0;
    let mut left_out = 0;
    for round in 0..4000 {
        let with_lines = round % 2 == 1;
        let mut frame = |steps: u32| -> Vec<Step> {
            (0..steps)
                .map(|index| {
                    let layout = |random: &mut Random| LAYOUTS[random.below(LAYOUTS.len() as u32) as usize];
                    let target = layout(&mut random);
                    let mut step = write_colour(index.into(), random_range(&mut random, target));
                    step.replaces = random.one_in(2);
                    step.shown = random.one_in(6);
                    step.is_image = step.shown || random.one_in(4);
                    if random.one_in(3) {
                        step.writes[1] = random_range(&mut random, LAYOUTS[3]);
                    }
                    if random.one_in(3) {
                        step.writes[2] = random_range(&mut random, LAYOUTS[4]);
                    }
                    if with_lines && random.one_in(2) {
                        step.replaces = false;
                        step.lines = LinePattern { origin: step.writes[0].start, line: 3, gap: 1 };
                    }
                    for _ in 0..random.below(3) {
                        let read = layout(&mut random);
                        step.reads.push((random_range(&mut random, read), None));
                    }
                    step
                })
                .collect()
        };
        let (previous, current) = (frame(5), frame(5));
        let frames = Frames { previous: &previous, current: &current };
        for images in [false, true] {
            let Some(found) = go_back(&frames, images) else { continue };
            settled += 1;
            let expected = model(&frames, images);
            left_out += found.iter().filter(|&&found| !found).count();
            if with_lines {
                // Gaps are kept as whole pieces, so more may be needed, never less
                let safe = found.iter().zip(&expected).all(|(&found, &expected)| found || !expected);
                assert!(safe, "{found:?} {expected:?}\n{previous:#?}\n{current:#?}");
            } else {
                assert_eq!(found, expected, "{previous:#?}\n{current:#?}");
            }
        }
    }
    assert!(settled > 7000 && left_out > 7000, "{settled} {left_out}");
}

/// Rows of the texture that row `row` of the target takes from. Left out: what lies up to a row past an edge
/// that repeats or mirrors, which counts as inside by design.
fn sampled_rows(link: &Link, row: u32) -> Vec<u32> {
    let Link::Mapped { scale, offset, rows, edge, .. } = *link else { panic!("not mapped") };
    let height = rows as f32;
    [0.25, 0.5, 0.75]
        .into_iter()
        .filter_map(|part| {
            let at = scale * (row as f32 + part) + offset;
            if edge == Edge::Stops {
                return Some(at.clamp(0.0, height - 1.0) as u32);
            }
            if (-1.0..0.0).contains(&at) || (height..=height + 1.0).contains(&at) {
                return None;
            }
            let turn = (at / height).floor();
            let inside = at - turn * height;
            let mirrored = edge == Edge::Mirrors && turn.rem_euclid(2.0) == 1.0;
            Some(if mirrored { height - inside } else { inside }.min(height - 1.0) as u32)
        })
        .collect()
}
fn random_link(random: &mut Random, rows: u32) -> Link {
    let scale = [0.25, 0.5, 1.0, 2.0, -0.25, -0.5, -1.0, -2.0][random.below(8) as usize];
    let offset = random.below(160) as f32 / 2.0 - 40.0;
    let edge = [Edge::Stops, Edge::Repeats, Edge::Mirrors][random.below(3) as usize];
    mapped(scale, offset, 4, rows, edge)
}

#[test]
fn rows_of_textures_are_followed_both_ways() {
    let mut random = Random(3);
    let (mut parts, mut none) = (0, 0);
    for _ in 0..20_000 {
        let texture_rows = (random.below(4) + 1) * 8;
        let texture = range(0x1000, 0x1000 + texture_rows * 4);
        let link = random_link(&mut random, texture_rows);
        let first = random.below(4) * 8;
        let last = first + (random.below(4) + 1) * 8;
        let step = Step { rows: (first, last), reads: vec![(texture, Some(link))], ..Default::default() };
        let row_range = |row: u32| range(0x1000 + row * 4, 0x1004 + row * 4);

        let mut live = MemoryRanges::default();
        step.add_reads_for(first, last, &mut live);
        assert!(live.iter().all(|piece| piece.start >= texture.start && piece.end <= texture.end));
        parts += usize::from(live.hull(&texture) != texture);

        let mut stale = MemoryRanges::default();
        let stale_row = random.below(texture_rows);
        stale.add(row_range(stale_row));
        let found = step.stale_rows(&stale);
        none += usize::from(found.is_none());
        for row in first..last {
            for sampled in sampled_rows(&link, row) {
                assert!(live.intersects(&row_range(sampled)), "{link:?} row {row} takes {sampled}: {live:?}");
                let covered = found.is_some_and(|found| (found.first..found.last).contains(&row));
                assert!(sampled != stale_row || covered, "{link:?} row {row} takes stale {sampled}: {found:?}");
            }
        }
    }
    assert!(parts > 2000 && none > 2000, "{parts} {none}");
}

#[test]
fn rows_needed_by_a_model_of_every_row_are_found() {
    const ROWS: u32 = 64;
    let mut random = Random(4);
    let (mut settled, mut left_out) = (0, 0);
    for _ in 0..3000 {
        let mut frame = || -> Vec<Step> {
            (0..5)
                .map(|_| {
                    let start = random.below(5) * 8;
                    let first = random.below(2) * 8;
                    let rows = (first, first + (random.below(2) + 1) * 8);
                    let mut step = Step { rows, shown: random.one_in(6), ..Default::default() };
                    step.buffer_start[0] = PAddr(start * 4);
                    step.row_bytes[0] = 4;
                    step.writes[0] = step.rows_of(0, rows.0, rows.1);
                    step.replaces = random.one_in(2);
                    if !step.replaces {
                        step.reads.push((step.writes[0], Some(Link::Rows { buffer: 0 })));
                    }
                    let texture_rows = (random.below(3) + 1) * 8;
                    let texture = random.below(5) * 8;
                    let link = random_link(&mut random, texture_rows);
                    step.reads.push((range(texture * 4, (texture + texture_rows) * 4), Some(link)));
                    step
                })
                .collect()
        };
        let (previous, current) = (frame(), frame());
        let frames = Frames { previous: &previous, current: &current };
        let Some(found) = go_back(&frames, false) else { continue };
        settled += 1;
        left_out += found.iter().filter(|&&found| !found).count();

        let mut live = [false; ROWS as usize];
        let mut expected = vec![false; frames.len()];
        for round in 0.. {
            assert!(round < 64);
            let before = live;
            for index in (0..frames.len()).rev() {
                let step = frames.step(index);
                let base = step.buffer_start[0].0 / 4;
                let rows: Vec<u32> =
                    (step.rows.0..step.rows.1).filter(|row| step.shown || live[(base + row) as usize]).collect();
                expected[index] = !rows.is_empty();
                if step.replaces {
                    rows.iter().for_each(|row| live[(base + row) as usize] = false);
                }
                for (read, link) in &step.reads {
                    let link = link.unwrap();
                    for &row in &rows {
                        if matches!(link, Link::Rows { .. }) {
                            live[(base + row) as usize] = true;
                        } else {
                            for sampled in sampled_rows(&link, row) {
                                live[(read.start.0 / 4 + sampled) as usize] = true;
                            }
                        }
                    }
                }
            }
            if live == before {
                break;
            }
        }
        let safe = found.iter().zip(&expected).all(|(&found, &expected)| found || !expected);
        assert!(safe, "{found:?} {expected:?}\n{previous:#?}\n{current:#?}");
    }
    assert!(settled > 2500 && left_out > 3000, "{settled} {left_out}");
}
