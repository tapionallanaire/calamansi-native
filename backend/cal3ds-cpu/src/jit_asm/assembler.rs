// SPDX-License-Identifier: GPL-3.0-or-later
//! Writes A64.

/// The zero register, where an instruction takes it.
pub const ZR: u8 = 31;
/// The stack pointer, where an instruction takes that: bases of memory, and additions of immediates without flags.
pub const SP: u8 = 31;

/// Condition codes, the same for guest and host.
pub mod cond {
    pub const EQ: u8 = 0;
    pub const NE: u8 = 1;
    pub const CS: u8 = 2;
    pub const CC: u8 = 3;
    pub const MI: u8 = 4;
    pub const PL: u8 = 5;
    pub const VS: u8 = 6;
    pub const VC: u8 = 7;
    pub const HI: u8 = 8;
    pub const LS: u8 = 9;
    pub const GE: u8 = 10;
    pub const LT: u8 = 11;
    pub const GT: u8 = 12;
    pub const LE: u8 = 13;
    pub const AL: u8 = 14;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label(pub u32);

/// A branch or a literal does not reach where it should.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutOfReach;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostShift {
    Lsl,
    Lsr,
    Asr,
    Ror,
}

/// How an index or addend is made as wide as an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostExtend {
    Uxtb = 0,
    Uxth = 1,
    Uxtw = 2,
    /// All 64 bits as they are (LSL as an index).
    Uxtx = 3,
    Sxtb = 4,
    Sxth = 5,
    Sxtw = 6,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Indexing {
    Offset,
    Pre,
    Post,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Logic {
    And,
    Orr,
    Eor,
    Ands,
}

/// Which addition or subtraction: on 64 bits or 32, with the flags set or left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddSub {
    pub wide: bool,
    pub sub: bool,
    pub flags: bool,
}

impl AddSub {
    pub const ADD: Self = Self { wide: false, sub: false, flags: false };
    pub const SUB: Self = Self { wide: false, sub: true, flags: false };
    pub const ADDS: Self = Self { wide: false, sub: false, flags: true };
    pub const SUBS: Self = Self { wide: false, sub: true, flags: true };

    /// The same on 64 bits.
    pub const fn x(self) -> Self {
        Self { wide: true, ..self }
    }
    fn bits(self) -> u32 {
        sf(self.wide) | (self.sub as u32) << 30 | (self.flags as u32) << 29
    }
}

/// A load or store of one register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub load: bool,
    /// Log2 of the bytes, up to 3.
    pub size: u8,
    /// Loads of bytes and halfwords: with the sign, into 32 bits.
    pub sign: bool,
    /// From and to an S or D register.
    pub fp: bool,
}

impl Access {
    pub const LOAD_W: Self = Self { load: true, size: 2, sign: false, fp: false };
    pub const STORE_W: Self = Self { load: false, ..Self::LOAD_W };
    pub const LOAD_X: Self = Self { size: 3, ..Self::LOAD_W };
    pub const STORE_X: Self = Self { size: 3, ..Self::STORE_W };
    pub const LOAD_S: Self = Self { fp: true, ..Self::LOAD_W };
    pub const STORE_S: Self = Self { fp: true, ..Self::STORE_W };
    pub const LOAD_D: Self = Self { size: 3, ..Self::LOAD_S };
    pub const STORE_D: Self = Self { size: 3, ..Self::STORE_S };

    fn bits(self) -> u32 {
        debug_assert!(!self.sign || self.load && self.size < 2 && !self.fp);
        let opc = if self.sign { 3 } else { self.load as u32 };
        (self.size as u32) << 30 | (self.fp as u32) << 26 | opc << 22
    }
}

/// What a load or store of two registers moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairOf {
    W,
    X,
    S,
    D,
    Q,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    B26,
    B19,
    B14,
}
#[derive(Clone, Copy, Debug)]
struct Fixup {
    at: usize,
    reach: Reach,
    label: Label,
}
#[derive(Clone, Copy, Debug)]
struct Literal {
    at: usize,
    value: u32,
}

/// The host's instructions as words in a list: the code of a region is put together here and then placed. Branches
/// within it are to labels, which [`Assembler::finish`] fills in.
///
/// Registers are given by their number. `wide` means 64 bits. A `double` is one in the place of a single.
#[derive(Debug, Default)]
pub struct Assembler {
    pub code: Vec<u32>,
    /// Where the code begins that is put apart, in words.
    pub cold_start: Option<usize>,
    /// The words that refer from one side of `cold_start` to the other, from `finish` on.
    pub across: Vec<u32>,
    /// Byte offsets of the upper halves of constants that are to be host addresses of the guest's address space,
    /// from `finish` on. The lower half holds the guest's address.
    pub address_halves: Vec<u32>,
    labels: Vec<Option<usize>>,
    fixups: Vec<Fixup>,
    literals: Vec<Literal>,
    address_literals: Vec<Literal>,
}

fn sf(wide: bool) -> u32 {
    (wide as u32) << 31
}
fn double_bit(double: bool) -> u32 {
    (double as u32) << 22
}
fn rd(register: u8) -> u32 {
    debug_assert!(register < 32);
    register as u32
}
fn rn(register: u8) -> u32 {
    rd(register) << 5
}
fn ra(register: u8) -> u32 {
    rd(register) << 10
}
fn rm(register: u8) -> u32 {
    rd(register) << 16
}
fn cc(cond: u8) -> u32 {
    debug_assert!(cond < 16);
    (cond as u32) << 12
}
// An offset that does not fit would be an access somewhere else: these are checked in every build, as oaknut does.
fn imm9(offset: i32) -> u32 {
    assert!((-256..256).contains(&offset));
    (offset as u32 & 0x1FF) << 12
}
fn scaled12(scaled: u32) -> u32 {
    assert!(scaled < 4096);
    scaled << 10
}
/// `offset` in units of `bytes`, which it has to be a multiple of.
fn units(offset: u32, bytes: u32) -> u32 {
    assert!(offset.is_multiple_of(bytes));
    offset / bytes
}

/// Whether [`Assembler::add_sub_imm`] takes it.
pub const fn is_add_sub_imm(imm: u32) -> bool {
    imm < 4096 || imm & 0xFFF == 0 && imm < 1 << 24
}

/// The 13 bits (N, immr, imms) of a 64-bit logical immediate: a run of ones, turned, and repeated in elements of 2
/// to 64 bits. `None` where the value is no such thing.
pub const fn bit_imm64(value: u64) -> Option<u32> {
    if value == 0 || value == !0 {
        return None;
    }
    // The shortest element that repeats
    let mut size = 64;
    while size > 2 {
        let half = size / 2;
        if (value ^ value >> half) & ((1 << half) - 1) != 0 {
            break;
        }
        size = half;
    }
    // Turned right by this, the run of ones begins at bit 0. An element that repeats fills all 64 bits, so
    // they turn as the element does.
    let ones = (value & (!0 >> (64 - size))).count_ones();
    let start = if value & 1 == 0 { value.trailing_zeros() } else { 64 - value.leading_ones() } % size;
    let turned = value.rotate_right(start);
    if turned.trailing_ones() != ones {
        return None;
    }
    let n = (size == 64) as u32;
    let immr = (size - start) % size;
    let imms = !(size * 2 - 1) & 0x3F | (ones - 1);
    Some(n << 12 | immr << 6 | imms)
}
/// The same for 32 bits.
pub const fn bit_imm(value: u32) -> Option<u32> {
    bit_imm64((value as u64) << 32 | value as u64)
}

