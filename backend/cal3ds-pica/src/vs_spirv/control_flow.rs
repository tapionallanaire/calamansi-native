// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-vs-spirv`: a program as functions with structured control flow.
//!
//! Each called piece of code, each branch of an `if` and each body of a loop becomes a function, named by where it begins
//! and ends. It returns whether the program has ended. Only jumps need more than that: they go to labels inside of the
//! function they are in.
//!
//! The memory behind a program holds what earlier programs left, so anything can come up here. What cannot be translated
//! is a [`Failure`], not a panic.

use crate::shader::bytecode::{Instruction, Op, Operands};
use crate::shader::{PROGRAM_WORDS, ShaderSetup};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Behind the last word, and where a piece ends that ends the program.
pub const PROGRAM_END: u32 = PROGRAM_WORDS as u32;
/// Most pieces and jumps inside of each other. Real programs have far fewer; this keeps garbage off the end of the stack.
const MAX_DEPTH: u32 = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure(pub &'static str);
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
pub type Result<T> = std::result::Result<T, Failure>;

/// How a piece of code is left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// Not known yet: this piece is being looked at.
    Undetermined,
    /// The code behind it always follows.
    AlwaysReturn,
    /// The program can end in it.
    Conditional,
    /// The program always ends in it.
    AlwaysEnd,
}
impl Exit {
    /// Of two pieces of which one runs.
    fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::Undetermined, known) | (known, Self::Undetermined) => known,
            _ if self == other => self,
            _ => Self::Conditional,
        }
    }
    /// Of two pieces that run one after the other.
    fn then(self, next: Self) -> Self {
        debug_assert_ne!(self, Self::AlwaysEnd);
        match (self, next) {
            (Self::Undetermined, _) => Self::Undetermined,
            (Self::AlwaysReturn, _) => next,
            (_, Self::Undetermined | Self::AlwaysEnd) => Self::AlwaysEnd,
            _ => Self::Conditional,
        }
    }
}

/// Where a piece begins and ends. One that begins behind its end runs to the end of the memory.
pub type Range = (u32, u32);

/// Bool uniforms with a value that is compiled in.
#[derive(Clone, Copy, Debug, Default)]
pub struct KnownBools {
    pub mask: u16,
    pub values: u16,
}
impl KnownBools {
    /// Whether a jump, call or branch is taken, if that is known. `None` for an instruction that does not test a bool.
    pub fn taken(self, instruction: Instruction) -> Option<bool> {
        let op = instruction.op();
        if op == Op::Call {
            return Some(true);
        }
        let bit = 1 << instruction.bool_uniform();
        if !matches!(op, Op::CallU | Op::IfU | Op::JmpU) || self.mask & bit == 0 {
            return None;
        }
        Some((self.values & bit != 0) != (op == Op::JmpU && instruction.jumps_if_clear()))
    }
}

/// The code an instruction refers to.
pub struct Blocks {
    /// Of a call: the called code. Of an `if`: the first branch. Of a loop: the body.
    pub first: Range,
    /// Second branch of an `if`. Empty if there is none.
    pub second: Range,
    /// Where it goes on.
    pub next: u32,
}
pub fn blocks(at: u32, instruction: Instruction) -> Result<Blocks> {
    let (target, after) = (instruction.target(), instruction.target() + instruction.count());
    let blocks = match instruction.op() {
        Op::IfC | Op::IfU => Blocks { first: (at + 1, target), second: (target, after), next: after },
        Op::Loop => Blocks { first: (at + 1, target + 1), second: (0, 0), next: target + 1 },
        _ => Blocks { first: (target, after), second: (0, 0), next: at + 1 },
    };
    // An `if` or a loop that ends before it begins.
    if blocks.next > at { Ok(blocks) } else { Err(Failure("goes on before it began")) }
}

/// How many operands an instruction has that can be translated.
pub fn source_count(op: Op) -> Result<usize> {
    Ok(match op {
        Op::Flr | Op::Rcp | Op::Rsq | Op::Mov | Op::Mova | Op::Ex2 | Op::Lg2 => 1,
        Op::Add | Op::Mul | Op::Max | Op::Min | Op::Dp3 | Op::Dp4 | Op::Dph | Op::DphI | Op::Cmp => 2,
        Op::Sge | Op::SgeI | Op::Slt | Op::SltI => 2,
        Op::Mad | Op::MadI => 3,
        _ => return Err(Failure("unhandled arithmetic instruction")),
    })
}

/// One function.
#[derive(Clone, Debug)]
pub struct Piece {
    pub exit: Exit,
    /// Where the piece begins, and where jumps go.
    labels: BTreeSet<u32>,
    pub jumps: bool,
    /// Every jump goes forward.
    pub forward: bool,
    /// Bodies of its loops.
    pub loops: BTreeSet<Range>,
    /// All the pieces it runs, those of `loops` among them.
    pub callees: BTreeSet<Range>,
}
/// One stretch between two labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stretch {
    pub begin: u32,
    pub end: u32,
    /// The piece ends where the stretch does, but there are labels behind it.
    pub returns: bool,
}

