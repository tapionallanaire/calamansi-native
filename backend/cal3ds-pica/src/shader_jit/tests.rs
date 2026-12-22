// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-shader-jit-a64`: the instructions on every host, and what they do on arm64.
//!
//! `tests/video_core/shader.cpp` runs its cases on the interpreter and on the JIT. The interpreter has its own tests
//! beside it with the values expected there, so here the JIT has to do what the interpreter does.

use super::assembler::*;
use super::compiler::{Code, compile};
use crate::shader::PROGRAM_WORDS;

fn boxed(words: &[u32]) -> Box<[u32; PROGRAM_WORDS]> {
    let mut memory: Box<[u32; PROGRAM_WORDS]> = bytemuck::zeroed_box();
    memory[..words.len()].copy_from_slice(words);
    memory
}
/// SplitMix64, high half dropped.
struct Random(u64);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) as u32
    }
    fn below(&mut self, end: u32) -> u32 {
        self.next() % end
    }
}

/// Text of each instruction and what the assembler here makes of it.
fn instructions() -> Vec<(&'static str, u32)> {
    let mut list = Vec::new();
    let mut add = |text, emit: &dyn Fn(&mut Assembler)| {
        let mut asm = Assembler::default();
        emit(&mut asm);
        let [word] = asm.words[..] else { panic!("{text}") };
        list.push((text, word));
    };
    for (text, op) in [
        ("fadd v1.4s, v2.4s, v19.4s", FADD_V),
        ("fmul v1.4s, v2.4s, v19.4s", FMUL_V),
        ("fmulx v1.4s, v2.4s, v19.4s", FMULX_V),
        ("faddp v1.4s, v2.4s, v19.4s", FADDP_V),
        ("cmeq v1.4s, v2.4s, v19.4s", CMEQ_V),
        ("fcmge v1.4s, v2.4s, v19.4s", FCMGE_V),
        ("fcmgt v1.4s, v2.4s, v19.4s", FCMGT_V),
        ("and v1.16b, v2.16b, v19.16b", AND_V),
        ("orr v1.16b, v2.16b, v19.16b", ORR_V),
        ("bif v1.16b, v2.16b, v19.16b", BIF_V),
        ("fadd s1, s2, s19", FADD_S),
        ("fsub s1, s2, s19", FSUB_S),
        ("fmul s1, s2, s19", FMUL_S),
        ("fdiv s1, s2, s19", FDIV_S),
        ("fmax s1, s2, s19", FMAX_S),
        ("fmin s1, s2, s19", FMIN_S),
        ("add w1, w2, w19", ADD_W),
        ("orr x1, x2, x19", ORR_X),
        ("add x1, x2, x19, lsl #8", ADD_X_LSL8),
        ("ldr q1, [x2, x19, lsl #4]", LDR_Q_INDEXED),
    ] {
        add(text, &|asm| asm.rrr(op, 1, 2, 19));
    }
    for (text, op) in [
        ("fneg v1.4s, v2.4s", FNEG_V),
        ("frintm v1.4s, v2.4s", FRINTM_V),
        ("fcvtzs v1.4s, v2.4s", FCVTZS_V),
        ("faddp s1, v2.2s", FADDP_S),
        ("fsqrt s1, s2", FSQRT_S),
        ("fmov s1, w2", FMOV_S_W),
        ("fmov w1, s2", FMOV_W_S),
        ("fcvtns w1, s2", FCVTNS_W_S),
        ("scvtf s1, w2", SCVTF_S_W),
        ("eor x1, x2, #1", EOR_X_1),
        ("and w1, w2, #0x7f", AND_W_7F),
        ("and w1, w2, #0x7fffff", AND_W_7FFFFF),
        ("orr w1, w2, #0x3f800000", ORR_W_3F800000),
        ("lsl w1, w2, #23", LSL_W_23),
    ] {
        add(text, &|asm| asm.rr(op, 1, 2));
    }
    add("tst x2, x19", &|asm| asm.rrr(TST_X, 0, 2, 19));
    add("fcmp s2, s19", &|asm| asm.rrr(FCMP_S, 0, 2, 19));
    add("fcmp s2, #0.0", &|asm| asm.rr(FCMP_S_ZERO, 0, 2));
    add("orr x1, x2, xzr", &|asm| asm.rr(MOV_X, 1, 2));
    add("fmov v14.4s, #1.0", &|asm| asm.word(FMOV_V_ONE | 14));
    add("ret", &|asm| asm.word(RET));
    add("br x2", &|asm| asm.rr(BR, 0, 2));
    add("add w1, w2, #4095", &|asm| asm.rri(ADD_W_IMM, 1, 2, 4095));
    add("mov x29, sp", &|asm| asm.rri(ADD_X_IMM, 29, SP, 0));
    add("add sp, sp, #63, lsl #12", &|asm| asm.rri(ADD_X_IMM_LSL12, SP, SP, 63));
    add("sub w1, w2, #127", &|asm| asm.rri(SUB_W_IMM, 1, 2, 127));
    add("subs w1, w2, #1", &|asm| asm.rri(SUBS_W_IMM, 1, 2, 1));
    add("cmp w2, #256", &|asm| asm.cmp(SUBS_W_IMM, 2, 256));
    add("cmp x2, #1", &|asm| asm.cmp(SUBS_X_IMM, 2, 1));
    add("ldrb w1, [x2, #1037]", &|asm| asm.mem(LDRB, 1, 2, 1037));
    add("strb w1, [x2, #1037]", &|asm| asm.mem(STRB, 1, 2, 1037));
    add("ldr w1, [x2, #1028]", &|asm| asm.mem(LDR_W, 1, 2, 1028));
    add("str w1, [x2, #1028]", &|asm| asm.mem(STR_W, 1, 2, 1028));
    add("ldr x1, [sp]", &|asm| asm.mem(LDR_X, 1, SP, 0));
    add("str x1, [sp, #8]", &|asm| asm.mem(STR_X, 1, SP, 8));
    add("str s1, [x2, #1000]", &|asm| asm.mem(STR_S, 1, 2, 1000));
    add("str d1, [x2, #1000]", &|asm| asm.mem(STR_D, 1, 2, 1000));
    add("ldr q1, [x2, #1520]", &|asm| asm.mem(LDR_Q, 1, 2, 1520));
    add("str q1, [x2, #1520]", &|asm| asm.mem(STR_Q, 1, 2, 1520));
    add("stp x4, x30, [sp, #-16]!", &|asm| asm.push(4, 30));
    add("ldp xzr, x30, [sp], #16", &|asm| asm.pop(ZR, 30));
    add("mov x4, #4350", &|asm| asm.movz(4, 4350));
    add("mov x4, #-1", &|asm| asm.mov_minus_one(4));
    add("csel w4, w10, wzr, lo", &|asm| asm.csel_w(4, 10, ZR, Cond::Lo));
    add("cset x13, eq", &|asm| asm.cset_x(13, Cond::Eq));
    add("cset x13, ne", &|asm| asm.cset_x(13, Cond::Ne));
    add("cset x13, mi", &|asm| asm.cset_x(13, Cond::Mi));
    add("cset x13, ls", &|asm| asm.cset_x(13, Cond::Ls));
    add("cset x13, gt", &|asm| asm.cset_x(13, Cond::Gt));
    add("cset x13, ge", &|asm| asm.cset_x(13, Cond::Ge));
    add("ubfx w1, w2, #16, #8", &|asm| asm.ubfx_w(1, 2, 16, 8));
    add("dup v1.4s, v2.s[3]", &|asm| asm.dup_v(1, 2, 3));
    add("mov s1, v2.s[2]", &|asm| asm.dup_s(1, 2, 2));
    add("mov v1.s[3], v2.s[1]", &|asm| asm.ins(1, 3, 2, 1));
    add("mov v1.s[3], wzr", &|asm| asm.ins_w(1, 3, ZR));
    add("mov w11, v1.s[1]", &|asm| asm.umov_w(11, 1, 1));
    list
}

