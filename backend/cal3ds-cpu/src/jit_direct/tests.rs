// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-direct-translator`: tests. None of them runs the code, so they work on every host.

use super::*;

fn mix(hash: u64, value: u64) -> u64 {
    (hash.rotate_left(5) ^ value).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// A program at some address, with what is known of its places made up from their addresses.
#[derive(Clone)]
struct Image {
    base: u32,
    words: Vec<u32>,
    seed: u64,
    /// One place of so many, a power of two. 0: none.
    known: u64,
    checked: u64,
    read_only: u64,
}
impl Image {
    fn new(base: u32, words: &[u32]) -> Self {
        Self { base, words: words.to_vec(), seed: 0, known: 0, checked: 0, read_only: 0 }
    }
    fn is_one_of(&self, addr: VAddr, what: u64, of: u64) -> bool {
        of != 0 && (mix(self.seed ^ what, addr.0 as u64) >> 32) & (of - 1) == 0
    }
}
impl Guest for Image {
    fn read_code(&self, addr: VAddr) -> Option<u32> {
        self.words.get(addr.0.wrapping_sub(self.base) as usize / 4).copied()
    }
    fn read_only_word(&self, addr: VAddr) -> Option<u32> {
        self.read_code(addr).filter(|_| self.is_one_of(addr, 1, self.read_only))
    }
    fn is_known(&self, location: Location) -> bool {
        self.is_one_of(location.pc(), 2, self.known)
    }
    fn is_checked(&self, pc: VAddr) -> bool {
        self.is_one_of(pc, 3, self.checked)
    }
}

// Against the C++

struct Random(u64);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ z >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ z >> 31) as u32
    }
    fn below(&mut self, limit: u32) -> u32 {
        self.next() % limit
    }
    fn one_in(&mut self, n: u32) -> bool {
        self.below(n) == 0
    }
}

/// Instructions without their conditions: the bits that are always so, and those that may be anything.
#[rustfmt::skip]
const SHAPES: [(u32, u32); 77] = [
    // Data processing with a number, a register, a shifted one, one shifted by a register
    (0x0200_0000, 0x01FF_FFFF), (0x0280_0000, 0x000F_F0FF), (0x0240_0000, 0x000F_F0FF), (0x0210_0000, 0x01EF_EFFF),
    (0x0000_0000, 0x01FF_FFEF), (0x0010_0000, 0x01EF_E00F), (0x0080_0000, 0x000F_700F), (0x0000_0010, 0x01EF_7F6F),
    // Moves
    (0x01A0_0000, 0x0000_700F), (0x01A0_0000, 0x0000_F00F), (0x03A0_0000, 0x0000_70FF), (0x01B0_0000, 0x0000_7FEF),
    (0x03E0_0000, 0x0000_7001), (0x01E0_0000, 0x0000_700F), (0x03A0_0000, 0x0000_7001), (0x03B0_0000, 0x0000_7FFF),
    // Comparisons
    (0x0350_0000, 0x000F_00FF), (0x0350_0000, 0x000F_0000), (0x0150_0000, 0x000F_000F), (0x0310_0000, 0x000F_0FFF),
    (0x0310_0001, 0x000F_0F00), (0x0110_0000, 0x000F_0FEF), (0x0130_0000, 0x000F_0FEF), (0x0370_0000, 0x000F_00FF),
    // With the carry
    (0x02A0_0000, 0x005F_70FF), (0x00A0_0060, 0x005F_700F), (0x01A0_0060, 0x0010_700F),
    // Multiplications
    (0x0000_0090, 0x001F_7F0F), (0x0020_0090, 0x001F_7F0F), (0x0080_0090, 0x006F_7F0F), (0x0160_0080, 0x000F_0F6F),
    (0x0120_00A0, 0x000F_0F4F), (0x0750_F010, 0x000F_0F2F),
    // Extension, packing, reversal
    (0x06A0_0070, 0x005F_7C0F), (0x06AF_0070, 0x0050_7C0F), (0x0680_0010, 0x000F_7FCF), (0x06BF_0F30, 0x0000_708F),
    (0x06FF_0FB0, 0x0000_700F), (0x016F_0F10, 0x0000_700F),
    // Words and bytes, with a number, near, near and next to each other, by a register, by an index
    (0x0400_0000, 0x01FF_FFFF), (0x0590_0000, 0x000F_703C), (0x0580_0000, 0x000F_703C), (0x0591_0000, 0x0000_F00C),
    (0x0581_0000, 0x0000_700C), (0x059D_0000, 0x0000_707C), (0x0600_0000, 0x01FF_FFEF), (0x0790_0100, 0x000F_700F),
    (0x0780_0100, 0x000F_700F), (0x07D0_0000, 0x000F_700F), (0x079F_0100, 0x0000_700F), (0x0490_0004, 0x000F_7000),
    // Constants near the PC
    (0x059F_0000, 0x0000_70FC), (0x059F_0000, 0x0000_F0FC), (0x0D9F_0A00, 0x0040_F11F),
    // Halfwords, signed ones, double words
    (0x0000_00B0, 0x01FF_7F4F), (0x01D0_00B0, 0x000F_7F4F), (0x0140_00D0, 0x00BF_6F2F), (0x0100_00D0, 0x00AF_602F),
    // Many registers
    (0x0800_0000, 0x01BF_FFFF), (0x08B0_0000, 0x000F_00FF), (0x092D_4000, 0x0000_1FFF), (0x08BD_0000, 0x0000_5FFF),
    // Floating point: one, many, arithmetic, moves and conversions, comparisons, to and from core registers
    (0x0D00_0A00, 0x00DF_F1FF), (0x0D91_0A00, 0x0040_3003), (0x0C80_0A00, 0x007F_F10F), (0x0D20_0A00, 0x005F_F10F),
    (0x0E00_0A00, 0x00FF_F1EF), (0x0E30_0A00, 0x0040_F0EF), (0x0E00_0A00, 0x004F_F1EF), (0x0EB0_0A40, 0x004F_F1AF),
    (0x0EB4_0A40, 0x0041_F1AF), (0x0E00_0A10, 0x001F_7080), (0x0C40_0A10, 0x001F_712F), (0x0EF1_FA10, 0),
    // The rest: FPSCR, the words of a thread, hints
    (0x0EF1_0A10, 0x0000_7000), (0x0E1D_0F10, 0x0000_70E0), (0x0320_F000, 0x0000_0007),
];

