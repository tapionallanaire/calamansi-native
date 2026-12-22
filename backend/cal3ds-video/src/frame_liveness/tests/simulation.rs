// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-liveness`: made-up games on a model of the GPU, once with all work done and once with what the rule
//! leaves out missing. What gets on display or to the game has to be the same.

use super::*;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

/// A row of tiles of 240 columns with 4 bytes each: the model has one value for it.
const ROW: u32 = 240 * 8 * 4;
const ROWS: u32 = 50;
const SCRATCH: u32 = 0x1850_0000;
const BUFFERS: [u32; 4] = [LEFT, RIGHT, 0x1830_0000, 0x1840_0000];

struct Random(u64);
impl Random {
    fn below(&mut self, limit: u32) -> u32 {
        self.0 = self.0.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
        ((self.0 >> 33) % u64::from(limit)) as u32
    }
    fn one_in(&mut self, n: u32) -> bool {
        self.below(n) == 0
    }
    fn buffer(&mut self) -> u32 {
        BUFFERS[self.below(4) as usize]
    }
}

#[derive(Clone, Copy, Debug)]
enum Texture {
    None,
    /// Any row may take from any other.
    Whole(u32),
    /// Row for row, or upside down.
    Rows(u32, bool),
}
/// What a draw does with the depth or stencil values.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Use {
    None,
    Test,
    Write,
    Renew,
}
#[derive(Clone, Copy, Debug)]
enum Work {
    Fill(u32),
    /// Rows of tiles, counted as they are in memory.
    Draw {
        target: u32,
        rows: (u32, u32),
        texture: Texture,
        depth: Use,
        stencil: Use,
        replaces: bool,
    },
    /// From some rows into the buffer on, to the screens: 0 left, 1 right, 2 bottom.
    Send(u32, u32, usize),
    Copy(u32, u32),
    GameReads(u32),
}

fn random_game(random: &mut Random) -> Vec<Work> {
    let mut game = Vec::new();
    let screens = 2 + random.below(2) as usize;
    for screen in 0..screens {
        for _ in 0..1 + random.below(6) {
            let to_depth = random.one_in(4);
            let rows = [(0, 50), (0, 50), (0, 25), (25, 50)][random.below(4) as usize];
            let depth = [Use::None, Use::None, Use::Test, Use::Write, Use::Renew][random.below(5) as usize];
            let stencil = match depth {
                Use::None => Use::None,
                _ => [Use::None, Use::None, Use::Test, Use::Write, Use::Renew][random.below(5) as usize],
            };
            let texture = match random.below(4) {
                0 => Texture::Whole(random.buffer()),
                1 => Texture::Rows(random.buffer(), random.one_in(2)),
                _ => Texture::None,
            };
            let work = match random.below(8) {
                0 | 1 => Work::Fill(if to_depth { DEPTH } else { random.buffer() }),
                2 => Work::Copy(random.buffer(), random.buffer()),
                3 if random.one_in(8) => {
                    // What reads the same memory right before would be taken to be what fetches it.
                    game.push(Work::Fill(SCRATCH));
                    Work::GameReads(random.buffer())
                }
                _ => Work::Draw {
                    target: random.buffer(),
                    rows,
                    texture,
                    depth,
                    stencil,
                    // Of all of it, or nothing is known of the rows of its viewport
                    replaces: random.one_in(3),
                },
            };
            game.push(work);
        }
        let from = random.buffer();
        game.push(Work::Send(from, if random.one_in(4) { 5 } else { 0 }, screen));
    }
    game
}

#[derive(Clone, Default)]
struct Memory {
    colour: HashMap<u32, u64>,
    depth: HashMap<u32, u64>,
    stencil: HashMap<u32, u64>,
}
fn hash(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}
impl Memory {
    fn colour(&self, start: u32, row: u32) -> u64 {
        self.colour.get(&(start + row * ROW)).copied().unwrap_or(0)
    }
    fn image(&self, start: u32, rows: u32) -> u64 {
        hash((0..rows).map(|row| self.colour(start, row)).collect::<Vec<_>>())
    }
    /// `index`: another draw gives other pixels.
    fn run(&mut self, index: usize, work: Work, buffer: usize) {
        match work {
            Work::Fill(start) => {
                for row in 0..ROWS {
                    for memory in [&mut self.colour, &mut self.depth, &mut self.stencil] {
                        memory.insert(start + row * ROW, hash(index));
                    }
                }
            }
            Work::Copy(from, to) => {
                let rows: Vec<u64> = (0..ROWS).map(|row| self.colour(from, row)).collect();
                self.put(to, rows);
            }
            Work::Send(from, first, screen) => {
                let count = if screen == 2 { 40 } else { ROWS };
                let rows = (first..first + count).map(|row| self.colour(from, row)).collect();
                self.put(screen_address(screen, buffer), rows);
            }
            Work::Draw { target, rows, texture, depth, stencil, replaces } => {
                let before = self.clone();
                for row in rows.0..rows.1 {
                    let sampled = match texture {
                        Texture::None => 0,
                        Texture::Whole(start) => before.image(start, ROWS),
                        Texture::Rows(start, false) => before.colour(start, row),
                        Texture::Rows(start, true) => before.colour(start, ROWS - 1 - row),
                    };
                    let at = DEPTH + row * ROW;
                    let old = |memory: &HashMap<u32, u64>, uses: Use| match uses {
                        Use::Test | Use::Write => memory.get(&at).copied().unwrap_or(0),
                        Use::None | Use::Renew => 0,
                    };
                    let inputs = (index, sampled, old(&before.depth, depth), old(&before.stencil, stencil));
                    let under = if replaces { 0 } else { before.colour(target, row) };
                    self.colour.insert(target + row * ROW, hash((inputs, under)));
                    for (memory, uses) in [(&mut self.depth, depth), (&mut self.stencil, stencil)] {
                        if matches!(uses, Use::Write | Use::Renew) {
                            memory.insert(at, hash((inputs, 1)));
                        }
                    }
                }
            }
            Work::GameReads(_) => {}
        }
    }
    fn put(&mut self, start: u32, rows: Vec<u64>) {
        for (row, value) in (0..).zip(rows) {
            self.colour.insert(start + row * ROW, value);
        }
    }
}
fn screen_address(screen: usize, buffer: usize) -> u32 {
    [SHOW_LEFT[buffer], SHOW_RIGHT[buffer], SHOW_BOTTOM][screen]
}