/// What a program needs besides its code.
#[derive(Default, Debug)]
pub struct Usage {
    pub inputs: u16,
    pub temporaries: u16,
    pub relative: bool,
    pub multiplies: bool,
    pub conditions: bool,
    pub address: bool,
}

pub struct Program<'a> {
    code: &'a [u32; PROGRAM_WORDS],
    pub bools: KnownBools,
    pub pieces: BTreeMap<Range, Piece>,
    pub usage: Usage,
    /// Some loop runs inside of another.
    pub nested_loops: bool,
    /// Of the piece being looked at, from each label to its end.
    exits: HashMap<Range, Exit>,
    depth: u32,
}

impl<'a> Program<'a> {
    pub fn new(setup: &'a ShaderSetup, entry: u32, bools: KnownBools) -> Result<Self> {
        let mut program = Self {
            code: &setup.program,
            bools,
            pieces: BTreeMap::new(),
            usage: Usage::default(),
            nested_loops: false,
            exits: HashMap::new(),
            depth: 0,
        };
        if program.add((entry, PROGRAM_END))? != Exit::AlwaysEnd {
            return Err(Failure("program does not always end"));
        }
        for range in program.pieces.keys().copied().collect::<Vec<_>>() {
            program.look_through(range)?;
        }
        program.nested_loops = program.finds_nested_loops();
        Ok(program)
    }
    pub fn instruction(&self, at: u32) -> Result<Instruction> {
        self.code.get(at as usize).map(|&word| Instruction(word)).ok_or(Failure("code behind the end of the memory"))
    }
    pub fn piece(&self, range: Range) -> Result<&Piece> {
        self.pieces.get(&range).ok_or(Failure("code that no path comes to"))
    }

    // How each piece is left.

    fn add(&mut self, range: Range) -> Result<Exit> {
        if let Some(piece) = self.pieces.get(&range) {
            return Ok(piece.exit);
        }
        // What comes out for a label on the way can lack what was not known then, so it is good for this piece only. The
        // C++ keeps it, and lets a program go on that has ended. A piece that runs itself comes to `MAX_DEPTH`.
        let outer = std::mem::take(&mut self.exits);
        let exit = self.exit_of(range)?;
        self.exits = outer;
        if exit == Exit::Undetermined {
            return Err(Failure("jumps that never end"));
        }
        let (loops, callees) = (BTreeSet::new(), BTreeSet::new());
        let piece = Piece { exit, labels: BTreeSet::from([range.0]), jumps: false, forward: true, loops, callees };
        self.pieces.insert(range, piece);
        Ok(exit)
    }
    fn exit_of(&mut self, range: Range) -> Result<Exit> {
        if let Some(&exit) = self.exits.get(&range) {
            return Ok(exit);
        }
        if self.depth == MAX_DEPTH {
            return Err(Failure("recursive function, or too much inside of each other"));
        }
        self.depth += 1;
        self.exits.insert(range, Exit::Undetermined);
        let exit = self.follow(range)?;
        self.exits.insert(range, exit);
        self.depth -= 1;
        Ok(exit)
    }
    fn follow(&mut self, (begin, end): Range) -> Result<Exit> {
        let mut at = begin;
        while at != end && at != PROGRAM_END {
            let instruction = self.instruction(at)?;
            let taken = self.bools.taken(instruction);
            let Blocks { first, second, next } = blocks(at, instruction)?;
            let exit = match instruction.op() {
                Op::End => return Ok(Exit::AlwaysEnd),
                Op::JmpC | Op::JmpU => match taken {
                    Some(false) => Exit::AlwaysReturn,
                    Some(true) => return self.exit_of((instruction.target(), end)),
                    None => {
                        let stays = self.exit_of((at + 1, end))?;
                        return Ok(stays.or(self.exit_of((instruction.target(), end))?));
                    }
                },
                Op::Loop => self.add(first)?,
                Op::Call | Op::CallC | Op::CallU | Op::IfC | Op::IfU => {
                    let mut branch = |range: Range, taken: Option<bool>| match taken {
                        Some(false) => Ok(Exit::AlwaysReturn),
                        _ => self.add(range),
                    };
                    let first = branch(first, taken)?;
                    let is_empty = second.0 == second.1;
                    let second = branch(second, if is_empty { Some(false) } else { taken.map(|taken| !taken) })?;
                    match taken {
                        Some(true) => first,
                        Some(false) => second,
                        None => first.or(second),
                    }
                }
                _ => {
                    at += 1;
                    continue;
                }
            };
            if exit == Exit::AlwaysEnd {
                return Ok(exit);
            }
            if exit == Exit::AlwaysReturn {
                at = next;
                continue;
            }
            return Ok(exit.then(self.exit_of((next, end))?));
        }
        Ok(Exit::AlwaysReturn)
    }

