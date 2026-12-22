// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-work-rules`: random games on these rules and on those of the C++ (`oracle.cpp`).
//!
//! A game is a frame of the patterns the rules look for, sent again and again with something changed now and then. The
//! C++ was given the same events as text. `oracle.txt` has a hash per game of what its rules answered, asked and copied.
//! To make it again, run `write_events`, then `oracle.cpp` as its first lines say.

use super::*;
use std::io::Write as _;

const GAMES: u64 = 400;

pub struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ self.0 >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ z >> 31
    }
    fn below(&mut self, limit: u32) -> u32 {
        (self.next() % u64::from(limit)) as u32
    }
    fn one_in(&mut self, n: u32) -> bool {
        self.below(n) == 0
    }
    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len() as u32) as usize]
    }
}

#[derive(Clone)]
enum Event {
    Draw(Box<Facts>),
    Fill {
        memory: (u32, u32),
        value: u32,
        control: u32,
    },
    Transfer {
        source: (u32, u32),
        dest: (u32, u32),
    },
    OtherWork,
    Access {
        memory: (u32, u32),
        write: bool,
    },
    Settle,
    End {
        eyes: [u32; 4],
        allowed: bool,
    },
    /// What the check answers from here on.
    Check([bool; 3]),
}
/// With whether a rule that is not here leaves it out as unseen.
type Events = Vec<(Event, bool)>;

const BYTES: u32 = 240 * 400 * 4;
/// The second begins where the first ends, the fourth inside of the third.
const TARGETS: [u32; 4] = [0x1800_0000, 0x1800_0000 + BYTES, 0x1820_0000, 0x1820_0000 + 0x4_8000];
const EYES: [u32; 4] = [0x2000_0000, 0x2010_0000, 0x2020_0000, 0x2030_0000];
/// Rows of tiles of a copy between two passes.
const ROW: u32 = 240 * 8 * 4;

fn range(start: u32) -> (u32, u32) {
    (start, start + BYTES)
}
fn f24(value: f32) -> u32 {
    if value == 0.0 { 0 } else { (value.to_bits() >> 7).wrapping_sub(64 << 16) & 0xFF_FFFF }
}

/// The frame of a game.
struct Game {
    random: Random,
    frame: Events,
}
impl Game {
    fn new(seed: u64) -> Self {
        let mut game = Self { random: Random(seed), frame: Vec::new() };
        // A game that lasts has to be a small one.
        let sections = if seed.is_multiple_of(40) { 1 } else { 1 + game.random.below(3) };
        for _ in 0..sections {
            match game.random.below(7) {
                0..3 => game.eyes(),
                3..5 => game.fill_runs(),
                _ => game.twins(),
            }
            if game.random.one_in(3) {
                let target = game.random.pick(&TARGETS);
                let draw = game.draw(target);
                game.push(Event::Draw(draw));
            }
        }
        game
    }
    fn push(&mut self, event: Event) {
        self.frame.push((event, false));
    }