fn random_program(random: &mut Random) -> Image {
    let len = [8, 40, 200, 900][random.below(4) as usize];
    let base = match random.below(8) {
        0 => 0,
        1 => 0u32.wrapping_sub(len * 4),
        _ => 0x0010_0000 + random.below(1 << 20) * 4,
    };
    let mut cond = 14;
    let mut branches = 4 + random.below(20);
    // So much code that not every branch reaches where it should
    let bulky = random.one_in(32);
    if bulky && random.one_in(2) {
        branches = 400;
    }
    // Comparisons that only the branch behind them looks at
    let compares = random.one_in(4);
    let mut branch_next = false;
    let words = (0..len)
        .map(|at| {
            // Often the same condition again
            if random.one_in(2) {
                cond = if random.one_in(3) { random.below(14) } else { 14 };
            }
            if compares && !branch_next && random.one_in(3) {
                branch_next = true;
                return match random.below(3) {
                    0 => 0xE350_0000 | random.below(15) << 16,
                    1 => 0xE310_0000 | 1 << random.below(8) | random.below(16) << 8 | random.below(15) << 16,
                    _ => 0xE150_0000 | random.below(15) << 16 | random.below(15),
                };
            }
            if std::mem::take(&mut branch_next) {
                cond = if random.one_in(2) { random.below(2) } else { random.below(14) };
                let to = (at + random.below(20)).saturating_sub(10).min(len);
                return cond << 28 | 0x0A00_0000 | to.wrapping_sub(at + 2) & 0xFF_FFFF;
            }
            let word = if random.one_in(branches) {
                let distance = if random.one_in(3) { len } else { 24 };
                let to = (at + random.below(distance * 2 + 1)).saturating_sub(distance).min(len);
                let direct = to.wrapping_sub(at + 2) & 0xFF_FFFF;
                match random.below(12) {
                    0 | 1 => 0x0B00_0000 | direct,
                    2 => 0x012F_FF1E,
                    3 => 0x012F_FF10 | random.below(15),
                    4 => 0x012F_FF30 | random.below(15),
                    5 => [0x01A0_F00E, 0x08BD_8010, 0x049D_F004, 0x079F_F101][random.below(4) as usize],
                    _ => 0x0A00_0000 | direct,
                }
            } else if random.one_in(60) {
                let cond = if random.one_in(8) { cond } else { 14 };
                return cond << 28 | 0x0EE1_0A10 | random.below(15) << 12;
            } else if random.one_in(100) {
                // Zero (as a constant), SVC, or anything
                return [0, 0xEF00_0000, random.next()][random.below(3) as usize];
            } else if bulky && !random.one_in(3) {
                0x0C80_0A20 | random.below(2) << 20 | random.below(15) << 16
            } else {
                let (fixed, free) = SHAPES[random.below(SHAPES.len() as u32) as usize];
                fixed | random.next() & free
            };
            word | cond << 28
        })
        .collect();
    Image {
        base,
        words,
        seed: random.next() as u64,
        known: [0, 32, 256][random.below(3) as usize],
        checked: [0, 0, 8][random.below(3) as usize],
        read_only: [0, 1, 2][random.below(3) as usize],
    }
}