/// Words that the assembler of the NDK makes of the same text.
const FROM_THE_NDK: &[u32] = &[
    0x4E33D441, 0x6E33DC41, 0x4E33DC41, 0x6E33D441, 0x6EB38C41, 0x6E33E441, 0x6EB3E441, 0x4E331C41, 0x4EB31C41,
    0x6EF31C41, 0x1E332841, 0x1E333841, 0x1E330841, 0x1E331841, 0x1E334841, 0x1E335841, 0x0B130041, 0xAA130041,
    0x8B132041, 0x3CF37841, 0x6EA0F841, 0x4E219841, 0x4EA1B841, 0x7E30D841, 0x1E21C041, 0x1E270041, 0x1E260041,
    0x1E200041, 0x1E220041, 0xD2400041, 0x12001841, 0x12005841, 0x32091841, 0x53092041, 0xEA13005F, 0x1E332040,
    0x1E202048, 0xAA1F0041, 0x4F03F60E, 0xD65F03C0, 0xD61F0040, 0x113FFC41, 0x910003FD, 0x9140FFFF, 0x5101FC41,
    0x71000441, 0x7104005F, 0xF100045F, 0x39503441, 0x39103441, 0xB9440441, 0xB9040441, 0xF94003E1, 0xF90007E1,
    0xBD03E841, 0xFD01F441, 0x3DC17C41, 0x3D817C41, 0xA9BF7BE4, 0xA8C17BFF, 0xD2821FC4, 0x92800004, 0x1A9F3144,
    0x9A9F17ED, 0x9A9F07ED, 0x9A9F57ED, 0x9A9F87ED, 0x9A9FD7ED, 0x9A9FB7ED, 0x53105C41, 0x4E1C0441, 0x5E140441,
    0x6E1C2441, 0x4E1C1FE1, 0x0E0C3C2B,
];

