// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-jit-fuzz`: programs made at random, and what their registers and memory hold when they start.

use super::encodings::{ARM, THUMB, VFP};
use cal3ds_api::CpuState;
use cal3ds_api::regions::{LINEAR_HEAP_VADDR, PROCESS_IMAGE_VADDR};
use std::sync::LazyLock;

pub const CODE_BASE: u32 = PROCESS_IMAGE_VADDR;
pub const CODE_SIZE: u32 = 0x4000;
/// In the linear heap: only of its pages can the renderer take some, see `Mode::ViewFaults`.
pub const DATA_BASE: u32 = LINEAR_HEAP_VADDR + 0x10_0000;
pub const DATA_SIZE: u32 = 0x4000;
/// Undefined in ARM state, where a program ends by running into it. In Thumb state it is a branch to itself: a program
/// that changes to it is still running when its time is up.
pub const STOP_WORD: u32 = 0xE7FE_E7FE;
/// The same for programs that are Thumb.
const THUMB_STOP_WORD: u32 = 0xDE00_DE00;

// Chance

/// SplitMix64: each program has a seed of its own, so that one can be run again alone.
#[derive(Clone)]
pub struct Rng(pub u64);

impl Rng {
    pub fn of_program(seed: u32, number: u64) -> Self {
        Self((seed as u64) << 40 ^ number)
    }
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ z >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ z >> 31
    }
    pub fn word(&mut self) -> u32 {
        (self.next() >> 32) as u32
    }
    /// 0 to `max`, both included.
    pub fn up_to(&mut self, max: u32) -> u32 {
        ((self.word() as u64 * (max as u64 + 1)) >> 32) as u32
    }
    pub fn chance(&mut self, percent: u32) -> bool {
        self.up_to(99) < percent
    }
    pub fn of<T: Copy>(&mut self, list: &[T]) -> T {
        list[self.up_to(list.len() as u32 - 1) as usize]
    }
}

// Instructions

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The processor of the console has it.
    Console,
    /// Of a later one. The recompiler knows it, the interpreters do not.
    Newer,
    /// Of other modes than user mode, or nothing on the console, or it changes how code is read, or it ends the
    /// program. A program has none by chance. (`mrc`, `mcr` and `svc` come from [`Maker::slot`].)
    LeftOut,
}

/// Letters in a pattern stand for the fields of the instruction, as in dynarmic.
#[derive(Debug)]
pub struct Encoding {
    pub pattern: &'static str,
    pub name: &'static str,
    pub kind: Kind,
    fixed: u32,
    value: u32,
}

pub const fn row(pattern: &'static str, name: &'static str, kind: Kind) -> Encoding {
    let bytes = pattern.as_bytes();
    let (mut fixed, mut value, mut i) = (0, 0, 0);
    while i < bytes.len() {
        let bit = 1 << (bytes.len() - 1 - i);
        if bytes[i] == b'0' || bytes[i] == b'1' {
            fixed |= bit;
        }
        if bytes[i] == b'1' {
            value |= bit;
        }
        i += 1;
    }
    Encoding { pattern, name, kind, fixed, value }
}

impl Encoding {
    fn matches(&self, word: u32) -> bool {
        word & self.fixed == self.value && !(self.has_condition() && word >> 28 == 15)
    }
    fn has_condition(&self) -> bool {
        self.pattern.len() == 32 && self.fixed >> 28 == 0
    }
    /// The bits that a letter stands for, together. `None` if it is not there.
    fn field(&self, letter: u8, word: u32) -> Option<u32> {
        let bytes = self.pattern.as_bytes();
        let bits = (0..bytes.len()).filter(|&i| bytes[i] == letter).map(|i| word >> (bytes.len() - 1 - i) & 1);
        bits.fold(None, |all, bit| Some(all.unwrap_or(0) << 1 | bit))
    }
    fn is(&self, names: &[&str]) -> bool {
        names.contains(&self.name)
    }
    fn is_branch(&self) -> bool {
        self.is(&["B", "BL", "BX", "BLX_reg", "BLX_imm", "BXJ", "B_t1", "B_t2"])
    }