/// The configuration is made of these bits, as in the C++ that the results come from.
fn config_of(bits: u32) -> Config {
    let bit = |n: u32| bits >> n & 1 != 0;
    Config {
        // As in the state of the C++, but for the stack
        layout: Layout {
            pc: 84,
            fp_registers: 96,
            fpscr_nzcv: 20,
            thread_words: 360,
            dispatch_table: 1176,
            page_access: 1200,
        },
        thread_words: if bit(0) { 0b1100 } else { 0 },
        alu_interworks: !bit(1),
        always_little_endian: bit(16),
        hook_hint_instructions: bit(2),
        count_cycles: !bit(3),
        link_blocks: !bit(4),
        guard_size: [0, 1 << 31, 1 << 33, 1 << 34][(bits >> 5 & 3) as usize],
        pinned_fp_registers: [24, 16, 0, 24][(bits >> 7 & 3) as usize],
        most_instructions: if bit(9) { 40 } else { 512 },
        entry_table: !bit(10),
        host_returns: !bit(11),
        literal_constants: !bit(12),
        literal_addresses: !bit(13),
        merge_time: !bit(14),
        cold_apart: !bit(15),
    }
}

/// How the games run, and that with two bits changed.
fn random_config(random: &mut Random) -> u32 {
    let games = 1 | 3 << 5;
    match random.below(3) {
        0 => games,
        _ => games ^ 1 << random.below(17) ^ 1 << random.below(17),
    }
}

fn random_entry(random: &mut Random, image: &Image) -> Location {
    let fpscr = match random.below(6) {
        0 => random.next() & Location::FPSCR_MODES,
        1 => 0x0301_0000 | random.below(4) << 16,
        2 => 0,
        _ => 0x03C0_0000,
    };
    let at = random.below(image.words.len() as u32);
    let big_endian = if random.one_in(8) { 1 << 9 } else { 0 };
    Location::new(VAddr(image.base.wrapping_add(at * 4)), big_endian, fpscr)
}

/// All of a region as numbers, in the order in which the C++ gives them.
fn numbers(region: Option<&Region>) -> Vec<u64> {
    let Some(region) = region else {
        return vec![0];
    };
    let mut all = vec![1, region.num_instructions as u64, region.cold_start.unwrap_or(u32::MAX) as u64];
    let mut list = |name: u64, items: &mut dyn Iterator<Item = u64>| {
        let from = all.len();
        all.extend(items);
        all.push(name << 32 | (all.len() - from) as u64);
    };
    list(1, &mut region.code.iter().map(|word| *word as u64));
    list(2, &mut region.relocations.iter().map(|r| (r.offset as u64) << 8 | r.target as u64));
    list(
        3,
        &mut region
            .links
            .iter()
            .flat_map(|l| [l.target.0, (l.offset as u64) << 32 | l.otherwise as u64, l.is_call as u64]),
    );
    list(4, &mut region.entries.iter().flat_map(|(location, at)| [location.0, *at as u64]));
    list(5, &mut region.guest_ranges.iter().map(|(first, last)| (first.0 as u64) << 32 | last.0 as u64));
    list(6, &mut region.read_only_words.iter().map(|address| address.0 as u64));
    list(7, &mut region.guest_code.iter().map(|(first, end)| (first.0 as u64) << 32 | end.0 as u64));
    list(
        8,
        &mut region.origins.iter().map(|(at, origin)| {
            let origin = match origin {
                Origin::Instruction(pc) => pc.0,
                Origin::BlockEnd(pc) => pc.0 | 1,
                Origin::Cold => 2,
            };
            (*at as u64) << 32 | origin as u64
        }),
    );
    list(9, &mut region.across.iter().map(|word| *word as u64));
    all
}