    fn draw(&mut self, target: u32) -> Box<Facts> {
        let random = &mut self.random;
        let mut facts = Facts::to(target);
        facts.state_hash = 1 + random.next() % 1000;
        facts.clear_hash = 1 + random.next() % 3;
        facts.hash_but_lights = facts.state_hash / 2 + 5000;
        facts.output_hash = random.one_in(2).then(|| random.next() % 4);
        facts.uniforms_read = [random.next() | 1, random.next()];
        facts.zero_sign = [random.next() & random.next(), random.next()];
        for _ in 0..random.below(6) {
            let at = random.pick(&[8, 8, 96]);
            let at = random.below(at) as usize;
            facts.uniforms[at] =
                [0; 4].map(|_| random.pick(&[0.0, -0.0, 1.0, 0.25, 100.0, -3.0, f32::NAN, f32::INFINITY]));
            // The C++ misses one behind the first part, see `DrawRecord::compare_uniforms`.
            facts.uniforms[at][1..].iter_mut().filter(|value| value.is_nan()).for_each(|value| *value = 1.0);
        }
        let words = facts.regs.words_mut();
        words[0x228] = random.pick(&[3, 6, 12, 192]);
        words[0x11C] = random.pick(&TARGETS) / 8;
        words[0x116] = random.pick(&[0, 2, 3]);
        words[0x100] = random.pick(&[0, 0, 0, 0x100]);
        words[0x101] = random.pick(&[0x0010_0000, 0x0001_0000, 0x0076_0000]);
        for (unit, [size, address, format]) in
            [[0x82, 0x85, 0x8E], [0x92, 0x95, 0x96], [0x9A, 0x9D, 0x9E]].iter().enumerate()
        {
            if random.one_in(3) {
                words[0x80] |= 1 << unit;
            }
            words[*size] = random.pick(&[256, 512, 1024]) | random.pick(&[64, 240, 256]) << 16;
            words[*address] = (random.pick(&TARGETS) + random.pick(&[0, 0x30_0000, 0x30_8000])) / 8;
            words[*format] = random.below(14);
        }
        words[0x80] |= random.pick(&[0, 1 << 13]);
        words[0x83] = random.pick(&[0, 0, 2 << 28]);
        words[0x1C6] = u32::from(!random.one_in(4));
        words[0x1C2] = random.below(3);
        words[0x1D9] = 0x210;
        words[0x1C3] = random.pick(&[0, 0x34, 0x7C]);
        words[0x1C4] = random.pick(&[0, u32::MAX]);
        for light in 0..3 {
            let first = 0x140 + light * 0x10;
            words[first] = random.pick(&[0, 1, 0xFFFFF]);
            words[first + 4] = random.pick(&[0x3C00, 0x3C00_4000, 0x7C00, 0x7E00]);
            words[first + 5] = random.pick(&[0, 0x4400]);
            words[first + 6] = random.pick(&[0x0100_0200, 0x07FF, 0x1801]);
        }
        for set in &mut facts.rows {
            let nudge = random.below(256) as f32 / 65536.0;
            let line = (random.pick(&[1.0, -1.0, 0.5, 0.1]) / 400.0, random.pick(&[0.0, 1.0, 0.25, 0.4375, f32::NAN]));
            *set = (!random.one_in(3)).then_some((line.0, line.1 + nudge));
        }
        facts
    }
    fn clear(&mut self, target: u32) -> Box<Facts> {
        let mut facts = self.draw(target);
        facts.may_colour = true;
        facts.may_depth = !self.random.one_in(8);
        facts.regs.words_mut()[0x1C6] = u32::from(!self.random.one_in(5));
        match self.random.below(4) {
            0 => (facts.costly, facts.covers) = (true, !self.random.one_in(4)),
            1 => facts.may_colour = false,
            _ => (facts.exact, facts.covers) = (true, true),
        }
        facts
    }
    /// The same draw again, as a game sends it: what it does not set for it is what others left.
    fn again(&mut self, facts: &Facts, may_change: bool) -> Box<Facts> {
        let mut facts = Box::new(facts.clone());
        if may_change && self.random.one_in(3) {
            match self.random.below(4) {
                0 => facts.state_hash += 1,
                // Other registers of the vertex shader, which a clear does not go by, or it does.
                1 => facts.state_hash += 1000,
                2 => (facts.state_hash, facts.clear_hash) = (facts.state_hash + 1000, facts.clear_hash + 1),
                _ => self.shift(&mut facts, &[0.0, 1e-7, 3e-7, 2e-6]),
            }
        }
        facts
    }
    fn shift(&mut self, facts: &mut Facts, by: &[f32]) {
        for _ in 0..1 + self.random.below(2) {
            let (at, by) = (self.random.below(384) as usize, self.random.pick(by));
            let values = facts.uniforms.as_flattened_mut();
            // Mostly one that is not 0, of which there are few.
            let at = (at..384).chain(0..at).find(|&at| values[at] != 0.0).filter(|_| at % 8 != 0).unwrap_or(at);
            let at = if by.is_nan() { at / 4 * 4 } else { at };
            let value = &mut values[at];
            *value = if *value == 0.0 { -*value } else { *value * (1.0 + by) };
        }
    }