    /// The registers it may write, one bit each. A few more are in it that some instructions only read.
    fn written(&self, word: u32) -> u32 {
        let field = |letter| self.field(letter, word);
        let mut written = 0;
        if self.pattern.len() == 16 {
            // The upper half of the registers has a bit elsewhere.
            let high = field(b'D').unwrap_or(0) << 3;
            let stores = self.name.starts_with("STR");
            for letter in [b'd', b't'] {
                written |= field(letter).filter(|_| !stores).map_or(0, |r| 1 << (high | r));
            }
            let list = field(b'x').unwrap_or(0);
            written |= match self.name {
                "LDMIA" | "STMIA" => 1 << (word >> 8 & 7) | if self.name == "LDMIA" { list } else { 0 },
                "POP" => 1 << 13 | (word >> 8 & 1) << 15 | list,
                "PUSH" | "ADD_sp_t2" | "SUB_sp" => 1 << 13,
                // `mul` and `rsb` have the result last too, the comparisons none.
                _ => 0,
            };
            return written;
        }
        let stores = self.name.starts_with("STR") && !self.name.starts_with("STREX");
        // (With a `d` those of the VFP mean its own.)
        let vfp = self.name.starts_with('V');
        for letter in [b'd', b'a', b't', b'u'].into_iter().skip(if vfp { 2 } else { 0 }) {
            written |= field(letter).filter(|_| !stores).map_or(0, |r| 1 << r);
        }
        if self.is(&["LDRD_lit", "LDRD_imm", "LDRD_reg", "LDREXD"]) {
            written |= written << 1;
        }
        let writes_back = field(b'w') == Some(1) || field(b'p') == Some(0);
        if writes_back && let Some(base) = field(b'n') {
            written |= 1 << base;
        }
        if self.name.starts_with("LDM") {
            written |= field(b'x').unwrap_or(0);
        }
        if self.is(&["VPUSH", "VPOP"]) {
            written |= 1 << 13;
        }
        written & 0xFFFF
    }

    /// Whether the program goes on behind it, whatever its registers hold.
    fn goes_on(&self, word: u32) -> bool {
        !self.is_branch() && (self.is(&["VMRS"]) || self.written(word) >> 15 & 1 == 0)
    }
}

/// What a word of ARM or a halfword of Thumb is.
pub fn encoding_of(word: u32, thumb: bool) -> Option<&'static Encoding> {
    if thumb {
        // `lsls rd, rm, #0` and the hints come after others in the list, but nothing else has their bits.
        return THUMB.iter().find(|row| row.matches(word));
    }
    VFP.iter().chain(&ARM).find(|row| row.matches(word))
}

/// The word, and what it is.
pub fn describe(word: u32, thumb: bool) -> String {
    let digits = if thumb { 4 } else { 8 };
    let Some(row) = encoding_of(word, thumb) else { return format!("{word:0digits$x}  ?") };
    let mut text = format!("{word:0digits$x}  {}", row.name);
    if row.has_condition() && word >> 28 != 14 {
        const CONDITIONS: [&str; 16] =
            ["eq", "ne", "cs", "cc", "mi", "pl", "vs", "vc", "hi", "ls", "ge", "lt", "gt", "le", "", "?"];
        text += &format!(".{}", CONDITIONS[(word >> 28) as usize]);
    }
    let mut seen = vec![b'c', b'0', b'1', b'-'];
    for letter in row.pattern.bytes() {
        if !seen.contains(&letter) {
            seen.push(letter);
            text += &format!(" {}={:x}", letter as char, row.field(letter, word).unwrap_or(0));
        }
    }
    text
}