    // What each piece uses.

    fn look_through(&mut self, range: Range) -> Result<()> {
        let mut piece = self.piece(range)?.clone();
        // Each round can find labels, and a label can cut a stretch in two that was looked at before.
        loop {
            let known = piece.labels.len();
            for stretch in piece.stretches(range.1) {
                let end = self.look_at(stretch, &mut piece)?;
                if piece.jumps && end > stretch.end && end != PROGRAM_END {
                    // There is a label inside of an `if` or a loop.
                    piece.labels.insert(end);
                }
            }
            if piece.labels.len() == known {
                break;
            }
        }
        self.pieces.insert(range, piece);
        Ok(())
    }
    /// Returns where the stretch is left, as writing it does.
    fn look_at(&mut self, stretch: Stretch, piece: &mut Piece) -> Result<u32> {
        let mut at = stretch.begin;
        while at < stretch.end {
            let instruction = self.instruction(at)?;
            let op = instruction.op();
            if let Some(operands) = instruction.operands() {
                self.look_at_operands(op, operands)?;
                at += 1;
                continue;
            }
            let taken = self.bools.taken(instruction);
            if matches!(op, Op::JmpC | Op::CallC | Op::IfC) {
                self.usage.conditions = true;
            }
            let Blocks { first, second, next } = blocks(at, instruction)?;
            match op {
                Op::End => return Ok(PROGRAM_END),
                Op::Nop | Op::Emit | Op::SetEmit => at += 1,
                Op::JmpC | Op::JmpU => {
                    if taken != Some(false) {
                        piece.jumps = true;
                        piece.labels.insert(instruction.target());
                        piece.forward &= instruction.target() > at;
                    }
                    if taken == Some(true) {
                        return Ok(PROGRAM_END);
                    }
                    at += 1;
                }
                Op::Loop | Op::Call | Op::CallC | Op::CallU | Op::IfC | Op::IfU => {
                    if op == Op::Loop {
                        piece.loops.insert(first);
                        self.usage.address = true;
                    }
                    let mut ends = |range, runs: bool| -> Result<bool> {
                        if !runs {
                            return Ok(false);
                        }
                        piece.callees.insert(range);
                        Ok(self.piece(range)?.exit == Exit::AlwaysEnd)
                    };
                    let taken = if op == Op::Loop { Some(true) } else { taken };
                    let first = ends(first, taken != Some(false))?;
                    let second = ends(second, taken != Some(true) && second.0 != second.1)?;
                    if (first || taken == Some(false)) && (second || taken == Some(true)) {
                        return Ok(PROGRAM_END);
                    }
                    at = next;
                }
                _ => return Err(Failure("unhandled instruction")),
            }
        }
        Ok(at)
    }
    fn look_at_operands(&mut self, op: Op, operands: Operands) -> Result<()> {
        let usage = &mut self.usage;
        for (n, &register) in operands.sources[..source_count(op)?].iter().enumerate() {
            match register {
                0..0x10 => usage.inputs |= 1 << register,
                0x10..0x20 => usage.temporaries |= 1 << (register - 0x10),
                _ if n == operands.wide && operands.address != 0 => {
                    usage.relative = true;
                    usage.address = true;
                }
                _ => {}
            }
        }
        match op {
            Op::Mova => usage.address = true,
            Op::Cmp => usage.conditions = true,
            _ if operands.dest >= 0x10 => usage.temporaries |= 1 << (operands.dest - 0x10),
            _ => {}
        }
        usage.multiplies |= matches!(op, Op::Mul | Op::Dp3 | Op::Dp4 | Op::Dph | Op::DphI | Op::Mad | Op::MadI);
        Ok(())
    }

    fn finds_nested_loops(&self) -> bool {
        let mut inside: Vec<Range> = self.pieces.values().flat_map(|piece| &piece.loops).copied().collect();
        let mut seen = BTreeSet::new();
        while let Some(range) = inside.pop() {
            if seen.insert(range)
                && let Some(piece) = self.pieces.get(&range)
            {
                if !piece.loops.is_empty() {
                    return true;
                }
                inside.extend(&piece.callees);
            }
        }
        false
    }
}
impl Piece {
    /// The labels in order, each with the code up to the next. `end` is that of the piece.
    pub fn stretches(&self, end: u32) -> Vec<Stretch> {
        let mut labels = self.labels.iter().copied().peekable();
        let mut all = Vec::new();
        while let Some(begin) = labels.next() {
            let next = labels.peek().copied();
            // A jump can go out of the piece. From there the program runs on, past the end of the piece.
            let leaves_at = if begin <= end { end.min(PROGRAM_END) } else { PROGRAM_END };
            let returns = begin == end || next.is_some_and(|next| next > leaves_at);
            all.push(Stretch { begin, end: next.map_or(leaves_at, |next| next.min(leaves_at)), returns });
        }
        all
    }
}