    fn eyes(&mut self) {
        let target = self.random.pick(&TARGETS[..3]);
        let buffer = self.random.below(2) as usize;
        let mut run = Vec::new();
        if !self.random.one_in(4) {
            run.push(self.clear(target));
        }
        for _ in 0..1 + self.random.below(5) {
            let clears = self.random.one_in(6);
            run.push(if clears { self.clear(target) } else { self.draw(target) });
        }
        let copy_after = self.random.below(12) as usize;
        for eye in 0..2 {
            for (place, facts) in run.iter().enumerate() {
                let facts = self.again(facts, eye == 1 && place == 0);
                self.push(Event::Draw(facts));
                if copy_after == place + 1 && eye == 1 {
                    self.push(Event::Transfer { source: (target + 0x1000, target + 0x9000), dest: range(0x1900_0000) });
                }
            }
            self.push(Event::Transfer { source: range(target), dest: range(EYES[eye * 2 + buffer]) });
        }
    }
    fn fill_runs(&mut self) {
        let target = self.random.pick(&TARGETS[..3]);
        self.push(Event::Transfer { source: range(0x1A00_0000), dest: range(0x1B00_0000) });
        let fill = |start, value| Event::Fill { memory: range(start), value, control: 0x201 };
        let mut run = vec![fill(target, 0)];
        if self.random.one_in(2) {
            run.push(fill(self.random.pick(&TARGETS), 7));
        }
        for _ in 0..1 + self.random.below(5) {
            let to = if self.random.one_in(4) { self.random.pick(&TARGETS) } else { target };
            let mut facts = if self.random.one_in(5) { self.clear(to) } else { self.draw(to) };
            if self.random.one_in(2) {
                facts.regs.words_mut()[0x80] = 0;
            }
            run.push(Event::Draw(facts));
        }
        for eye in 0..2 {
            let mut first = eye == 1;
            for event in &run {
                let event = match event {
                    Event::Draw(facts) => Event::Draw(self.again(facts, std::mem::take(&mut first))),
                    other => other.clone(),
                };
                self.push(event);
            }
            self.push(Event::Transfer { source: range(target), dest: range(EYES[eye * 2]) });
        }
    }
    fn twins(&mut self) {
        let (target, keep) = (TARGETS[0], TARGETS[self.random.pick(&[1, 1, 2])]);
        let mut run = vec![];
        if self.random.one_in(2) {
            run.push(self.clear(target));
        }
        for _ in 0..4 + self.random.below(6) {
            run.push(self.draw(target));
        }
        for facts in &run {
            self.push(Event::Draw(facts.clone()));
        }
        let mut quad = Facts::to(keep);
        quad.quad_of(target);
        quad.rows[0] = Some((1.0 / 512.0, 112.0 / 512.0));
        if !self.random.one_in(6) {
            let rows = self.random.pick(&[50, 50, 64, 65, 7]);
            let row_bytes = ROW - self.random.pick(&[0, 0, 512]);
            quad.copy = Some(copy_of(target, keep, row_bytes, ROW, rows));
        }
        self.push(Event::Draw(quad));
        for facts in &run {
            let mut facts = facts.clone();
            if !facts.exact && !facts.covers {
                self.shift(&mut facts, &[0.0, 0.001, 0.005, 0.015]);
                let direction = &mut facts.regs.words_mut()[0x146];
                *direction = (*direction & !0x1F) | (*direction + self.random.below(3)) & 0x1F;
            }
            self.push(Event::Draw(facts));
        }
        let mut blend = Facts::to(target);
        blend.quad_of(keep);
        let words = blend.regs.words_mut();
        (words[0x100], words[0x101]) = (0x100, 0x0076_0000);
        self.push(Event::Draw(blend));
        if self.random.one_in(2) {
            // The scene made smaller for its glow, from a texture that reaches 112 rows into what lies behind it.
            let mut glow = self.draw(0x1C80_0000);
            glow.quad_of(target);
            let rows = self.random.below(7) as f32 / 16.0 + self.random.below(512) as f32 / 65536.0;
            glow.rows[0] = Some(((1.0 - rows) / 400.0, rows));
            self.push(Event::Draw(glow));
        }
        if self.random.one_in(2) {
            self.push(Event::Transfer { source: range(target), dest: range(EYES[0]) });
        }
    }