/// Whether an ARMv6K in user mode says what an instruction does (with the same name in `fast_exec_arm`'s tests). Where it
/// does not, interpreter and recompiler go their own ways, each as in the C++.
pub fn is_defined(w: u32) -> bool {
    let [n, d, s, m] = [16, 12, 8, 0].map(|at| w >> at & 15);
    let (group, op) = (w >> 25 & 7, w >> 20 & 31);
    let (load, writes_back, before) = (w & 1 << 20 != 0, w & 1 << 21 != 0, w & 1 << 24 != 0);
    let is_compare = op >> 3 == 2;
    let media = w & 0x0E00_0010 == 0x0600_0010;
    match group {
        // `clrex`, and `pld` but not for writing, which is of the ARMv7.
        _ if w >> 28 == 15 => w == 0xF57F_F01F || w & 1 << 22 != 0 && (group != 3 || m != 15),
        // Hints. (Others than these do nothing, but the interpreter of the C++ stops at them.)
        1 if w & 0x0FFF_FF00 == 0x0320_F000 => w & 0xFF <= 4,
        // Multiplies, exclusive access and swaps.
        0 if w & 0xF0 == 0x90 => {
            let is_exclusive = op & 0x18 == 0x18;
            let is_own = is_exclusive && !load && (d == n || d == m || op & 6 == 2 && d == m + 1);
            let pairs = !is_exclusive || op & 6 != 2 || (if load { d } else { m }) & 1 == 0;
            let is_swap_in_place = op & 0x1B == 0x10 && (n == d || n == m);
            // An exclusive load has ones for `m`, and a multiplication two results or none for `d`.
            let m = if is_exclusive && load { 0 } else { m };
            let s = if is_exclusive { 0 } else { s };
            let long = op == 4 || op & 0x1C >= 8 && op < 16;
            ![n, d, s, m].contains(&15)
                && !(long && n == d)
                && !is_own
                && pairs
                && !is_swap_in_place
                && (before || !(op == 5 || op == 7))
        }
        // Halfwords, signed bytes and pairs.
        0 if w & 0x90 == 0x90 => {
            let pair = !load && w & 0x40 != 0;
            let writes_back = writes_back || !before;
            (before || w & 1 << 21 == 0)
                && d != 15
                && (w & 1 << 22 != 0 || m != 15 && !(pair && w & 0x20 == 0 && (m == d || m == d + 1)))
                && !(writes_back && (n == 15 || n == d || pair && n == d + 1))
                && !(pair && (d & 1 != 0 || d == 14))
        }
        // The others among the comparisons: moves of the status, branches, `clz`, and signed multiplies.
        0 if is_compare && !load => match w >> 4 & 15 {
            // Not of the SPSR.
            0 => op == 18 || op == 16 && d != 15,
            1 | 3 => m != 15 && (op != 22 || d != 15),
            // (Of `smlal` with halves both are results.)
            _ => ![n, d, s, m].contains(&15) && !(op == 20 && n == d),
        },
        0 if w & 0x10 != 0 => ![n, d, s, m].contains(&15),
        1 if is_compare && !load => writes_back && op == 18 && n != 0,
        // Without an SPSR.
        0 | 1 => is_compare || !load || d != 15,
        3 if media => {
            let is_v7 = op >= 26 || op == 15 && w >> 5 & 7 == 1;
            // Extends without a sum.
            let sums = w >> 5 & 7 == 3;
            let takes_n = n != 15 || op >> 3 == 1 && (op & 3 != 0 || sums);
            !is_v7
                && m != 15
                && takes_n
                && match op {
                    16 | 24 => s != 15,
                    20 => ![d, s].contains(&15) && n != d,
                    // Without a sum
                    21 => s != 15 && (d != 15 || w & 0xC0 == 0),
                    _ => d != 15,
                }
        }
        2 | 3 => {
            let writes_back = writes_back || !before;
            !(writes_back && (n == 15 || n == d))
                && (group == 2 || m != 15 && !(writes_back && m == n))
                && (d != 15 || load && w & 1 << 22 == 0 && before)
        }
        4 => {
            let has_base = w >> n & 1 != 0;
            w & 1 << 22 == 0 && w & 0xFFFF != 0 && n != 15 && !(writes_back && has_base)
        }
        // Two registers, and not half of them past the last one.
        6 if op & 0x1E == 4 => d != 15 && n != 15 && !(load && n == d) && (w & 1 << 8 != 0 || w & 0x2F != 0x2F),
        6 => {
            // No register past the last one, and at least one.
            let double = w & 1 << 8 != 0;
            let (first, count) =
                if double { ((w >> 22 & 1) << 4 | d, (w & 0xFF) / 2) } else { (d << 1 | w >> 22 & 1, w & 0xFF) };
            let single_one = before && !writes_back;
            !(writes_back && n == 15)
                // Down from the base, or up from it, and never both ways
                && (single_one || before == (w & 1 << 23 == 0))
                && (load || n != 15)
                && (single_one || count != 0 && first + count <= 32 && count <= if double { 16 } else { 32 })
                // `fldmx` is no more.
                && (single_one || !double || w & 1 == 0)
        }
        7 if w >> 24 & 15 == 14 && w & 0x10 != 0 => d != 15 || w & 0x0FFF_0FFF == 0x0EF1_0A10,
        // Constants came with VFPv3, and a comparison with zero has no second register.
        7 if w & 0x0FB0_0050 == 0x0EB0_0000 => false,
        7 if w & 0x0FBF_0050 == 0x0EB5_0040 => w & 0x2F == 0,
        _ => true,
    }
}