/// Tells the rule of it. False if it is left out.
fn ask(console: &mut Console, work: Work, buffer: usize) -> bool {
    match work {
        Work::Fill(start) => console.fill(&fill(start, start + ROWS * ROW)),
        Work::Copy(from, to) => console.transfer(&copy(from, to, ROWS * ROW)),
        Work::Send(from, first, screen) => {
            let rows = if screen == 2 { 320 } else { 400 };
            console.transfer(&transfer(from + first * ROW, screen_address(screen, buffer), rows))
        }
        Work::GameReads(start) => {
            console.liveness.note_guest_read(PAddr(start), 0x100);
            true
        }
        Work::Draw { target, rows, texture, depth, stencil, replaces } => {
            // From the bottom up
            let mut facts = draw(target, 400, (400 - rows.1 * 8, 400 - rows.0 * 8));
            if depth != Use::None {
                facts = with_depth(facts, DEPTH, depth != Use::Test);
            }
            if stencil != Use::None {
                let framebuffer = &mut facts.regs.framebuffer;
                framebuffer.output_merger_mut().stencil_test_mut().set_enable(true);
                // One switch forbids writes to both.
                framebuffer.framebuffer_mut().set_allow_depth_stencil_write(3);
                framebuffer.output_merger_mut().set_depth_write_enable(matches!(depth, Use::Write | Use::Renew));
            }
            match texture {
                Texture::None => {}
                Texture::Whole(start) => facts = with_texture(facts, start, 400),
                Texture::Rows(start, flipped) => {
                    facts = with_texture(facts, start, 400);
                    facts.regs.pipeline.set_num_vertices(4);
                    let line = if flipped { (-1.0 / 400.0, 1.0) } else { (1.0 / 400.0, 0.0) };
                    facts.texture_rows = Some(DrawTextureRows { units: [Some(line), None, None], span: None });
                }
            }
            facts.overwrites_colour = replaces;
            facts.overwrites_depth = depth == Use::Renew && stencil == Use::Renew;
            facts.overwrites_depth_values = depth == Use::Renew;
            facts.covers_viewport = replaces || depth == Use::Renew;
            // What does not replace its target blends, or a quad that covers it would be taken to.
            facts.regs.framebuffer.output_merger_mut().set_alphablend_enable(!replaces);
            console.draw(facts)
        }
    }
}

/// Plays frames of a game. False if something wrong got on display or to the game, which must not happen without the
/// rule knowing.
fn play(console: &mut Console, memories: &mut [Memory; 2], game: &[Work], frames: usize, left_out: &mut u32) -> bool {
    let guesses = console.wrong_guesses();
    let [reference, memory] = memories;
    for frame in 0..frames {
        let buffer = frame % 2;
        let mut same = true;
        for (index, &work) in game.iter().enumerate() {
            reference.run(index, work, buffer);
            if ask(console, work, buffer) {
                memory.run(index, work, buffer);
            } else {
                *left_out += 1;
            }
            if let Work::GameReads(start) = work {
                same &= memory.colour(start, 0) == reference.colour(start, 0);
            }
        }
        console.swap(buffer);
        console.vblank();
        for (screen, rows) in [(0, 50), (2, 40)] {
            let start = screen_address(screen, buffer);
            same &= memory.image(start, rows) == reference.image(start, rows);
        }
        if !same {
            assert_ne!(console.wrong_guesses(), guesses, "frame {frame} is wrong and nobody knows: {game:#?}");
            return false;
        }
    }
    true
}

#[test]
fn what_is_left_out_is_never_seen() {
    let mut random = Random(2026);
    let mut left_out = 0;
    let mut changes_noticed = 0;
    for _ in 0..150 {
        let mut console = Console::new();
        let mut memories = [Memory::default(), Memory::default()];
        // While a game does the same in every frame, there is no wrong guess at all.
        let game = random_game(&mut random);
        let right = play(&mut console, &mut memories, &game, 70, &mut left_out);
        assert!(right && console.wrong_guesses() == 0, "{game:#?}");
        // Another scene may need what was left out before. That is noticed.
        let next = random_game(&mut random);
        changes_noticed += u32::from(!play(&mut console, &mut memories, &next, 40, &mut left_out));
        assert_eq!(console.state().log.memo_differences, 0);
    }
    assert!(left_out > 10_000, "{left_out}");
    assert!(changes_noticed > 0);
}