    fn odd_event(&mut self) -> Event {
        let start = self.random.pick(&TARGETS) + self.random.below(60) * 0x1000;
        let memory = (start, start + self.random.pick(&[4, 0x100, 0x2000, 0x2_0000]));
        match self.random.below(9) {
            0 => {
                let target = self.random.pick(&TARGETS);
                let mut facts = self.draw(target);
                facts.immediate = true;
                Event::Draw(facts)
            }
            1 => Event::Fill { memory, value: 1, control: 0x100 },
            2 => Event::Transfer { source: memory, dest: range(0x1C00_0000) },
            3 => Event::Transfer { source: range(0x1C00_0000), dest: memory },
            4 => Event::OtherWork,
            5 | 6 => Event::Access { memory, write: self.random.one_in(2) },
            7 => Event::Settle,
            _ => {
                let target = self.random.pick(&TARGETS);
                Event::Draw(self.draw(target))
            }
        }
    }
    /// Something is not as in every frame.
    fn change(&mut self, frame: &mut Events) {
        let at = self.random.below(frame.len() as u32) as usize;
        match self.random.below(9) {
            0 => drop(frame.remove(at)),
            1 => frame.insert(at, frame[at].clone()),
            2 => frame.swap(at, 0),
            3 => frame[at].1 = true,
            4 | 5 => {
                if let Event::Draw(facts) = &mut frame[at].0 {
                    self.shift(facts, &[0.0, 1e-7, 0.005, 0.021, 0.025, 0.5, f32::NAN, f32::INFINITY]);
                }
            }
            6 => {
                if let Event::Draw(facts) = &mut frame[at].0 {
                    facts.covers = !facts.covers;
                }
            }
            _ => {
                let event = self.odd_event();
                frame.insert(at, (event, self.random.one_in(4)));
            }
        }
    }
}

fn events_of(seed: u64) -> Events {
    let mut game = Game::new(seed);
    let frames = if seed.is_multiple_of(40) { 2600 } else { 70 };
    let changes_every = if seed.is_multiple_of(40) { 300 } else { game.random.pick(&[6, 12, 30]) };
    let mut events = Vec::new();
    let end = |events: &mut Events, allowed| events.push((Event::End { eyes: EYES, allowed }, false));
    end(&mut events, true);
    // Frames for which the game shows something else: about as many as it takes a rule to forget.
    let mut away = 0;
    for number in 0..frames {
        if away != 0 {
            away -= 1;
            end(&mut events, true);
            continue;
        }
        if game.random.one_in(60) {
            away = game.random.pick(&[1, 2, 3, 4]);
        } else if frames > 1000 && game.random.one_in(300) {
            away = 125 + game.random.below(8);
        }
        if game.random.one_in(9) {
            let answers = [game.random.one_in(2), !game.random.one_in(8), game.random.one_in(12)];
            events.push((Event::Check(answers), false));
        }
        let mut frame = game.frame.clone();
        if number == 0 {
            for _ in 0..game.random.below(3) {
                frame.remove(game.random.below(frame.len() as u32) as usize);
            }
        }
        if game.random.one_in(changes_every) && !frame.is_empty() {
            game.change(&mut frame);
            if game.random.one_in(4) && !frame.is_empty() {
                game.frame = frame.clone();
            }
        }
        events.append(&mut frame);
        end(&mut events, !game.random.one_in(80));
    }
    events
}