/// The same for a halfword of Thumb (with this name in the tests of `arm-fastinterp-exec-thumb`).
pub fn is_defined_thumb(t: u32) -> bool {
    let list = t & 0xFF;
    let base = t >> 8 & 7;
    match t >> 11 {
        // Low registers only, and the PC
        8 if t >> 8 == 0x45 => t & 0xC0 != 0 && t & 0x87 != 0x87 && t & 0x78 != 0x78,
        8 if t >> 8 == 0x44 => !(t & 0x87 == 0x87 && t & 0x78 == 0x78),
        // `blx pc`
        8 => t & 0xFFF8 != 0x47F8,
        // `stmia` with the base in its list, but not as the first register.
        24 => list != 0 && (list >> base & 1 == 0 || list.trailing_zeros() == base),
        25 => list != 0,
        // `push` and `pop` of nothing
        22 | 23 if t & 0x0600 == 0x0400 => t & 0x1FF != 0,
        29.. => false,
        _ => true,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Most of a program's length.
    pub length: u32,
    /// The floating point mode is read, set and put back now and then.
    pub modes: bool,
    /// Instructions of later processors too: for two recompilers.
    pub newer: bool,
    pub thumb: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Program {
    pub thumb: bool,
    /// Words of ARM or halfwords of Thumb.
    pub code: Vec<u32>,
}

impl Program {
    pub fn arm(code: &[u32]) -> Self {
        Self { thumb: false, code: code.to_vec() }
    }
    pub fn size(&self) -> u32 {
        if self.thumb { 2 } else { 4 }
    }
    /// All of the code's memory: around the program is only what ends it.
    pub fn image(&self) -> Vec<u8> {
        let stop = if self.thumb { THUMB_STOP_WORD } else { STOP_WORD };
        let mut image: Vec<u8> =
            self.code.iter().flat_map(|one| one.to_le_bytes().into_iter().take(self.size() as usize)).collect();
        assert!(image.len() <= CODE_SIZE as usize, "a program of {} bytes", image.len());
        image.extend(stop.to_le_bytes().into_iter().cycle().take(CODE_SIZE as usize - image.len()));
        // (Behind an odd number of halfwords the halves are the same either way.)
        image
    }
    pub fn show(&self) -> String {
        let lines = self.code.iter().enumerate();
        lines
            .map(|(i, &one)| format!("  {:08x}  {}\n", CODE_BASE + i as u32 * self.size(), describe(one, self.thumb)))
            .collect()
    }
}

/// B or BL to the instruction `ahead` after the next one.
pub fn branch(ahead: u32, link: bool, condition: u32) -> u32 {
    condition | if link { 0x0B00_0000 } else { 0x0A00_0000 } | ahead.wrapping_sub(1) & 0x00FF_FFFF
}
pub const ALWAYS: u32 = 0xE000_0000;

pub struct Maker<'a> {
    pub rng: &'a mut Rng,
    pub options: Options,
}

impl Maker<'_> {
    pub fn program(&mut self) -> Program {
        let code = if self.options.thumb { self.thumb_program() } else { self.arm_program() };
        Program { thumb: self.options.thumb, code }
    }

    fn condition(&mut self) -> u32 {
        (if self.rng.chance(40) { 14 } else { self.rng.up_to(13) }) << 28
    }
    /// One of the lower ones that is none of `keep`.
    fn free_register(&mut self, keep: u32) -> u32 {
        loop {
            let register = self.rng.up_to(if self.options.thumb { 7 } else { 10 });
            if keep >> register & 1 == 0 {
                return register;
            }
        }
    }

    /// A random instruction for the middle of a program: it goes on to the next one, and writes none of the registers in
    /// `keep`. With `None` for the end of one: any at all.
    pub fn one(&mut self, keep: Option<u32>) -> u32 {
        static ALL: LazyLock<Vec<&Encoding>> = LazyLock::new(|| VFP.iter().chain(&ARM).collect());
        let thumb = self.options.thumb;
        loop {
            let row = if thumb { &THUMB[self.rng.up_to(THUMB.len() as u32 - 1) as usize] } else { self.rng.of(&ALL) };
            let mut word = self.rng.word() & !row.fixed & if thumb { 0xFFFF } else { !0 } | row.value;
            if row.has_condition() {
                if word >> 28 == 15 {
                    continue;
                }
                // Half of all instructions are unconditional, as in real code.
                if self.rng.chance(50) {
                    word = word & 0x0FFF_FFFF | ALWAYS;
                }
            }
            // What was drawn may be another instruction, with more of its bits fixed.
            let Some(row) = encoding_of(word, thumb) else { continue };
            let is_known = match row.kind {
                Kind::LeftOut => false,
                Kind::Console if thumb => is_defined_thumb(word),
                Kind::Console => is_defined(word),
                Kind::Newer => {
                    let registers = [b'n', b'd', b't', b'm', b'a'];
                    self.options.newer && !registers.iter().any(|&letter| row.field(letter, word) == Some(15))
                }
            };
            if is_known && keep.is_none_or(|keep| row.goes_on(word) && row.written(word) & keep == 0) {
                return word;
            }
        }
    }

    // ARM

    /// Mostly a random instruction, now and then a short jump ahead or a call of the kernel.
    fn slot(&mut self, keep: u32, left_after: u32) -> u32 {
        if left_after >= 1 && self.rng.chance(9) {
            let ahead = self.rng.up_to(left_after.min(4));
            let condition = self.condition();
            return branch(ahead, false, condition);
        }
        if self.rng.chance(3) {
            return self.condition() | 0x0F00_0000 | self.rng.up_to(0xFF);
        }
        if self.rng.chance(2) {
            // The thread's words, which are all of the coprocessors that the console's programs reach, and barriers.
            let word = self.rng.of(&[0xEE1D_0F70, 0xEE1D_0F50, 0xEE0D_0F50, 0xEE07_0FBA, 0xEE07_0F9A, 0xEE07_0F95]);
            return word | self.free_register(keep) << 12;
        }
        if self.rng.chance(6) {
            // A word loaded from next to the code, at a distance from the program counter, as compilers load their
            // constants: into a register (ldr rX, [pc, #n]) or as a float (vldr sX, [pc, #n]).
            let words = self.rng.up_to(15);
            let up = self.rng.up_to(1) << 23;
            if self.rng.chance(70) {
                let rd = self.free_register(keep);
                return self.condition() | 0x051F_0000 | up | rd << 12 | words * 4;
            }
            return self.condition() | 0x0D1F_0A00 | up | self.rng.up_to(1) << 22 | self.rng.up_to(15) << 12 | words;
        }
        if self.rng.chance(8) {
            // A load or store at a fixed distance ahead of a register, as the fields of a structure and the slots of the
            // stack are reached: by the stack pointer more often than not, so that a block has several by the same
            // register. Words, bytes and halves; distances that are multiples of four mostly, small odd ones and far ones
            // now and then.
            let base = if self.rng.chance(60) { 13 } else { self.rng.up_to(12) };
            let rd = self.free_register(keep);
            let kind = self.rng.up_to(5);
            let distance = if kind >= 4 {
                if self.rng.chance(70) { self.rng.up_to(127) * 2 } else { self.rng.up_to(255) }
            } else if self.rng.chance(75) {
                self.rng.up_to(63) * 4
            } else if self.rng.chance(50) {
                self.rng.up_to(255)
            } else {
                self.rng.up_to(1022) * 4
            };
            let registers = self.condition() | base << 16 | rd << 12;
            if kind < 4 {
                return registers | WORD_OR_BYTE[kind as usize] | distance;
            }
            // ldrh, strh
            let halves = if kind == 4 { 0x01D0_00B0 } else { 0x01C0_00B0 };
            return registers | halves | (distance >> 4) << 8 | distance & 15;
        }
        self.one(Some(keep))
    }

    fn fill(&mut self, program: &mut Vec<u32>, count: u32, keep: u32) {
        let end = program.len() as u32 + count;
        while (program.len() as u32) < end {
            let left = end - program.len() as u32;
            // Now and then the floating point mode is read, set, or put back.
            if self.options.modes && self.rng.chance(5) {
                if self.rng.chance(40) {
                    program.push(0xEEF1_6A10); // vmrs r6, fpscr
                    continue;
                }
                if self.rng.chance(30) {
                    program.push(0xEEE1_6A10); // vmsr fpscr, r6
                    continue;
                }
                if left >= 3 && keep >> 7 & 1 == 0 {
                    // mov r7, #0x03000000, #0x07000000, #0x30000000 (flags, and nothing else), #0, #0x3C000000
                    program.push(self.rng.of(&[0xE3A0_7403, 0xE3A0_7407, 0xE3A0_75C0, 0xE3A0_7000, 0xE3A0_75F0]));
                    // orr r7, r7, #LENGTH << 16, or the distance of two besides
                    let modes = if self.rng.chance(75) { 0xE387_7800 } else { 0xE387_7833 };
                    program.push(modes | self.rng.up_to(7));
                    program.push(0xEEE1_7A10); // vmsr fpscr, r7
                    continue;
                }
            }
            // A constant that is an address, and what is done there; or one of four by a register.
            if left >= 7 && self.rng.chance(5) {
                self.constant_address(program, end, keep);
                continue;
            }
            // Exclusive: a load, and most often a store to the same place behind it.
            if left >= 2 && self.rng.chance(2) {
                let base = self.rng.of(&[13, 13, 0, 5]);
                let (value, log2) = (self.free_register(keep), self.rng.up_to(3));
                let size = [2, 3, 0, 1][log2 as usize] << 21;
                let value = if size == 1 << 21 { value & !1 } else { value };
                let done = (0..11).find(|r| (keep | 3 << value | 1 << base) >> r & 1 == 0).expect("one is free");
                let both = if size == 1 << 21 { 3 } else { 1 } << value;
                if both & keep == 0 {
                    program.push(0xE190_0F9F | size | base << 16 | value << 12);
                    program.push(self.condition() | 0x0180_0F90 | size | base << 16 | done << 12 | value);
                    continue;
                }
            }
            let word = self.slot(keep, left - 1);
            program.push(word);
        }
    }
    fn constant_address(&mut self, program: &mut Vec<u32>, end: u32, keep: u32) {
        let base = self.free_register(keep);
        if self.rng.chance(30) {
            let index = self.free_register(keep);
            if self.rng.chance(80) {
                program.push(0xE200_0003 | index << 16 | index << 12); // and index, index, #3
            }
            program.push(0xE79F_0100 | base << 12 | index); // ldr base, [pc, index, lsl #2]
            program.push(branch(4, false, ALWAYS)); // over the words
            for _ in 0..4 {
                program.push(DATA_BASE + self.rng.up_to(DATA_SIZE - 1));
            }
        } else {
            program.push(0xE59F_0000 | base << 12); // ldr base, [pc]
            program.push(branch(1, false, ALWAYS));
            let aligned = if self.rng.chance(85) { !3 } else { !0 };
            program.push(DATA_BASE + (self.rng.up_to(DATA_SIZE - 1) & aligned));
        }
        for _ in 0..1 + self.rng.up_to(2) {
            if program.len() as u32 >= end {
                break;
            }
            let registers = base << 16 | self.free_register(keep) << 12;
            program.push(self.condition() | self.rng.of(&WORD_OR_BYTE) | registers | self.rng.up_to(63) * 4);
        }
    }

    fn arm_program(&mut self) -> Vec<u32> {
        let length = 4 + self.rng.up_to(self.options.length);
        let mut program = Vec::new();
        let shape = self.rng.up_to(9);
        if shape < 4 {
            // One run of instructions
            self.fill(&mut program, length, 0);
        } else if shape < 7 {
            // A loop that r11 counts
            let body = 2 + self.rng.up_to((length / 2).max(3));
            let before = self.rng.up_to(length / 3);
            self.fill(&mut program, before, 0);
            program.push(0xE3A0_B000 | (2 + self.rng.up_to(3))); // mov r11, #n
            let start = program.len() as u32;
            self.fill(&mut program, body, 1 << 11);
            program.push(0xE25B_B001); // subs r11, r11, #1
            let here = program.len() as u32;
            program.push(branch(start.wrapping_sub(here + 1), false, 0x1000_0000)); // bne
            let after = self.rng.up_to(length / 3);
            self.fill(&mut program, after, 0);
        } else {
            self.with_routine(&mut program, length);
        }
        if self.rng.chance(35) {
            // Any instruction at all, also one that leaves for wherever a register says
            let last = self.one(None);
            program.push(last);
        }
        program
    }

    /// A routine that is called once or twice and returns.
    fn with_routine(&mut self, program: &mut Vec<u32>, length: u32) {
        const SP: u32 = 1 << 13;
        let with_stack = self.rng.chance(50);
        let stack = if with_stack { SP } else { 0 };
        let keep = if self.rng.chance(80) { 1 << 14 | stack } else { 0 };
        let routine = 2 + self.rng.up_to((length / 3).max(3));
        let [before, between, after] = [(); 3].map(|()| self.rng.up_to(length / 4));
        let twice = self.rng.chance(40);
        self.fill(program, before, 0);
        // The distances to the routine are filled in below.
        let first_call = program.len();
        program.push(0);
        self.fill(program, between, stack);
        let second_call = program.len();
        if twice {
            program.push(0);
        }
        self.fill(program, after, 0);
        let skip = program.len();
        program.push(0);
        let start = program.len();
        if with_stack {
            program.push(0xE92D_4010); // push {r4, lr}
        }
        self.fill(program, routine, keep);
        // pop {r4, pc}, or bx lr or mov pc, lr
        program.push(if with_stack { 0xE8BD_8010 } else { self.rng.of(&[0xE12F_FF1E, 0xE1A0_F00E]) });
        let end = program.len();
        let ahead = |from: usize, to: usize| (to - from - 1) as u32;
        let condition = if self.rng.chance(70) { ALWAYS } else { self.condition() };
        program[first_call] = branch(ahead(first_call, start), true, condition);
        if twice {
            program[second_call] = branch(ahead(second_call, start), true, self.condition());
        }
        program[skip] = branch(ahead(skip, end), false, ALWAYS);
        let behind = 1 + self.rng.up_to(3);
        self.fill(program, behind, 0);
    }

    // Thumb

    fn fill_thumb(&mut self, program: &mut Vec<u32>, count: u32, keep: u32) {
        let end = program.len() as u32 + count;
        while (program.len() as u32) < end {
            let mut left = end - program.len() as u32 - 1;
            // (Not past the end of the run: behind it may be the second half of a call.)
            let near = |rng: &mut Rng, left: u32| rng.up_to(left.min(4)).wrapping_sub(1);
            let word = if left >= 2 && self.rng.chance(12) {
                // Most often behind a comparison
                if self.rng.chance(60) {
                    let compared = self.rng.of(&[0x2800, 0x4280, 0x4200, 0x42C0]);
                    let operands = if compared == 0x2800 { 0x703 } else { 0x3F };
                    program.push(compared | self.rng.word() & operands);
                    left -= 1;
                }
                0xD000 | self.rng.up_to(13) << 8 | near(self.rng, left) & 0xFF
            } else if left >= 1 && self.rng.chance(3) {
                0xE000 | near(self.rng, left) & 0x7FF
            } else if self.rng.chance(3) {
                0xDF00 | self.rng.up_to(0xFF)
            } else if self.rng.chance(6) {
                0x4800 | self.free_register(keep) << 8 | self.rng.up_to(7) // ldr rX, [pc, #n]
            } else if self.rng.chance(8) {
                let kind = self.rng.of(&[0x9000, 0x9800]); // str and ldr by the stack pointer
                kind | self.free_register(keep) << 8 | self.rng.up_to(63)
            } else {
                self.one(Some(keep))
            };
            program.push(word);
        }
    }

    fn thumb_program(&mut self) -> Vec<u32> {
        // (Not longer than a conditional branch reaches.)
        let length = 4 + self.rng.up_to(self.options.length.min(200));
        let mut program = Vec::new();
        let shape = self.rng.up_to(9);
        if shape < 4 {
            self.fill_thumb(&mut program, length, 0);
        } else if shape < 7 {
            // A loop that r7 counts
            let before = self.rng.up_to(length / 3);
            self.fill_thumb(&mut program, before, 0);
            program.push(0x2700 | (2 + self.rng.up_to(3))); // movs r7, #n
            let start = program.len() as u32;
            let body = 2 + self.rng.up_to((length / 2).max(3));
            self.fill_thumb(&mut program, body, 1 << 7);
            program.push(0x3F01); // subs r7, #1
            let here = program.len() as u32;
            program.push(0xD100 | start.wrapping_sub(here + 2) & 0xFF); // bne
            let after = self.rng.up_to(length / 3);
            self.fill_thumb(&mut program, after, 0);
        } else {
            let with_stack = self.rng.chance(50);
            let stack = if with_stack { 1 << 13 } else { 0 };
            let [before, after] = [(); 2].map(|()| self.rng.up_to(length / 3));
            let twice = self.rng.chance(40);
            self.fill_thumb(&mut program, before, 0);
            let calls = if twice { 2 } else { 1 };
            let first = program.len();
            for _ in 0..calls {
                program.extend([0, 0]);
            }
            self.fill_thumb(&mut program, after, 0);
            let skip = program.len();
            program.push(0);
            let start = program.len();
            if with_stack {
                program.push(0xB510); // push {r4, lr}
            }
            let routine = 2 + self.rng.up_to((length / 3).max(3));
            self.fill_thumb(&mut program, routine, 1 << 14 | stack);
            // pop {r4, pc}, or bx lr or mov pc, lr
            program.push(if with_stack { 0xBD10 } else { self.rng.of(&[0x4770, 0x46F7]) });
            for call in 0..calls {
                let at = first + call * 2;
                let distance = (start - at - 2) as u32;
                program[at] = 0xF000 | distance >> 11;
                program[at + 1] = 0xF800 | distance & 0x7FF;
            }
            program[skip] = 0xE000 | (program.len() - skip - 2) as u32;
            let behind = 1 + self.rng.up_to(3);
            self.fill_thumb(&mut program, behind, 0);
        }
        if self.rng.chance(35) {
            let last = self.one(None);
            program.push(last);
        }
        program
    }
}