/// Whether [`Assembler::mov_imm`] needs one instruction only.
pub const fn is_one_instruction_imm(imm: u32) -> bool {
    imm >> 16 == 0 || imm & 0xFFFF == 0 || !imm >> 16 == 0 || !imm & 0xFFFF == 0 || bit_imm(imm).is_some()
}

impl Assembler {
    /// Empty again, with the memory it had.
    pub fn clear(&mut self) {
        self.code.clear();
        self.cold_start = None;
        self.across.clear();
        self.address_halves.clear();
        self.labels.clear();
        self.fixups.clear();
        self.literals.clear();
        self.address_literals.clear();
    }

    /// Bytes written so far.
    pub fn offset(&self) -> u32 {
        self.code.len() as u32 * 4
    }
    pub fn word(&mut self, instruction: u32) {
        self.code.push(instruction);
    }

    // Labels

    pub fn new_label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len() as u32 - 1)
    }
    pub fn bind(&mut self, label: Label) {
        self.labels[label.0 as usize] = Some(self.code.len());
    }
    pub fn is_bound(&self, label: Label) -> bool {
        self.labels[label.0 as usize].is_some()
    }
    /// In bytes. The label has to be bound.
    pub fn offset_of(&self, label: Label) -> u32 {
        self.position(label) as u32 * 4
    }
    fn position(&self, label: Label) -> usize {
        self.labels[label.0 as usize].expect("a label that is used is bound")
    }

    fn is_across(&self, from: usize, to: usize) -> bool {
        self.cold_start.is_some_and(|cold| (from < cold) != (to < cold))
    }

    /// The shortest branches reach nothing that is put apart: those to what has not been made yet go to a branch
    /// here instead. Call it where the code does not run into it.
    pub fn make_islands(&mut self) {
        let mut islands: Vec<(Label, Label)> = Vec::new();
        for i in 0..self.fixups.len() {
            let Fixup { reach, label: to, .. } = self.fixups[i];
            if reach != Reach::B14 || self.is_bound(to) {
                continue;
            }
            let island = match islands.iter().find(|(from, _)| *from == to) {
                Some((_, island)) => *island,
                None => {
                    let island = self.new_label();
                    islands.push((to, island));
                    self.bind(island);
                    self.branch(to);
                    island
                }
            };
            self.fixups[i].label = island;
        }
    }

    /// Puts the literals behind the code and fills in what refers to them and to labels. To be called once, at the
    /// end; after an error the code is of no use.
    pub fn finish(&mut self) -> Result<(), OutOfReach> {
        const B19: i64 = 1 << 18;
        let mut places: Vec<(u32, usize)> = Vec::new();
        for Literal { at, value } in std::mem::take(&mut self.literals) {
            let place = self.place_literal(&mut places, value, |code| code.push(value));
            self.refer_to_literal(at, place)?;
        }
        places.clear();
        for Literal { at, value } in std::mem::take(&mut self.address_literals) {
            let mut upper = None;
            let place = self.place_literal(&mut places, value, |code| {
                code.push(value);
                upper = Some(code.len() as u32 * 4);
                code.push(0);
            });
            self.address_halves.extend(upper);
            self.refer_to_literal(at, place)?;
        }
        for Fixup { at, reach, label } in std::mem::take(&mut self.fixups) {
            let to = self.position(label);
            let distance = to as i64 - at as i64;
            if self.is_across(at, to) {
                self.across.push(at as u32);
                if reach == Reach::B14 {
                    return Err(OutOfReach);
                }
            }
            let (limit, mask, shift) = match reach {
                Reach::B26 => (1 << 25, 0x3FF_FFFF, 0),
                Reach::B19 => (B19, 0x7_FFFF, 5),
                Reach::B14 => (1 << 13, 0x3FFF, 5),
            };
            if !(-limit..limit).contains(&distance) {
                return Err(OutOfReach);
            }
            self.code[at] |= (distance as u32 & mask) << shift;
        }
        Ok(())
    }

    /// Each value is there once.
    fn place_literal(
        &mut self,
        places: &mut Vec<(u32, usize)>,
        value: u32,
        write: impl FnOnce(&mut Vec<u32>),
    ) -> usize {
        if let Some((_, place)) = places.iter().find(|(known, _)| *known == value) {
            return *place;
        }
        let place = self.code.len();
        places.push((value, place));
        write(&mut self.code);
        place
    }
    fn refer_to_literal(&mut self, at: usize, place: usize) -> Result<(), OutOfReach> {
        let distance = place - at;
        if distance >= 1 << 18 {
            return Err(OutOfReach);
        }
        self.code[at] |= (distance as u32) << 5;
        if self.is_across(at, place) {
            self.across.push(at as u32);
        }
        Ok(())
    }

    // Arithmetic

    /// `imm` has to be an [`is_add_sub_imm`].
    pub fn add_sub_imm(&mut self, op: AddSub, d: u8, n: u8, imm: u32) {
        assert!(is_add_sub_imm(imm), "{imm:#x} does not fit into an addition");
        let field = if imm >= 4096 { 1 << 22 | imm >> 12 << 10 } else { imm << 10 };
        self.word(0x1100_0000 | op.bits() | field | rn(n) | rd(d));
    }
    pub fn add_sub_reg(&mut self, op: AddSub, d: u8, n: u8, m: u8, shift: HostShift, amount: u8) {
        debug_assert!(shift != HostShift::Ror && amount < if op.wide { 64 } else { 32 });
        self.word(0x0B00_0000 | op.bits() | (shift as u32) << 22 | rm(m) | (amount as u32) << 10 | rn(n) | rd(d));
    }
    /// The addend extended and then shifted left by up to 4. Takes the stack pointer for `n`.
    pub fn add_sub_ext(&mut self, op: AddSub, d: u8, n: u8, m: u8, extend: HostExtend, amount: u8) {
        debug_assert!(amount <= 4);
        self.word(0x0B20_0000 | op.bits() | rm(m) | (extend as u32) << 13 | ra(amount) | rn(n) | rd(d));
    }
    /// With the carry.
    pub fn adc_sbc(&mut self, op: AddSub, d: u8, n: u8, m: u8) {
        self.word(0x1A00_0000 | op.bits() | rm(m) | rn(n) | rd(d));
    }

    #[allow(clippy::too_many_arguments)] // The fields of the instruction.
    pub fn logic_reg(&mut self, op: Logic, invert: bool, d: u8, n: u8, m: u8, shift: HostShift, amount: u8) {
        debug_assert!(amount < 32);
        let op = (op as u32) << 29 | (shift as u32) << 22 | (invert as u32) << 21;
        self.word(0x0A00_0000 | op | rm(m) | ra(amount & 31) | rn(n) | rd(d));
    }
    /// `encoded` is from [`bit_imm`].
    pub fn logic_imm(&mut self, op: Logic, d: u8, n: u8, encoded: u32) {
        self.word(0x1200_0000 | (op as u32) << 29 | encoded << 10 | rn(n) | rd(d));
    }
    /// The two on 64 bits. `encoded` is from [`bit_imm64`].
    pub fn logic_reg_x(&mut self, op: Logic, invert: bool, d: u8, n: u8, m: u8) {
        self.word(0x8A00_0000 | (op as u32) << 29 | (invert as u32) << 21 | rm(m) | rn(n) | rd(d));
    }
    pub fn logic_imm_x(&mut self, op: Logic, d: u8, n: u8, encoded: u32) {
        self.word(0x9200_0000 | (op as u32) << 29 | encoded << 10 | rn(n) | rd(d));
    }

    /// Clears the upper half.
    pub fn mov(&mut self, d: u8, m: u8) {
        self.logic_reg(Logic::Orr, false, d, ZR, m, HostShift::Lsl, 0);
    }
    pub fn mov_x(&mut self, d: u8, m: u8) {
        self.logic_reg_x(Logic::Orr, false, d, ZR, m);
    }
    pub fn mov_imm(&mut self, d: u8, imm: u32) {
        let half = |half: u32| (half & 0xFFFF) << 5 | rd(d);
        if imm >> 16 == 0 {
            self.word(0x5280_0000 | half(imm));
        } else if imm & 0xFFFF == 0 {
            self.word(0x52A0_0000 | half(imm >> 16));
        } else if !imm >> 16 == 0 {
            self.word(0x1280_0000 | half(!imm));
        } else if !imm & 0xFFFF == 0 {
            self.word(0x12A0_0000 | half(!imm >> 16));
        } else if let Some(encoded) = bit_imm(imm) {
            self.logic_imm(Logic::Orr, d, ZR, encoded);
        } else {
            self.word(0x5280_0000 | half(imm));
            self.word(0x72A0_0000 | half(imm >> 16));
        }
    }
    /// All 64 bits, in as many instructions as there are quarters that are not zero.
    pub fn load_constant(&mut self, register: u8, value: u64) {
        let mut first = true;
        for part in 0..4 {
            let quarter = (value >> (16 * part)) as u32 & 0xFFFF;
            if quarter == 0 && !(part == 3 && first) {
                continue;
            }
            let op = if first { 0xD280_0000 } else { 0xF280_0000 };
            self.word(op | part << 21 | quarter << 5 | rd(register));
            first = false;
        }
    }
    /// 16 bits into the uppermost of a 64-bit register.
    pub fn movk_top(&mut self, d: u8, imm: u16) {
        self.word(0xF2E0_0000 | (imm as u32) << 5 | rd(d));
    }

    fn bitfield(&mut self, opc: u32, wide: bool, d: u8, n: u8, immr: u32, imms: u32) {
        debug_assert!(immr.max(imms) < if wide { 64 } else { 32 });
        let wide = if wide { 0x8040_0000 } else { 0 };
        self.word(0x1300_0000 | wide | opc << 29 | immr << 16 | imms << 10 | rn(n) | rd(d));
    }
    pub fn sbfm(&mut self, wide: bool, d: u8, n: u8, immr: u32, imms: u32) {
        self.bitfield(0, wide, d, n, immr, imms);
    }
    pub fn bfm(&mut self, wide: bool, d: u8, n: u8, immr: u32, imms: u32) {
        self.bitfield(1, wide, d, n, immr, imms);
    }
    pub fn ubfm(&mut self, wide: bool, d: u8, n: u8, immr: u32, imms: u32) {
        self.bitfield(2, wide, d, n, immr, imms);
    }
    /// The lowest `width` bits of `n` into those from `lsb` on of `d`.
    pub fn bfi(&mut self, wide: bool, d: u8, n: u8, lsb: u32, width: u32) {
        let size = if wide { 64 } else { 32 };
        self.bfm(wide, d, n, (size - lsb) & (size - 1), width - 1);
    }
    /// The bits from `lsb` on of `n` into the lowest of `d`.
    pub fn bfxil(&mut self, d: u8, n: u8, lsb: u32, width: u32) {
        self.bfm(false, d, n, lsb, lsb + width - 1);
    }
    pub fn ubfx(&mut self, d: u8, n: u8, lsb: u32, width: u32) {
        self.ubfm(false, d, n, lsb, lsb + width - 1);
    }
    pub fn sbfx(&mut self, d: u8, n: u8, lsb: u32, width: u32) {
        self.sbfm(false, d, n, lsb, lsb + width - 1);
    }
    pub fn extr(&mut self, d: u8, n: u8, m: u8, lsb: u32) {
        debug_assert!(lsb < 32);
        self.word(0x1380_0000 | rm(m) | lsb << 10 | rn(n) | rd(d));
    }

    /// By 0 to 31.
    pub fn shift_imm(&mut self, d: u8, n: u8, shift: HostShift, amount: u32) {
        match shift {
            HostShift::Lsl => self.ubfm(false, d, n, (32 - amount) & 31, 31 - amount),
            HostShift::Lsr => self.ubfm(false, d, n, amount, 31),
            HostShift::Asr => self.sbfm(false, d, n, amount, 31),
            HostShift::Ror => self.extr(d, n, n, amount),
        }
    }
    pub fn lsr_x(&mut self, d: u8, n: u8, amount: u32) {
        self.ubfm(true, d, n, amount, 63);
    }
    pub fn asr_x(&mut self, d: u8, n: u8, amount: u32) {
        self.sbfm(true, d, n, amount, 63);
    }
    /// The host looks at the lowest 5 or 6 bits of `m` only, the guest at 8.
    pub fn shift_reg(&mut self, wide: bool, d: u8, n: u8, m: u8, shift: HostShift) {
        self.word(0x1AC0_2000 | sf(wide) | rm(m) | (shift as u32) << 10 | rn(n) | rd(d));
    }

    /// `n` under the condition, or else `m`; for the next three `m + 1`, `!m` and `-m`.
    pub fn csel(&mut self, d: u8, n: u8, m: u8, cond: u8) {
        self.word(0x1A80_0000 | rm(m) | cc(cond) | rn(n) | rd(d));
    }
    pub fn csel_x(&mut self, d: u8, n: u8, m: u8, cond: u8) {
        self.word(0x9A80_0000 | rm(m) | cc(cond) | rn(n) | rd(d));
    }
    pub fn csinc(&mut self, d: u8, n: u8, m: u8, cond: u8) {
        self.word(0x1A80_0400 | rm(m) | cc(cond) | rn(n) | rd(d));
    }
    pub fn csinv(&mut self, d: u8, n: u8, m: u8, cond: u8) {
        self.word(0x5A80_0000 | rm(m) | cc(cond) | rn(n) | rd(d));
    }
    pub fn csneg(&mut self, d: u8, n: u8, m: u8, cond: u8) {
        self.word(0x5A80_0400 | rm(m) | cc(cond) | rn(n) | rd(d));
    }
    /// Compares `n` and `m` under the condition, or else sets the flags to `nzcv`.
    pub fn ccmp(&mut self, wide: bool, n: u8, m: u8, nzcv: u8, cond: u8) {
        debug_assert!(nzcv < 16);
        self.word(0x7A40_0000 | sf(wide) | rm(m) | cc(cond) | rn(n) | rd(nzcv));
    }
    /// The same with a number below 32.
    pub fn ccmp_imm(&mut self, wide: bool, n: u8, imm: u8, nzcv: u8, cond: u8) {
        debug_assert!(nzcv < 16);
        self.word(0x7A40_0800 | sf(wide) | rm(imm) | cc(cond) | rn(n) | rd(nzcv));
    }

    pub fn madd(&mut self, d: u8, n: u8, m: u8, a: u8) {
        self.word(0x1B00_0000 | rm(m) | ra(a) | rn(n) | rd(d));
    }
    /// 32 bits by 32, added to 64.
    pub fn smaddl(&mut self, d: u8, n: u8, m: u8, a: u8) {
        self.word(0x9B20_0000 | rm(m) | ra(a) | rn(n) | rd(d));
    }
    pub fn umaddl(&mut self, d: u8, n: u8, m: u8, a: u8) {
        self.word(0x9BA0_0000 | rm(m) | ra(a) | rn(n) | rd(d));
    }

    pub fn clz(&mut self, d: u8, n: u8) {
        self.word(0x5AC0_1000 | rn(n) | rd(d));
    }
    pub fn rev(&mut self, d: u8, n: u8) {
        self.word(0x5AC0_0800 | rn(n) | rd(d));
    }
    pub fn rev16(&mut self, d: u8, n: u8) {
        self.word(0x5AC0_0400 | rn(n) | rd(d));
    }

    // System registers

    pub fn mrs_nzcv(&mut self, d: u8) {
        self.word(0xD53B_4200 | rd(d));
    }
    pub fn msr_nzcv(&mut self, d: u8) {
        self.word(0xD51B_4200 | rd(d));
    }
    pub fn mrs_fpcr(&mut self, d: u8) {
        self.word(0xD53B_4400 | rd(d));
    }
    pub fn msr_fpcr(&mut self, d: u8) {
        self.word(0xD51B_4400 | rd(d));
    }
    pub fn mrs_fpsr(&mut self, d: u8) {
        self.word(0xD53B_4420 | rd(d));
    }
    pub fn msr_fpsr(&mut self, d: u8) {
        self.word(0xD51B_4420 | rd(d));
    }

    // Branches

    fn refer(&mut self, word: u32, reach: Reach, label: Label) {
        self.fixups.push(Fixup { at: self.code.len(), reach, label });
        self.word(word);
    }
    pub fn branch(&mut self, label: Label) {
        self.refer(0x1400_0000, Reach::B26, label);
    }
    pub fn bl(&mut self, label: Label) {
        self.refer(0x9400_0000, Reach::B26, label);
    }
    pub fn branch_if(&mut self, cond: u8, label: Label) {
        debug_assert!(cond < 16);
        self.refer(0x5400_0000 | cond as u32, Reach::B19, label);
    }
    pub fn cbz(&mut self, wide: bool, non_zero: bool, t: u8, label: Label) {
        self.refer(0x3400_0000 | sf(wide) | (non_zero as u32) << 24 | rd(t), Reach::B19, label);
    }
    /// The shortest reach of all, 32 KiB: see [`Self::make_islands`].
    pub fn tbz(&mut self, non_zero: bool, t: u8, bit: u8, label: Label) {
        debug_assert!(bit < 64);
        let bit = (bit as u32 >> 5) << 31 | (bit as u32 & 31) << 19;
        self.refer(0x3600_0000 | bit | (non_zero as u32) << 24 | rd(t), Reach::B14, label);
    }
    /// The address of the label.
    pub fn adr(&mut self, d: u8, label: Label) {
        self.refer(0x1000_0000 | rd(d), Reach::B19, label);
    }
    pub fn ret(&mut self, n: u8) {
        self.word(0xD65F_0000 | rn(n));
    }
    pub fn br(&mut self, n: u8) {
        self.word(0xD61F_0000 | rn(n));
    }
    pub fn blr(&mut self, n: u8) {
        self.word(0xD63F_0000 | rn(n));
    }

    // Memory

    /// At `scaled` times the size of the access.
    pub fn mem_unsigned(&mut self, access: Access, t: u8, n: u8, scaled: u32) {
        self.word(0x3900_0000 | access.bits() | scaled12(scaled) | rn(n) | rd(t));
    }
    /// At -256 to 255 bytes.
    pub fn mem_unscaled(&mut self, access: Access, t: u8, n: u8, offset: i32) {
        self.word(0x3800_0000 | access.bits() | imm9(offset) | rn(n) | rd(t));
    }
    /// Adds -256 to 255 bytes to `n`, before the access or after.
    pub fn mem_indexed(&mut self, access: Access, t: u8, n: u8, offset: i32, pre: bool) {
        self.word(0x3800_0400 | (pre as u32) << 11 | access.bits() | imm9(offset) | rn(n) | rd(t));
    }
    /// `scaled`: the index times the size of the access.
    pub fn mem_register(&mut self, access: Access, t: u8, n: u8, m: u8, extend: HostExtend, scaled: bool) {
        // The others are not encodings of a load or store
        debug_assert!(matches!(extend, HostExtend::Uxtw | HostExtend::Uxtx | HostExtend::Sxtw));
        let index = rm(m) | (extend as u32) << 13 | (scaled as u32) << 12;
        self.word(0x3820_0800 | access.bits() | index | rn(n) | rd(t));
    }
    /// At -64 to 63 times the size of one register, given in bytes.
    pub fn pair(&mut self, load: bool, of: PairOf, [t, t2]: [u8; 2], n: u8, offset: i32, indexing: Indexing) {
        let (bits, size) = match of {
            PairOf::W => (0x2800_0000, 4),
            PairOf::X => (0xA800_0000, 8),
            PairOf::S => (0x2C00_0000, 4),
            PairOf::D => (0x6C00_0000, 8),
            PairOf::Q => (0xAC00_0000, 16),
        };
        assert!(offset % size == 0 && (-64..64).contains(&(offset / size)), "pair at {offset}");
        let mode = match indexing {
            Indexing::Post => 1,
            Indexing::Offset => 2,
            Indexing::Pre => 3,
        };
        let offset = ((offset / size) as u32 & 0x7F) << 15;
        self.word(bits | mode << 23 | (load as u32) << 22 | offset | ra(t2) | rn(n) | rd(t));
    }

    /// The translators' own data, at an offset in bytes that is a multiple of the size.
    pub fn ldr_w(&mut self, t: u8, n: u8, offset: u32) {
        self.mem_unsigned(Access::LOAD_W, t, n, units(offset, 4));
    }
    pub fn str_w(&mut self, t: u8, n: u8, offset: u32) {
        self.mem_unsigned(Access::STORE_W, t, n, units(offset, 4));
    }
    pub fn ldr_x(&mut self, t: u8, n: u8, offset: u32) {
        self.mem_unsigned(Access::LOAD_X, t, n, units(offset, 8));
    }
    pub fn str_x(&mut self, t: u8, n: u8, offset: u32) {
        self.mem_unsigned(Access::STORE_X, t, n, units(offset, 8));
    }
    pub fn ldr_s(&mut self, t: u8, n: u8, offset: u32) {
        self.mem_unsigned(Access::LOAD_S, t, n, units(offset, 4));
    }
    pub fn str_s(&mut self, t: u8, n: u8, offset: u32) {
        self.mem_unsigned(Access::STORE_S, t, n, units(offset, 4));
    }
    pub fn ldr_d(&mut self, t: u8, n: u8, offset: u32) {
        self.mem_unsigned(Access::LOAD_D, t, n, units(offset, 8));
    }
    pub fn str_d(&mut self, t: u8, n: u8, offset: u32) {
        self.mem_unsigned(Access::STORE_D, t, n, units(offset, 8));
    }
    /// All 128 bits of a V register.
    pub fn mem_q(&mut self, load: bool, t: u8, n: u8, offset: u32) {
        self.word(0x3D80_0000 | (load as u32) << 22 | scaled12(units(offset, 16)) | rn(n) | rd(t));
    }

    /// A constant of the code's own, put behind it.
    pub fn ldr_literal_s(&mut self, t: u8, value: u32) {
        self.literals.push(Literal { at: self.code.len(), value });
        self.word(0x1C00_0000 | rd(t));
    }
    pub fn ldr_literal_w(&mut self, t: u8, value: u32) {
        self.literals.push(Literal { at: self.code.len(), value });
        self.word(0x1800_0000 | rd(t));
    }
    /// A guest address, as the host's: see [`Self::address_halves`].
    pub fn ldr_literal_address(&mut self, t: u8, value: u32) {
        self.address_literals.push(Literal { at: self.code.len(), value });
        self.word(0x5800_0000 | rd(t));
    }

    // Floating point

    fn fp2(&mut self, opcode: u32, double: bool, d: u8, n: u8, m: u8) {
        self.word(0x1E20_0800 | double_bit(double) | opcode << 12 | rm(m) | rn(n) | rd(d));
    }
    pub fn fmul(&mut self, double: bool, d: u8, n: u8, m: u8) {
        self.fp2(0, double, d, n, m);
    }
    pub fn fdiv(&mut self, double: bool, d: u8, n: u8, m: u8) {
        self.fp2(1, double, d, n, m);
    }
    pub fn fadd(&mut self, double: bool, d: u8, n: u8, m: u8) {
        self.fp2(2, double, d, n, m);
    }
    pub fn fsub(&mut self, double: bool, d: u8, n: u8, m: u8) {
        self.fp2(3, double, d, n, m);
    }
    pub fn fnmul(&mut self, double: bool, d: u8, n: u8, m: u8) {
        self.fp2(8, double, d, n, m);
    }
    fn fp1(&mut self, opcode: u32, double: bool, d: u8, n: u8) {
        self.word(0x1E20_4000 | double_bit(double) | opcode << 15 | rn(n) | rd(d));
    }
    pub fn fmov(&mut self, double: bool, d: u8, n: u8) {
        self.fp1(0, double, d, n);
    }
    pub fn fabs(&mut self, double: bool, d: u8, n: u8) {
        self.fp1(1, double, d, n);
    }
    pub fn fneg(&mut self, double: bool, d: u8, n: u8) {
        self.fp1(2, double, d, n);
    }
    pub fn fsqrt(&mut self, double: bool, d: u8, n: u8) {
        self.fp1(3, double, d, n);
    }
    pub fn fcvt_to_double(&mut self, d: u8, n: u8) {
        self.word(0x1E22_C000 | rn(n) | rd(d));
    }
    pub fn fcvt_to_single(&mut self, d: u8, n: u8) {
        self.word(0x1E62_4000 | rn(n) | rd(d));
    }
    /// `signals`: for quiet NaNs too.
    pub fn fcmp(&mut self, double: bool, signals: bool, n: u8, m: u8) {
        self.word(0x1E20_2000 | double_bit(double) | rm(m) | rn(n) | (signals as u32) << 4);
    }
    pub fn fcmp_zero(&mut self, double: bool, signals: bool, n: u8) {
        self.word(0x1E20_2008 | double_bit(double) | rn(n) | (signals as u32) << 4);
    }
    /// The bits as they are.
    pub fn fmov_to_w(&mut self, d: u8, n: u8) {
        self.word(0x1E26_0000 | rn(n) | rd(d));
    }
    pub fn fmov_from_w(&mut self, d: u8, n: u8) {
        self.word(0x1E27_0000 | rn(n) | rd(d));
    }
    /// Single to integer, towards zero, and back, both in S registers.
    pub fn fcvtz_s(&mut self, unsigned: bool, d: u8, n: u8) {
        self.word(0x5EA1_B800 | (unsigned as u32) << 29 | rn(n) | rd(d));
    }
    pub fn cvtf_s(&mut self, unsigned: bool, d: u8, n: u8) {
        self.word(0x5E21_D800 | (unsigned as u32) << 29 | rn(n) | rd(d));
    }
    /// Double to integer, towards zero, and back, the integer in a W register.
    pub fn fcvtz_d_to_w(&mut self, unsigned: bool, d: u8, n: u8) {
        self.word(0x1E78_0000 | (unsigned as u32) << 16 | rn(n) | rd(d));
    }
    pub fn cvtf_w_to_d(&mut self, unsigned: bool, d: u8, n: u8) {
        self.word(0x1E62_0000 | (unsigned as u32) << 16 | rn(n) | rd(d));
    }
    /// The first 32-bit lane of `n` into the second of `d`.
    pub fn ins_lane1(&mut self, d: u8, n: u8) {
        self.word(0x6E0C_0400 | rn(n) | rd(d));
    }
    /// The second lane of `n` as a single.
    pub fn dup_lane1(&mut self, d: u8, n: u8) {
        self.word(0x5E0C_0400 | rn(n) | rd(d));
    }

    // Other cores

    /// Acquires what a store with release put there.
    pub fn ldar_w(&mut self, t: u8, n: u8) {
        self.word(0x88DF_FC00 | rn(n) | rd(t));
    }
    pub fn ldaxr_w(&mut self, t: u8, n: u8) {
        self.word(0x885F_FC00 | rn(n) | rd(t));
    }
    /// `status` is 0 afterwards if it was stored.
    pub fn stlxr_w(&mut self, status: u8, t: u8, n: u8) {
        self.word(0x8800_FC00 | rm(status) | rn(n) | rd(t));
    }
    pub fn dmb_ish(&mut self) {
        self.word(0xD503_3BBF);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use HostShift::*;

    /// What each method writes, and what clang makes of the text.
    #[test]
    fn writes_what_clang_writes() {
        type Case = (u32, &'static str, fn(&mut Assembler));
        #[rustfmt::skip]
        let cases: &[Case] = &[
            (0x112A_F041, "add w1, w2, #0xabc", |a| a.add_sub_imm(AddSub::ADD, 1, 2, 0xABC)),
            (0xF16A_F041, "subs x1, x2, #0xabc, lsl #12", |a| a.add_sub_imm(AddSub::SUBS.x(), 1, 2, 0xAB_C000)),
            (0xD104_83FF, "sub sp, sp, #0x120", |a| a.add_sub_imm(AddSub::SUB.x(), SP, SP, 0x120)),
            (0x2B03_0041, "adds w1, w2, w3", |a| a.add_sub_reg(AddSub::ADDS, 1, 2, 3, Lsl, 0)),
            (0x4B43_7C41, "sub w1, w2, w3, lsr #31", |a| a.add_sub_reg(AddSub::SUB, 1, 2, 3, Lsr, 31)),
            (0x8B83_A041, "add x1, x2, x3, asr #40", |a| a.add_sub_reg(AddSub::ADD.x(), 1, 2, 3, Asr, 40)),
            (0x8B23_4321, "add x1, x25, w3, uxtw", |a| a.add_sub_ext(AddSub::ADD.x(), 1, 25, 3, HostExtend::Uxtw, 0)),
            (0xCB23_ABE1, "sub x1, sp, w3, sxth #2", |a| a.add_sub_ext(AddSub::SUB.x(), 1, SP, 3, HostExtend::Sxth, 2)),
            (0x1A03_0041, "adc w1, w2, w3", |a| a.adc_sbc(AddSub::ADD, 1, 2, 3)),
            (0x7A03_0041, "sbcs w1, w2, w3", |a| a.adc_sbc(AddSub::SUBS, 1, 2, 3)),
            (0xBA03_0041, "adcs x1, x2, x3", |a| a.adc_sbc(AddSub::ADDS.x(), 1, 2, 3)),
            (0x6AC3_1441, "ands w1, w2, w3, ror #5", |a| a.logic_reg(Logic::Ands, false, 1, 2, 3, Ror, 5)),
            (0x0A23_1041, "bic w1, w2, w3, lsl #4", |a| a.logic_reg(Logic::And, true, 1, 2, 3, Lsl, 4)),
            (0x2A23_0041, "orn w1, w2, w3", |a| a.logic_reg(Logic::Orr, true, 1, 2, 3, Lsl, 0)),
            (0x4A83_0441, "eor w1, w2, w3, asr #1", |a| a.logic_reg(Logic::Eor, false, 1, 2, 3, Asr, 1)),
            (0xCA03_0041, "eor x1, x2, x3", |a| a.logic_reg_x(Logic::Eor, false, 1, 2, 3)),
            (0xEA23_0041, "bics x1, x2, x3", |a| a.logic_reg_x(Logic::Ands, true, 1, 2, 3)),
            (0x1208_9C41, "and w1, w2, #0xff00ff00", |a| a.logic_imm(Logic::And, 1, 2, bit_imm(0xFF00_FF00).unwrap())),
            (0x7201_0441, "ands w1, w2, #0x80000001", |a| a.logic_imm(Logic::Ands, 1, 2, bit_imm(0x8000_0001).unwrap())),
            (0x9240_7C41, "and x1, x2, #0xffffffff", |a| a.logic_imm_x(Logic::And, 1, 2, bit_imm64(0xFFFF_FFFF).unwrap())),
            (0xB244_1C41, "orr x1, x2, #0xf00000000000000f", |a| a.logic_imm_x(Logic::Orr, 1, 2, bit_imm64(0xF000_0000_0000_000F).unwrap())),
            (0x2A02_03E1, "mov w1, w2", |a| a.mov(1, 2)),
            (0xAA02_03E1, "mov x1, x2", |a| a.mov_x(1, 2)),
            (0x5282_4681, "movz w1, #0x1234", |a| a.mov_imm(1, 0x1234)),
            (0x52A2_4681, "movz w1, #0x1234, lsl #16", |a| a.mov_imm(1, 0x1234_0000)),
            (0x1282_4681, "movn w1, #0x1234", |a| a.mov_imm(1, 0xFFFF_EDCB)),
            (0x12A2_4681, "movn w1, #0x1234, lsl #16", |a| a.mov_imm(1, 0xEDCB_FFFF)),
            (0x321D_4FE1, "orr w1, wzr, #0x7ffff8", |a| a.mov_imm(1, 0x007F_FFF8)),
            (0xF2F5_79A1, "movk x1, #0xabcd, lsl #48", |a| a.movk_top(1, 0xABCD)),
            (0x1303_2441, "sbfm w1, w2, #3, #9", |a| a.sbfm(false, 1, 2, 3, 9)),
            (0xD361_BC41, "ubfm x1, x2, #33, #47", |a| a.ubfm(true, 1, 2, 33, 47)),
            (0x3318_0C41, "bfi w1, w2, #8, #4", |a| a.bfi(false, 1, 2, 8, 4)),
            (0xB360_7C41, "bfi x1, x2, #32, #32", |a| a.bfi(true, 1, 2, 32, 32)),
            (0x3300_1841, "bfi w1, w2, #0, #7", |a| a.bfi(false, 1, 2, 0, 7)),
            (0x3308_2C41, "bfxil w1, w2, #8, #4", |a| a.bfxil(1, 2, 8, 4)),
            (0x5308_2C41, "ubfx w1, w2, #8, #4", |a| a.ubfx(1, 2, 8, 4)),
            (0x1310_7C41, "sbfx w1, w2, #16, #16", |a| a.sbfx(1, 2, 16, 16)),
            (0x1383_2441, "extr w1, w2, w3, #9", |a| a.extr(1, 2, 3, 9)),
            (0x531B_6841, "lsl w1, w2, #5", |a| a.shift_imm(1, 2, Lsl, 5)),
            (0x5300_7C41, "lsl w1, w2, #0", |a| a.shift_imm(1, 2, Lsl, 0)),
            (0x531F_7C41, "lsr w1, w2, #31", |a| a.shift_imm(1, 2, Lsr, 31)),
            (0x1305_7C41, "asr w1, w2, #5", |a| a.shift_imm(1, 2, Asr, 5)),
            (0x1382_1441, "ror w1, w2, #5", |a| a.shift_imm(1, 2, Ror, 5)),
            (0xD368_FC41, "lsr x1, x2, #40", |a| a.lsr_x(1, 2, 40)),
            (0x9368_FC41, "asr x1, x2, #40", |a| a.asr_x(1, 2, 40)),
            (0x1AC3_2041, "lsl w1, w2, w3", |a| a.shift_reg(false, 1, 2, 3, Lsl)),
            (0x9AC3_2441, "lsr x1, x2, x3", |a| a.shift_reg(true, 1, 2, 3, Lsr)),
            (0x1AC3_2841, "asr w1, w2, w3", |a| a.shift_reg(false, 1, 2, 3, Asr)),
            (0x1AC3_2C41, "ror w1, w2, w3", |a| a.shift_reg(false, 1, 2, 3, Ror)),
            (0x1A83_8041, "csel w1, w2, w3, hi", |a| a.csel(1, 2, 3, cond::HI)),
            (0x9A83_D041, "csel x1, x2, x3, le", |a| a.csel_x(1, 2, 3, cond::LE)),
            (0x1A83_B441, "csinc w1, w2, w3, lt", |a| a.csinc(1, 2, 3, cond::LT)),
            (0x5A83_4041, "csinv w1, w2, w3, mi", |a| a.csinv(1, 2, 3, cond::MI)),
            (0x5A83_6441, "csneg w1, w2, w3, vs", |a| a.csneg(1, 2, 3, cond::VS)),
            (0x7A42_1025, "ccmp w1, w2, #5, ne", |a| a.ccmp(false, 1, 2, 5, cond::NE)),
            (0xFA5F_A828, "ccmp x1, #31, #8, ge", |a| a.ccmp_imm(true, 1, 31, 8, cond::GE)),
            (0x1B03_1041, "madd w1, w2, w3, w4", |a| a.madd(1, 2, 3, 4)),
            (0x1B03_7C41, "mul w1, w2, w3", |a| a.madd(1, 2, 3, ZR)),
            (0x9B23_1041, "smaddl x1, w2, w3, x4", |a| a.smaddl(1, 2, 3, 4)),
            (0x9BA3_1041, "umaddl x1, w2, w3, x4", |a| a.umaddl(1, 2, 3, 4)),
            (0x5AC0_1041, "clz w1, w2", |a| a.clz(1, 2)),
            (0x5AC0_0841, "rev w1, w2", |a| a.rev(1, 2)),
            (0x5AC0_0441, "rev16 w1, w2", |a| a.rev16(1, 2)),
            (0xD53B_4201, "mrs x1, nzcv", |a| a.mrs_nzcv(1)),
            (0xD51B_4201, "msr nzcv, x1", |a| a.msr_nzcv(1)),
            (0xD53B_4401, "mrs x1, fpcr", |a| a.mrs_fpcr(1)),
            (0xD51B_4401, "msr fpcr, x1", |a| a.msr_fpcr(1)),
            (0xD53B_4421, "mrs x1, fpsr", |a| a.mrs_fpsr(1)),
            (0xD51B_4421, "msr fpsr, x1", |a| a.msr_fpsr(1)),
            (0xD65F_03C0, "ret", |a| a.ret(30)),
            (0xD61F_0060, "br x3", |a| a.br(3)),
            (0xD63F_0060, "blr x3", |a| a.blr(3)),
            (0x3940_1441, "ldrb w1, [x2, #5]", |a| a.mem_unsigned(Access { size: 0, ..Access::LOAD_W }, 1, 2, 5)),
            (0x79C0_1441, "ldrsh w1, [x2, #10]", |a| a.mem_unsigned(Access { size: 1, sign: true, ..Access::LOAD_W }, 1, 2, 5)),
            (0x7900_1441, "strh w1, [x2, #10]", |a| a.mem_unsigned(Access { size: 1, ..Access::STORE_W }, 1, 2, 5)),
            (0xB850_0041, "ldur w1, [x2, #-256]", |a| a.mem_unscaled(Access::LOAD_W, 1, 2, -256)),
            (0xBC00_3041, "stur s1, [x2, #3]", |a| a.mem_unscaled(Access::STORE_S, 1, 2, 3)),
            (0xB85F_CC41, "ldr w1, [x2, #-4]!", |a| a.mem_indexed(Access::LOAD_W, 1, 2, -4, true)),
            (0xFC0F_F441, "str d1, [x2], #255", |a| a.mem_indexed(Access::STORE_D, 1, 2, 255, false)),
            (0x38E3_4B21, "ldrsb w1, [x25, w3, uxtw]", |a| a.mem_register(Access { size: 0, sign: true, ..Access::LOAD_W }, 1, 25, 3, HostExtend::Uxtw, false)),
            (0xB823_DB21, "str w1, [x25, w3, sxtw #2]", |a| a.mem_register(Access::STORE_W, 1, 25, 3, HostExtend::Sxtw, true)),
            (0xF863_7B01, "ldr x1, [x24, x3, lsl #3]", |a| a.mem_register(Access::LOAD_X, 1, 24, 3, HostExtend::Uxtx, true)),
            (0xBC63_4B21, "ldr s1, [x25, w3, uxtw]", |a| a.mem_register(Access::LOAD_S, 1, 25, 3, HostExtend::Uxtw, false)),
            (0x2960_0861, "ldp w1, w2, [x3, #-256]", |a| a.pair(true, PairOf::W, [1, 2], 3, -256, Indexing::Offset)),
            (0xA9BF_0BE1, "stp x1, x2, [sp, #-16]!", |a| a.pair(false, PairOf::X, [1, 2], SP, -16, Indexing::Pre)),
            (0xA8DF_8BE1, "ldp x1, x2, [sp], #504", |a| a.pair(true, PairOf::X, [1, 2], SP, 504, Indexing::Post)),
            (0x2D1F_8861, "stp s1, s2, [x3, #252]", |a| a.pair(false, PairOf::S, [1, 2], 3, 252, Indexing::Offset)),
            (0x6D41_0861, "ldp d1, d2, [x3, #16]", |a| a.pair(true, PairOf::D, [1, 2], 3, 16, Indexing::Offset)),
            (0xAD1F_8BE1, "stp q1, q2, [sp, #1008]", |a| a.pair(false, PairOf::Q, [1, 2], SP, 1008, Indexing::Offset)),
            (0xB97F_FC41, "ldr w1, [x2, #16380]", |a| a.ldr_w(1, 2, 16380)),
            (0xB900_0841, "str w1, [x2, #8]", |a| a.str_w(1, 2, 8)),
            (0xF940_0441, "ldr x1, [x2, #8]", |a| a.ldr_x(1, 2, 8)),
            (0xF900_0441, "str x1, [x2, #8]", |a| a.str_x(1, 2, 8)),
            (0xBD40_0841, "ldr s1, [x2, #8]", |a| a.ldr_s(1, 2, 8)),
            (0xBD00_0841, "str s1, [x2, #8]", |a| a.str_s(1, 2, 8)),
            (0xFD40_0441, "ldr d1, [x2, #8]", |a| a.ldr_d(1, 2, 8)),
            (0xFD00_0441, "str d1, [x2, #8]", |a| a.str_d(1, 2, 8)),
            (0x3DC0_0841, "ldr q1, [x2, #32]", |a| a.mem_q(true, 1, 2, 32)),
            (0x3D80_0841, "str q1, [x2, #32]", |a| a.mem_q(false, 1, 2, 32)),
            (0x1E23_0841, "fmul s1, s2, s3", |a| a.fmul(false, 1, 2, 3)),
            (0x1E63_1841, "fdiv d1, d2, d3", |a| a.fdiv(true, 1, 2, 3)),
            (0x1E23_2841, "fadd s1, s2, s3", |a| a.fadd(false, 1, 2, 3)),
            (0x1E63_3841, "fsub d1, d2, d3", |a| a.fsub(true, 1, 2, 3)),
            (0x1E23_8841, "fnmul s1, s2, s3", |a| a.fnmul(false, 1, 2, 3)),
            (0x1E20_4041, "fmov s1, s2", |a| a.fmov(false, 1, 2)),
            (0x1E60_C041, "fabs d1, d2", |a| a.fabs(true, 1, 2)),
            (0x1E21_4041, "fneg s1, s2", |a| a.fneg(false, 1, 2)),
            (0x1E61_C041, "fsqrt d1, d2", |a| a.fsqrt(true, 1, 2)),
            (0x1E22_C041, "fcvt d1, s2", |a| a.fcvt_to_double(1, 2)),
            (0x1E62_4041, "fcvt s1, d2", |a| a.fcvt_to_single(1, 2)),
            (0x1E22_2020, "fcmp s1, s2", |a| a.fcmp(false, false, 1, 2)),
            (0x1E62_2030, "fcmpe d1, d2", |a| a.fcmp(true, true, 1, 2)),
            (0x1E60_2028, "fcmp d1, #0.0", |a| a.fcmp_zero(true, false, 1)),
            (0x1E20_2038, "fcmpe s1, #0.0", |a| a.fcmp_zero(false, true, 1)),
            (0x1E26_0041, "fmov w1, s2", |a| a.fmov_to_w(1, 2)),
            (0x1E27_0041, "fmov s1, w2", |a| a.fmov_from_w(1, 2)),
            (0x5EA1_B841, "fcvtzs s1, s2", |a| a.fcvtz_s(false, 1, 2)),
            (0x7EA1_B841, "fcvtzu s1, s2", |a| a.fcvtz_s(true, 1, 2)),
            (0x5E21_D841, "scvtf s1, s2", |a| a.cvtf_s(false, 1, 2)),
            (0x7E21_D841, "ucvtf s1, s2", |a| a.cvtf_s(true, 1, 2)),
            (0x1E78_0041, "fcvtzs w1, d2", |a| a.fcvtz_d_to_w(false, 1, 2)),
            (0x1E79_0041, "fcvtzu w1, d2", |a| a.fcvtz_d_to_w(true, 1, 2)),
            (0x1E62_0041, "scvtf d1, w2", |a| a.cvtf_w_to_d(false, 1, 2)),
            (0x1E63_0041, "ucvtf d1, w2", |a| a.cvtf_w_to_d(true, 1, 2)),
            (0x6E0C_0441, "mov v1.s[1], v2.s[0]", |a| a.ins_lane1(1, 2)),
            (0x5E0C_0441, "mov s1, v2.s[1]", |a| a.dup_lane1(1, 2)),
            (0x88DF_FC41, "ldar w1, [x2]", |a| a.ldar_w(1, 2)),
            (0x885F_FC41, "ldaxr w1, [x2]", |a| a.ldaxr_w(1, 2)),
            (0x8801_FC62, "stlxr w1, w2, [x3]", |a| a.stlxr_w(1, 2, 3)),
            (0xD503_3BBF, "dmb ish", |a| a.dmb_ish()),
        ];
        for (word, text, write) in cases {
            let mut a = Assembler::default();
            write(&mut a);
            assert_eq!(a.code, [*word], "{text}: {:08x?}", a.code);
        }
    }

    #[test]
    fn constants() {
        let mut a = Assembler::default();
        a.load_constant(1, 0);
        a.load_constant(1, 0x5678_0000_1234);
        a.mov_imm(1, 0x1234_5678);
        assert_eq!(a.code, [0xD2E0_0001, 0xD282_4681, 0xF2CA_CF01, 0x528A_CF01, 0x72A2_4681]);
        for imm in
            [0, 1, 0xFFFF, 0x1_0000, 0xFFFF_0001, 0x1234_FFFF, 0x00FF_FF00, 0x0101_0101, 0x1234_5678, 0x8001_0001]
        {
            a.clear();
            a.mov_imm(1, imm);
            assert_eq!(a.code.len() == 1, is_one_instruction_imm(imm), "{imm:#x}");
        }
        assert!(is_add_sub_imm(4095) && is_add_sub_imm(0xFF_F000));
        assert!(!is_add_sub_imm(4097) && !is_add_sub_imm(0x100_0000));
    }

    /// `DecodeBitMasks` of the manual, bit by bit.
    fn bit_mask(encoded: u32) -> Option<u64> {
        let (n, immr, imms) = (encoded >> 12, encoded >> 6 & 63, encoded & 63);
        let len = (n << 6 | !imms & 63).checked_ilog2()?;
        let levels = (1 << len) - 1;
        if len == 0 || imms & levels == levels {
            return None;
        }
        let size = 1 << len;
        Some((0..64).filter(|b| (b + (immr & levels)) % size <= imms & levels).fold(0, |v, b| v | 1 << b))
    }

    #[test]
    fn logical_immediates_are_all_there_are() {
        let all: std::collections::HashSet<u64> = (0..1 << 13).filter_map(bit_mask).collect();
        assert_eq!(all.len(), 5334); // Known number of 64-bit ones.
        for &value in &all {
            assert_eq!(bit_imm64(value).and_then(bit_mask), Some(value), "{value:#x}");
            // Whatever is one or two bits off, or cut in half, is one only if it is in the list too.
            for bit in 0..64 {
                for other in [value ^ 1 << bit, value ^ 3 << bit] {
                    assert_eq!(bit_imm64(other).is_some(), all.contains(&other), "{other:#x}");
                }
            }
            let half = value as u32;
            let double = (half as u64) << 32 | half as u64;
            assert_eq!(bit_imm(half).is_some(), all.contains(&double), "{half:#x}");
            // In 32 bits there is no N.
            assert!(bit_imm(half).is_none_or(|encoded| encoded < 1 << 12));
        }
        assert_eq!((bit_imm(0), bit_imm(!0), bit_imm64(0), bit_imm64(!0)), (None, None, None, None));
    }

    #[test]
    fn branches_reach_their_labels() {
        let mut a = Assembler::default();
        let (top, end) = (a.new_label(), a.new_label());
        a.bind(top);
        a.branch_if(cond::NE, end);
        a.cbz(false, false, 1, end);
        a.cbz(true, true, 2, top);
        a.tbz(false, 3, 5, top);
        a.tbz(true, 4, 33, end);
        a.adr(5, end);
        a.bl(top);
        a.branch(end);
        assert!(a.is_bound(top) && !a.is_bound(end));
        a.bind(end);
        a.ret(30);
        assert_eq!((a.offset_of(end), a.offset()), (32, 36));
        a.finish().unwrap();
        #[rustfmt::skip]
        assert_eq!(a.code, [
            0x5400_0101, 0x3400_00E1, 0xB5FF_FFC2, 0x362F_FFA3, 0xB708_0084, 0x1000_0065, 0x97FF_FFFA, 0x1400_0001,
            0xD65F_03C0,
        ]);
        assert!(a.across.is_empty());
    }

    #[test]
    fn literals_are_shared() {
        let mut a = Assembler::default();
        a.ldr_literal_s(1, 0x3F80_0000);
        a.ldr_literal_w(2, 0x1234_5678);
        a.ldr_literal_s(3, 0x3F80_0000);
        a.ldr_literal_address(4, 0x0010_0000);
        a.ldr_literal_address(5, 0x0010_0000);
        a.cold_start = Some(3);
        a.finish().unwrap();
        #[rustfmt::skip]
        assert_eq!(a.code, [
            0x1C00_00A1, 0x1800_00A2, 0x1C00_0063, 0x5800_0084, 0x5800_0065, 0x3F80_0000, 0x1234_5678, 0x0010_0000, 0,
        ]);
        assert_eq!(a.address_halves, [32]);
        assert_eq!(a.across, [0, 1, 2]);
        a.clear();
        assert_eq!((a.offset(), a.cold_start, a.across.len(), a.address_halves.len()), (0, None, 0, 0));
    }

    #[test]
    fn islands_carry_short_branches_to_cold_code() {
        let short = |islands: bool| {
            let mut a = Assembler::default();
            let (near, far) = (a.new_label(), a.new_label());
            a.tbz(false, 1, 0, far);
            a.tbz(true, 2, 1, far);
            a.tbz(false, 3, 2, near);
            a.ret(30);
            if islands {
                a.make_islands();
            }
            a.bind(near);
            a.ret(30);
            a.cold_start = Some(a.code.len());
            a.bind(far);
            a.ret(30);
            (a.finish(), a)
        };
        let (result, a) = short(true);
        assert_eq!(result, Ok(()));
        #[rustfmt::skip]
        assert_eq!(a.code, [
            0x3600_0081, 0x3708_0062, 0x3610_0063, 0xD65F_03C0, 0x1400_0003, 0x1400_0001, 0xD65F_03C0, 0xD65F_03C0,
        ]);
        assert_eq!(a.across, [4]);
        assert_eq!(short(false).0, Err(OutOfReach));
    }

    #[test]
    fn says_when_it_does_not_reach() {
        for (reach, write) in [
            (1 << 13, (|a, l| a.tbz(false, 0, 0, l)) as fn(&mut Assembler, Label)),
            (1 << 18, |a, l| a.branch_if(0, l)),
        ] {
            for (distance, result) in [(reach - 1, Ok(())), (reach, Err(OutOfReach))] {
                let mut a = Assembler::default();
                let label = a.new_label();
                write(&mut a, label);
                a.code.resize(distance, 0);
                a.bind(label);
                assert_eq!(a.finish(), result);
            }
            // Backwards it is one more.
            for (distance, result) in [(reach, Ok(())), (reach + 1, Err(OutOfReach))] {
                let mut a = Assembler::default();
                let label = a.new_label();
                a.bind(label);
                a.code.resize(distance, 0);
                write(&mut a, label);
                assert_eq!(a.finish(), result);
            }
        }
        for (distance, result) in [((1 << 18) - 1, Ok(())), (1 << 18, Err(OutOfReach))] {
            for write in [Assembler::ldr_literal_w, Assembler::ldr_literal_address] {
                let mut a = Assembler::default();
                write(&mut a, 0, 1);
                a.code.resize(distance, 0);
                assert_eq!(a.finish(), result);
                // Forwards: the sign bit of the distance stays clear.
                assert!(result.is_err() || a.code[0] & 0xFF_FFE0 == 0x7F_FFE0);
            }
        }
    }
}