/// What the rules answered, asked and copied, in the order it came.
#[derive(Default)]
struct Answers {
    hash: u64,
    trace: Option<Vec<u64>>,
    /// Left out by each rule; copies carried out; images kept, compared and measured.
    seen: [u32; 7],
    check: [bool; 3],
}
impl Answers {
    fn note(&mut self, values: &[u64]) {
        for &value in values {
            self.hash = (self.hash ^ value).wrapping_mul(0x0100_0000_01B3).rotate_left(23);
            if let Some(trace) = &mut self.trace {
                trace.push(value);
            }
        }
    }
}
#[derive(Clone)]
struct Checker(Arc<Mutex<Answers>>, u64);
impl RuleVerify for Checker {
    fn due(&mut self) -> bool {
        let mut answers = self.0.lock();
        answers.note(&[10, self.1]);
        answers.check[0]
    }
    fn keep(&mut self, start: PAddr, end: PAddr) -> bool {
        let mut answers = self.0.lock();
        answers.note(&[11, self.1, start.0.into(), end.0.into()]);
        answers.seen[4] += 1;
        answers.check[1]
    }
    fn differs(&mut self, _: &'static str, start: PAddr, end: PAddr) -> bool {
        let mut answers = self.0.lock();
        answers.note(&[12, self.1, start.0.into(), end.0.into()]);
        answers.seen[5] += 1;
        answers.check[2]
    }
    fn apart(&mut self, _: &'static str, copy: &DrawPixelCopy) {
        let mut answers = self.0.lock();
        answers.note(&[13, copy.source.0.into(), copy.dest.0.into(), copy.rows.into()]);
        answers.seen[6] += 1;
    }
}

fn play(events: &mut Events, trace: bool) -> Answers {
    let answers = Arc::new(Mutex::new(Answers { trace: trace.then(Vec::new), ..Default::default() }));
    let checker = |rule| -> Option<Box<dyn RuleVerify>> { Some(Box::new(Checker(answers.clone(), rule))) };
    let copied = answers.clone();
    let copier = Box::new(move |copy: &DrawPixelCopy| {
        let mut answers = copied.lock();
        let DrawPixelCopy { source, dest, row_bytes, stride_bytes, rows } = *copy;
        answers.note(&[14, source.0.into(), dest.0.into(), row_bytes.into(), stride_bytes.into(), rows.into()]);
        answers.seen[3] += 1;
    });
    let mut rules = [repeated_eye(checker(0)), repeated_run(checker(1)), twin_pass_with_copy(copier, checker(2))];
    let config = DisplayTransferConfig::default();
    for (event, unseen) in events {
        let mut any = false;
        let mut ask = |ask: &mut dyn FnMut(&mut dyn WorkRule) -> Vote| {
            for (index, rule) in rules.iter_mut().enumerate() {
                let left_out = ask(&mut **rule) == Vote::Redundant;
                let mut answers = answers.lock();
                answers.note(&[left_out.into()]);
                answers.seen[index] += u32::from(left_out);
                any |= left_out;
            }
        };
        match event {
            Event::Draw(facts) => ask(&mut |rule| rule.on_draw(&mut **facts)),
            Event::Fill { memory, value, control } => {
                let mut config = MemoryFillConfig::default();
                config.set_value_32bit(*value);
                config.set_control(*control);
                ask(&mut |rule| {
                    rule.on_fill(&FillFacts { start: PAddr(memory.0), end: PAddr(memory.1), config: &config })
                });
            }
            Event::Transfer { source, dest } => ask(&mut |rule| {
                let ([source, source_end], [dest, dest_end]) =
                    ([source.0, source.1].map(PAddr), [dest.0, dest.1].map(PAddr));
                rule.on_transfer(&TransferFacts { source, source_end, dest, dest_end, config: &config })
            }),
            Event::OtherWork => rules.iter_mut().for_each(|rule| rule.on_other_work()),
            Event::Access { memory, write } => {
                rules.iter_mut().for_each(|rule| rule.on_game_access(PAddr(memory.0), PAddr(memory.1), *write));
            }
            Event::Settle => rules.iter_mut().for_each(|rule| rule.on_settle()),
            Event::End { eyes, allowed } => {
                let mut screen = FramebufferConfig::default();
                screen.set_address_left1(PAddr(eyes[0]));
                screen.set_address_left2(PAddr(eyes[1]));
                screen.set_address_right1(PAddr(eyes[2]));
                screen.set_address_right2(PAddr(eyes[3]));
                rules.iter_mut().for_each(|rule| {
                    rule.on_frame_end(&FrameFacts { top_screen: &screen, second_eye_rules: *allowed })
                });
            }
            Event::Check(check) => answers.lock().check = *check,
        }
        if any {
            rules.iter_mut().for_each(|rule| rule.on_done());
        } else if *unseen {
            rules.iter_mut().for_each(|rule| rule.on_unseen());
        }
    }
    drop(rules);
    Arc::into_inner(answers).unwrap().into_inner()
}