/// ldr, str, ldrb, strb
const WORD_OR_BYTE: [u32; 4] = [0x0590_0000, 0x0580_0000, 0x05D0_0000, 0x05C0_0000];

// What a program begins with

fn interesting_value(rng: &mut Rng) -> u32 {
    match rng.up_to(7) {
        0 => DATA_BASE + (rng.up_to(DATA_SIZE - 1) & !3),
        1 => DATA_BASE + rng.up_to(DATA_SIZE + 64) - 32,
        2 => rng.up_to(40),
        3 => rng.up_to(40).wrapping_neg(),
        4 => rng.of(&[0x8000_0000, 0x7FFF_FFFF]),
        _ => rng.word(),
    }
}

fn interesting_float(rng: &mut Rng) -> u32 {
    match rng.up_to(9) {
        0 => 0,
        1 => 0x8000_0000,
        2 => 0x7F80_0000,
        3 => 0x7FC0_0000 | rng.up_to(0xFFFF),
        4 => 0x7F80_0001 + rng.up_to(0xFFFF),
        5 => rng.up_to(0x7F_FFFF),
        6 => 0x3F80_0000,
        _ => rng.word(),
    }
}

pub fn make_start(rng: &mut Rng, options: &Options) -> CpuState {
    let mut state = CpuState::default();
    let ctx = &mut state.ctx;
    ctx.r.fill_with(|| interesting_value(rng));
    // A stack in the pages the code reaches by itself, more often than not
    if rng.chance(70) {
        ctx.r[13] = DATA_BASE + DATA_SIZE / 2 + (rng.up_to(0x400) & !3);
    }
    ctx.r[15] = CODE_BASE;
    ctx.fpr.fill_with(|| interesting_float(rng));
    // User mode, the four flags, the sticky flag and the four "greater or equal"
    ctx.cpsr = 0x10 | rng.word() & 0xF80F_0000 | if options.thumb { 0x20 } else { 0 };
    // Rounding mode, flush to zero, default NaN; now and then vectors of the old kind, also such as there are not
    ctx.fpscr = rng.up_to(15) << 22;
    if options.modes && rng.chance(25) {
        ctx.fpscr |= rng.up_to(7) << 16 | if rng.chance(25) { 3 << 20 } else { 0 };
    }
    (state.tls, state.uprw) = (rng.word(), rng.word());
    state
}