#[test]
fn instructions_are_those_of_the_ndk() {
    let list = instructions();
    for (i, (text, word)) in list.iter().enumerate() {
        assert_eq!(FROM_THE_NDK.get(i), Some(word), "{text} is {word:#010X}");
    }
    assert_eq!(list.len(), FROM_THE_NDK.len());
}

#[test]
fn branches_and_literals_reach_where_they_should() {
    let mut asm = Assembler::default();
    let (before, behind) = (asm.new_label(), asm.new_label());
    asm.bind(before);
    asm.word(0x3F80_0000);
    asm.b(before);
    asm.bl(behind);
    asm.b_if(Cond::Vs, before);
    asm.b_if(Cond::Eq, behind);
    asm.load_literal(2, 0);
    asm.bind(behind);
    asm.fill_in_branches();
    assert_eq!(asm.words[1..], [0x17FF_FFFF, 0x9400_0004, 0x54FF_FFA6, 0x5400_0040, 0x1CFF_FF62]);
    assert_eq!(asm.place(behind), 6);
}

/// Whatever a game loads becomes code: scopes that overlap, that end behind the memory or before they begin.
#[test]
fn every_program_compiles() {
    let mut r = Random(1);
    let check = |program: &[u32; PROGRAM_WORDS], swizzles: &[u32; PROGRAM_WORDS]| {
        let Code { words, entries } = compile(program, swizzles);
        assert!(entries.is_sorted());
        assert!(entries.iter().all(|entry| (*entry as usize) < words.len() * 4));
        words.len()
    };
    for round in 0..40 {
        let mut words = || {
            let mut memory = boxed(&[]);
            memory.fill_with(|| r.next());
            memory
        };
        let (mut program, swizzles) = (words(), words());
        if round % 2 != 0 {
            // Mostly flow.
            program.iter_mut().for_each(|word| *word = *word & 0x3FF_FFFF | (0x20 + (*word >> 26) % 14) << 26);
        }
        check(&program, &swizzles);
    }
    // The deepest and the longest: ifs in each other to the end of the memory, and MAD with an address.
    let deep = [0x28 << 26 | 0xFFF << 10 | 0xFF; PROGRAM_WORDS];
    check(&deep, &[0; PROGRAM_WORDS]);
    // Loops in each other, and then jumps out of all of them.
    let out = std::array::from_fn(|at| if at < PROGRAM_WORDS / 2 { 0x29 << 26 | 0xFFF << 10 } else { 0x2C << 26 });
    check(&out, &[0; PROGRAM_WORDS]);
    let long = [0x38 << 26 | 1 << 22 | 0x20 << 10; PROGRAM_WORDS];
    assert!(check(&long, &[0b0101 | 1 << 4 | 1 << 13 | 1 << 22 | 0x1B << 6; PROGRAM_WORDS]) < 1 << 18);
}

/// These run what was compiled.
#[cfg(target_arch = "aarch64")]
mod on_arm64;