#[test]
fn same_answers_as_the_cpp() {
    let expected: Vec<_> = include_str!("oracle.txt").lines().collect();
    assert_eq!(expected.len(), GAMES as usize);
    let mut seen = [0; 7];
    for (seed, expected) in expected.into_iter().enumerate() {
        let answers = play(&mut events_of(seed as u64), false);
        assert_eq!(format!("{:016x}", answers.hash), expected, "game {seed}");
        seen.iter_mut().zip(answers.seen).for_each(|(sum, count)| *sum += count);
    }
    // The games get to everything the rules do.
    println!("{seen:?}");
    assert!(seen.iter().all(|&count| count > 100), "{seen:?}");
}

/// Writes the events of all games, or of the one in `ORACLE_GAME`, for `oracle.cpp`, and with it the answers given here.
#[test]
#[ignore = "only to make oracle.txt again"]
fn write_events() {
    let one = std::env::var("ORACLE_GAME").ok().map(|game| game.parse::<u64>().unwrap());
    let folder = std::env::temp_dir().join("cal3ds-rules-oracle");
    std::fs::create_dir_all(&folder).unwrap();
    let mut file = std::io::BufWriter::new(std::fs::File::create(folder.join("events.txt")).unwrap());
    for game in one.map_or(0..GAMES, |game| game..game + 1) {
        let mut events = events_of(game);
        writeln!(file, "N").unwrap();
        for (event, unseen) in &events {
            writeln!(file, "{} {}", text_of(event), u32::from(*unseen)).unwrap();
        }
        if one.is_some() {
            let trace = play(&mut events, true).trace.unwrap();
            let lines: Vec<_> = trace.iter().map(|value| format!("{value:x}\n")).collect();
            std::fs::write(folder.join("answers.txt"), lines.concat()).unwrap();
        }
    }
    println!("{}", folder.display());
}
fn text_of(event: &Event) -> String {
    match event {
        Event::Draw(facts) => {
            let flags = [facts.immediate, facts.may_colour, facts.may_depth, facts.covers, facts.exact, facts.costly];
            let mut words: Vec<u64> = flags.map(u64::from).into();
            words.extend([facts.state_hash, facts.clear_hash, facts.hash_but_lights]);
            words.extend([facts.output_hash.is_some().into(), facts.output_hash.unwrap_or(0)]);
            words.extend(facts.uniforms_read.iter().chain(&facts.zero_sign));
            let copy = facts.copy.unwrap_or_default();
            words.push(facts.copy.is_some().into());
            words.extend([copy.source.0, copy.dest.0, copy.row_bytes, copy.stride_bytes, copy.rows].map(u64::from));
            for set in facts.rows {
                let (scale, offset) = set.unwrap_or_default();
                words.extend([u64::from(set.is_some()), scale.to_bits().into(), offset.to_bits().into()]);
            }
            let flat = facts.uniforms.as_flattened().iter().map(|value| value.to_bits());
            for list in [flat.collect::<Vec<_>>(), facts.regs.words().to_vec()] {
                let set: Vec<_> = list.iter().enumerate().filter(|(_, value)| **value != 0).collect();
                words.push(set.len() as u64);
                words.extend(set.iter().flat_map(|(at, value)| [*at as u64, u64::from(**value)]));
            }
            let words: Vec<_> = words.iter().map(|word| format!("{word:x}")).collect();
            format!("D {}", words.join(" "))
        }
        Event::Fill { memory, value, control } => format!("F {:x} {:x} {value:x} {control:x}", memory.0, memory.1),
        Event::Transfer { source, dest } => format!("T {:x} {:x} {:x} {:x}", source.0, source.1, dest.0, dest.1),
        Event::OtherWork => "O".into(),
        Event::Access { memory, write } => format!("A {:x} {:x} {}", memory.0, memory.1, u32::from(*write)),
        Event::Settle => "S".into(),
        Event::End { eyes: [a, b, c, d], allowed } => format!("E {a:x} {b:x} {c:x} {d:x} {}", u32::from(*allowed)),
        Event::Check(answers) => {
            let [due, keeps, differs] = answers.map(u32::from);
            format!("C {due} {keeps} {differs}")
        }
    }
}