/// What the data holds when a program that was made up starts.
pub fn made_up_data() -> Vec<u8> {
    let data = (0..DATA_SIZE).map(|i| (i * 7 + (i >> 8)) as u8);
    // A page behind it that an access at its end may run into
    data.chain([0; 0x1000]).collect()
}

fn some_float(rng: &mut Rng) -> u32 {
    let value = if rng.chance(40) {
        rng.of(&[0.0, 1.0, -1.0, 0.5, 2.0, 1.0 / 3.0, 100.0])
    } else {
        (rng.up_to(20000) as f32 - 10000.0) / (1 + rng.up_to(99)) as f32
    };
    value.to_bits()
}
fn some_pointer(rng: &mut Rng) -> u32 {
    DATA_BASE + 0x400 + (rng.up_to(0x2B00) & !15)
}
/// A word as a game's memory and registers have them
fn some_word(rng: &mut Rng) -> u32 {
    match rng.up_to(99) {
        0..45 => some_pointer(rng),
        45..60 => rng.up_to(16),
        60..70 => rng.up_to(1),
        70..90 => some_float(rng),
        _ => rng.word(),
    }
}

/// Registers for a game's code that begins at `entry`, and memory.
pub fn make_corpus_start(rng: &mut Rng, entry: u32) -> (CpuState, Vec<u8>) {
    let mut data: Vec<u8> = (0..DATA_SIZE / 4).flat_map(|_| some_word(rng).to_le_bytes()).collect();
    data.extend([0; 0x1000]);
    let mut state = CpuState::default();
    let ctx = &mut state.ctx;
    ctx.r.fill_with(|| if rng.chance(70) { some_pointer(rng) } else { some_word(rng) });
    ctx.r[13] = DATA_BASE + DATA_SIZE - 0x800;
    ctx.r[14] = 0x100; // Nothing is there: the program stops.
    ctx.r[15] = entry;
    ctx.fpr.fill_with(|| some_float(rng));
    ctx.cpsr = 0x10 | rng.up_to(15) << 28;
    ctx.fpscr = if rng.chance(75) { 0x0300_0000 } else { rng.up_to(15) << 22 };
    (state, data)
}