fn hash_of_programs(count: u64) -> u64 {
    (0..count).fold(0, |hash, case| {
        let mut random = Random(case << 32);
        let image = random_program(&mut random);
        let config = config_of(random_config(&mut random));
        let entry = random_entry(&mut random, &image);
        numbers(translate(&config, &image, entry).as_ref()).into_iter().fold(hash, mix)
    })
}

/// The same programs through the C++ (dynarmic 957e9563b7e1, built for the PC) gave these hashes: every word of code
/// and all that goes with it is the same.
#[test]
fn agrees_with_the_cpp() {
    assert_eq!(hash_of_programs(20_000), 0xA6E4_44E0_959B_3428);
}
#[test]
#[ignore = "takes 15 seconds"]
fn agrees_with_the_cpp_on_more() {
    assert_eq!(hash_of_programs(300_000), 0x3C34_4A18_0A2C_B533);
}

// By hand. The words of the host as `llvm-objdump` reads them.

const BASE: u32 = 0x0010_0000;
const BX_LR: u32 = 0xE12F_FF1E;
/// What the games run with.
const RUN_FAST: u32 = 0x03C0_0000;

fn games() -> Config {
    config_of(1 | 3 << 5)
}
fn at(pc: u32) -> Location {
    Location::new(VAddr(pc), 0, RUN_FAST)
}
fn region_of(config: &Config, image: &Image) -> Region {
    translate(config, image, at(BASE)).expect("the first instruction is supported")
}
fn code_at(region: &Region, pc: u32) -> &[u32] {
    let of = |origin| region.origins.iter().position(|(_, o)| *o == origin).unwrap();
    let i = of(Origin::Instruction(VAddr(pc)));
    &region.code[region.origins[i].0 as usize / 4..region.origins[i + 1].0 as usize / 4]
}
fn goes_to(region: &Region, offset: u32) -> Option<LinkTarget> {
    region.relocations.iter().find(|relocation| relocation.offset == offset).map(|relocation| relocation.target)
}

/// A branch back is paid for, taken, and looks at the time after that: the loop is left at its first instruction, not
/// at the one behind it.
#[test]
fn a_loop_looks_at_the_time_after_its_branch() {
    // subs r0, r0, #1; bne to it; bx lr
    let region = region_of(&games(), &Image::new(BASE, &[0xE250_0001, 0x1AFF_FFFD, BX_LR]));
    let expected = [
        0x7100_04E7, // subs w7, w7, #1
        0xD100_0B5A, // sub x26, x26, #2
        0x5400_0060, // b.eq 0x14
        0xB6FF_FFBA, // tbz x26, #63, 0x0
        0x1400_0006, // b 0x28
        0xD100_075A, // sub x26, x26, #1
    ];
    assert_eq!(region.code[..6], expected);
    assert_eq!(region.code[0x28 / 4], 0x52A0_0210, "mov w16, #0x100000");
    assert_eq!(goes_to(&region, 0x2C), Some(LinkTarget::Exit));
}