/// A game's own code.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Corpus {
    pub words: std::collections::BTreeMap<u32, u32>,
    pub entries: Vec<u32>,
}

impl Corpus {
    /// Lines `w ADDRESS WORD` and `e ADDRESS`, hexadecimal. Others are passed over, as in the C++.
    pub fn parse(text: &str) -> Self {
        let mut corpus = Self::default();
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let what = parts.next();
            let numbers: Vec<u32> = parts.map_while(|part| u32::from_str_radix(part, 16).ok()).collect();
            match (what, &numbers[..]) {
                (Some("w"), [address, word, ..]) => {
                    corpus.words.insert(address & !3, *word);
                }
                (Some("e"), [address, ..]) => corpus.entries.push(*address),
                _ => {}
            }
        }
        corpus
    }
    pub fn load(path: &str) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
        let corpus = Self::parse(&text);
        if corpus.words.is_empty() || corpus.entries.is_empty() {
            return Err(format!("{path}: no code or no entries"));
        }
        Ok(corpus)
    }
    /// The pages it lies in, with what ends a program where it has no word.
    pub fn pages(&self) -> std::collections::BTreeMap<u32, Vec<u32>> {
        let mut pages = std::collections::BTreeMap::new();
        for (address, word) in &self.words {
            let page: &mut Vec<u32> = pages.entry(address & !0xFFF).or_insert_with(|| vec![STOP_WORD; 1024]);
            page[(address & 0xFFF) as usize / 4] = *word;
        }
        pages
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_what_they_are() {
        for (word, name) in [
            (0xE3A0_7403, "MOV_imm"),
            (0xE12F_FF1E, "BX"),
            (0xE8BD_8010, "LDM"),
            (0xEEF1_6A10, "VMRS"),
            (0xE191_0F9F, "LDREX"),
            (0xE0C0_00D4, "LDRD_imm"),
            (0xE4B1_0004, "LDRT"),
            (0xEE30_0A81, "VADD"),
            (STOP_WORD, "UDF"),
        ] {
            assert_eq!(encoding_of(word, false).map(|row| row.name), Some(name), "{word:08x}");
        }
        assert_eq!(encoding_of(0xDE00, true).map(|row| row.name), Some("UDF"));
        assert_eq!(describe(0x1A00_0003, false), "1a000003  B.ne v=3");
        assert_eq!(describe(0x4770, true), "4770  BX m=e");
    }

    #[test]
    fn a_corpus_is_read() {
        let corpus = Corpus::parse("w 100000 e12fff1e\ne 100000\n# w 1 2\nw 101008 1\nw zz\n");
        assert_eq!(corpus.entries, [0x10_0000]);
        assert_eq!(corpus.words.len(), 2);
        let pages = corpus.pages();
        assert_eq!(pages[&0x10_0000][..2], [0xE12F_FF1E, STOP_WORD]);
        assert_eq!(pages[&0x10_1000][2], 1);
        assert!(Corpus::load("no such file").is_err());
    }

    #[test]
    fn programs_end_in_what_ends_them() {
        let program = Program { thumb: true, code: vec![0x4770] };
        assert_eq!(program.image()[..6], [0x70, 0x47, 0x00, 0xDE, 0x00, 0xDE]);
        let program = Program::arm(&[1]);
        assert_eq!(program.image()[..8], [1, 0, 0, 0, 0xFE, 0xE7, 0xFE, 0xE7]);
        assert_eq!(program.image().len(), CODE_SIZE as usize);
    }
}