/// An access by an index makes its base a host address, but not if it has to look at the page: base and index together
/// may go around the end of the address space.
#[test]
fn a_checked_access_by_an_index_has_a_guest_address() {
    // ldr r0, [r1, r2, lsl #2]; str r0, [r1]
    let mut image = Image::new(BASE, &[0xE791_0102, 0xE581_0000, BX_LR]);
    let region = region_of(&games(), &image);
    // add x8, x25, w8, uxtw; ldr w7, [x8, w9, sxtw #2]
    assert_eq!(code_at(&region, BASE), [0x8B28_4328, 0xB869_D907]);

    image.checked = 1;
    let region = region_of(&games(), &image);
    let expected = [
        0x0B09_0910, // add w16, w8, w9, lsl #2
        0x530C_7E1E, // lsr w30, w16, #12
        0xF942_5BF1, // ldr x17, [sp, #1200]
        0x387E_4A3E, // ldrb w30, [x17, w30, uxtw]
        0x3400_01BE, // cbz w30, 0x44
        0xB870_4B27, // ldr w7, [x25, w16, uxtw]
    ];
    assert_eq!(code_at(&region, BASE), expected);
    let slow = region.relocations.iter().filter(|relocation| relocation.target == LinkTarget::SlowAccess);
    assert_eq!(slow.count(), 2);
}

/// Not as in the C++, which forgets that an access with a register rotated through the carry needs the carry: there a
/// comparison of floats under the same condition right before it leaves its own.
#[test]
fn a_rotated_offset_has_the_carry_of_before_a_float_comparison() {
    // vcmpeq s0, s1; ldreq r0, [r1, r2, rrx]; cmp r0, #0
    let region = region_of(&games(), &Image::new(BASE, &[0x0EB4_0A60, 0x0791_0062, 0xE350_0000, BX_LR]));
    let compare = code_at(&region, BASE);
    assert_eq!(compare.first(), Some(&0xD53B_4202), "mrs x2, nzcv");
    assert_eq!(compare.last(), Some(&0xD51B_4202), "msr nzcv, x2");
}

/// The block behind the last instruction of the address space is the one at address zero.
#[test]
fn a_block_goes_on_around_the_end_of_the_address_space() {
    // cmp r0, #1; beq 0; at 0: adc r0, r0, r0; bx lr
    let end = 0xFFFF_FFF8;
    let image = Image::new(end, &[0xE350_0001, 0x0AFF_FFFF, 0xE0A0_0000, BX_LR]);
    let region = translate(&games(), &image, at(end)).unwrap();
    assert_eq!(region.entries, [(at(end), 0x10), (at(0), 0)]);
    assert_eq!(region.links, []);
    assert_eq!(region.code[0x24 / 4], 0x17FF_FFF7, "b 0x0, as in the C++");
}

/// The registers of the C++ state are at a multiple of 8, so nothing of the comparison above has this.
#[test]
fn doubles_may_be_at_an_odd_word_of_the_state() {
    let mut config = games();
    config.layout.fp_registers = 68;
    // vneg.f64 d12, d13
    let region = region_of(&config, &Image::new(BASE, &[0xEEB1_CB4D, BX_LR]));
    // ldur d0, [x28, #172]; fneg d1, d0; stur d1, [x28, #164]
    assert_eq!(code_at(&region, BASE), [0xFC4A_C380, 0x1E61_4001, 0xFC0A_4381]);
}

/// A call leaves an entry behind it, and has a jump of its own for as long as its target is not there.
#[test]
fn a_call_returns_into_the_region() {
    // push {r4, lr}; bl; pop {r4, pc}
    let region = region_of(&games(), &Image::new(BASE, &[0xE92D_4010, 0xEB00_0100, 0xE8BD_8010]));
    assert_eq!(region.code[0xC / 4], 0x9400_0006, "bl 0x24");
    let link = BlockLink { target: at(BASE + 0x40C), offset: 0xC, is_call: true, otherwise: 0x24 };
    assert_eq!(region.links, [link]);
    assert_eq!(region.entries, [(at(BASE), 0), (at(BASE + 8), 0x10)]);
}

#[test]
fn nothing_comes_of_what_is_not_supported() {
    let translated = |words: &[u32]| translate(&games(), &Image::new(BASE, words), at(BASE)).is_some();
    // SVC, VMSR under a condition, memory that is not there
    assert!(!translated(&[0xEF00_0000]));
    assert!(!translated(&[0x0EE1_1A10, BX_LR]));
    assert!(!translated(&[]));
    assert!(supports(&games(), at(BASE), BX_LR) && !supports(&games(), at(BASE), 0xEF00_0000));
}
