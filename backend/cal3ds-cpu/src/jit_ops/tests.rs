// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-remaining-ops`: what the code looks like, on every host, and what it does, on arm64.

use super::*;
use crate::jit_direct::{Config, Guest};
use crate::jit_ir::{Inst, ValueId};
use crate::jit_runtime::SlowAccesses;
use cal3ds_mem::{GuestMemory, PageTable};

#[cfg(all(target_arch = "aarch64", unix))]
mod running;

/// Puts a program together.
#[derive(Default)]
struct Steps(Vec<(Op, Args)>);

impl Steps {
    fn op(&mut self, op: impl Into<Op>, args: &[Operand]) -> Operand {
        let mut all = [None; 4];
        for (to, from) in all.iter_mut().zip(args) {
            *to = Some(*from);
        }
        self.0.push((op.into(), all));
        Operand::Value(ValueId(self.0.len() as u32 - 1))
    }
    fn r(&mut self, r: u8) -> Operand {
        self.op(IrOp::GetReg, &[Operand::Reg(r)])
    }
    fn set(&mut self, r: u8, value: Operand) {
        self.op(IrOp::SetReg, &[Operand::Reg(r), value]);
    }
    fn fp(&mut self, double: bool, n: u8) -> Operand {
        self.op(IrOp::GetFp { double }, &[Operand::Fp(n)])
    }
    fn set_fp(&mut self, double: bool, n: u8, value: Operand) {
        self.op(IrOp::SetFp { double }, &[Operand::Fp(n), value]);
    }
}

impl From<IrOp> for Op {
    fn from(op: IrOp) -> Self {
        Op::Ir(op)
    }
}

fn imm(value: u64) -> Operand {
    Operand::Imm(value)
}

struct NoGuest;
impl Guest for NoGuest {
    fn read_code(&self, _: VAddr) -> Option<u32> {
        None
    }
    fn read_only_word(&self, _: VAddr) -> Option<u32> {
        None
    }
    fn is_known(&self, _: Location) -> bool {
        false
    }
    fn is_checked(&self, _: VAddr) -> bool {
        false
    }
}

fn with_context<T>(slow: &[(Location, u32)], f: impl FnOnce(&TranslateContext<'_>) -> T) -> T {
    let space = GuestMemory::new(false).unwrap().space(&PageTable::new());
    let slow_accesses = SlowAccesses::from_iter(slow.iter().copied());
    f(&TranslateContext {
        config: &Config::default(),
        guest: &NoGuest,
        space: &space,
        fastmem: true,
        slow_accesses: &slow_accesses,
    })
}

const HERE: Location = Location(0x10_0000);

fn program(steps: Steps, exit: Exit) -> Program {
    Program { location: HERE, condition: None, steps: steps.0, exit, ticks: 1, guest: vec![(HERE.pc(), 4)] }
}

/// The block's code without the end that all have.
fn body(steps: Steps, places: &[Place]) -> Vec<u32> {
    let block = with_context(&[], |cx| emit_program(cx, &program(steps, Exit::Dynamic), places));
    let mut end = Assembler::default();
    abi::emit_direct_bases(&mut end);
    let at = block.code.windows(end.code.len()).position(|code| code == end.code).expect("the bases are made anew");
    block.code[..at].to_vec()
}

/// The words are what clang makes of the text.
#[test]
fn writes_what_clang_writes() {
    let v = |ops: &[(Op, usize)]| {
        // Every argument is in the register of its position after v3 (x3), the result in v1 (x1)
        let mut words = Vec::new();
        for (op, args) in ops {
            let mut steps = Steps::default();
            let from: Vec<_> = (0..*args).map(|_| steps.op(IrOp::ClearExclusive, &[])).collect();
            let result = steps.op(*op, &from);
            steps.op(Op::SetFpscrNzcv, &[result]);
            let mut places: Vec<_> = (0..*args as u8).map(|n| Place::V(2 + n)).collect();
            places.extend([Place::V(1), Place::X(1)]);
            words.push(body(steps, &places)[*args]);
        }
        words
    };
    let fixed = |signed, fraction| Fixed { signed, half: false, fraction };
    use Rounding::*;
    let same = |half, signed, saturate, halving, subtract| {
        Op::Ir(IrOp::PackedAdd { half, signed, saturate, halving, subtract })
    };
    #[rustfmt::skip]
    assert_eq!(v(&[
        (same(false, true, false, true, false), 2), // shadd v1.8b, v2.8b, v3.8b
        (same(true, false, false, true, true), 2),  // uhsub v1.4h, v2.4h, v3.4h
        (Op::FpMinMax { double: false, max: true }, 2), // fmaxnm s1, s2, s3
        (Op::FpMinMax { double: true, max: false }, 2), // fminnm d1, d2, d3
        (Op::FpRound { double: false, rounding: Nearest }, 1), // frintn s1, s2
        (Op::FpRound { double: true, rounding: Up }, 1),
        (Op::FpRound { double: false, rounding: Down }, 1),
        (Op::FpRound { double: false, rounding: Zero }, 1),
        (Op::FpRound { double: false, rounding: AwayFromZero }, 1),
        (Op::FpRound { double: true, rounding: Current }, 1), // frintx d1, d2
        (Op::FpFromHalf { double: false }, 1), // fcvt s1, h2
        (Op::FpFromHalf { double: true }, 1),
        (Op::FpToHalf { double: false }, 1),
        (Op::FpToHalf { double: true }, 1),
    ]), [
        0x0E23_0441, 0x2E63_2441, 0x1E23_6841, 0x1E63_7841, 0x1E24_4041, 0x1E64_C041, 0x1E25_4041, 0x1E25_C041,
        0x1E26_4041, 0x1E67_4041, 0x1EE2_4041, 0x1EE2_C041, 0x1E23_C041, 0x1E63_C041,
    ]);
    // The result in x1, or the argument in x2
    let mixed = |op: Op, from: Place, to: Place| {
        let mut steps = Steps::default();
        let a = steps.op(IrOp::ClearExclusive, &[]);
        let result = steps.op(op, &[a, a]);
        steps.op(Op::SetFpscrNzcv, &[result]);
        body(steps, &[from, to, Place::X(1)])[1]
    };
    let to_fixed = |double, fixed, rounding| Op::FpToFixed { double, fixed, rounding };
    let from_fixed = |double, fixed| Op::FpFromFixed { double, fixed, rounding: Nearest };
    let (x1, x2, v1, v2) = (Place::X(1), Place::X(2), Place::V(1), Place::V(2));
    #[rustfmt::skip]
    let cases = [
        (to_fixed(false, fixed(true, 0), Nearest), v2, x1, 0x1E20_0041), // fcvtns w1, s2
        (to_fixed(true, fixed(false, 0), Up), v2, x1, 0x1E69_0041),      // fcvtpu w1, d2
        (to_fixed(false, fixed(true, 0), Down), v2, x1, 0x1E30_0041),    // fcvtms w1, s2
        (to_fixed(false, fixed(false, 0), Zero), v2, x1, 0x1E39_0041),   // fcvtzu w1, s2
        (to_fixed(false, fixed(true, 0), AwayFromZero), v2, x1, 0x1E24_0041), // fcvtas w1, s2
        (to_fixed(false, fixed(true, 5), Zero), v2, x1, 0x1E18_EC41),    // fcvtzs w1, s2, #5
        (to_fixed(true, fixed(false, 32), Zero), v2, x1, 0x1E59_8041),   // fcvtzu w1, d2, #32
        (from_fixed(false, fixed(true, 0)), x2, v1, 0x1E22_0041),        // scvtf s1, w2
        (from_fixed(true, fixed(false, 0)), x2, v1, 0x1E63_0041),        // ucvtf d1, w2
        (from_fixed(true, fixed(true, 5)), x2, v1, 0x1E42_EC41),         // scvtf d1, w2, #5
        (from_fixed(false, fixed(false, 32)), x2, v1, 0x1E03_8041),      // ucvtf s1, w2, #32
        (Op::Divide { signed: true }, x2, x1, 0x1AC2_0C41),              // sdiv w1, w2, w2
        (Op::ByteReverseLong, x2, x1, 0xDAC0_0C41),                      // rev x1, x2
        (Op::DataSynchronizationBarrier, x2, x1, 0xD503_3F9F),
        (Op::DataMemoryBarrier, x2, x1, 0xD503_3FBF),
    ];
    for (op, from, to, word) in cases {
        assert_eq!(mixed(op, from, to), word, "{op:?}");
    }
}

const ADDS: IrOp = IrOp::Add { carry: false, flags: true };

#[test]
fn a_result_is_made_in_the_guests_register() {
    // adds r0, r1, #1: one instruction
    let mut steps = Steps::default();
    let a = steps.r(1);
    let sum = steps.op(ADDS, &[a, imm(1)]);
    steps.set(0, sum);
    assert_eq!(body(steps, &[Place::X(8), Place::X(7), Place::X(0)]), [0x3100_0507]); // adds w7, w8, #1
    // cmp r1, #1: the result goes nowhere, whatever its place
    let mut steps = Steps::default();
    let a = steps.r(1);
    steps.op(IrOp::Sub { carry: false, flags: true }, &[a, imm(1)]);
    assert_eq!(body(steps, &[Place::X(8), Place::X(8)]), [0x7100_051F]); // cmp w8, #1
}

/// Flags are put aside only for someone who looks at them.
#[test]
fn flags_are_kept_where_they_are_needed() {
    const MRS_X6: u32 = 0xD53B_4206;
    const MSR_X6: u32 = 0xD51B_4206;
    let saturate = |then: fn(&mut Steps)| {
        let mut steps = Steps::default();
        let a = steps.r(1);
        let all = [a, imm(8)];
        let first = steps.op(IrOp::Saturate { signed: true }, &all);
        let second = steps.op(IrOp::Saturate { signed: true }, &all);
        steps.set(0, first);
        steps.set(2, second);
        then(&mut steps);
        let n = steps.0.len();
        let code =
            body(steps, &[Place::X(8), Place::X(1), Place::X(2)].into_iter().cycle().take(n).collect::<Vec<_>>());
        [MRS_X6, MSR_X6].map(|word| code.iter().filter(|code| **code == word).count())
    };
    assert_eq!(saturate(|_| {}), [1, 1]);
    assert_eq!(
        saturate(|steps| {
            steps.op(ADDS, &[Operand::Reg(3), imm(1)]);
        }),
        [0, 0]
    );
    // A comparison that may be left out does not make them needless
    assert_eq!(
        saturate(|steps| {
            steps.op(Op::CondBegin { cond: 0 }, &[]);
            steps.op(ADDS, &[Operand::Reg(3), imm(1)]);
            steps.op(Op::CondEnd, &[]);
        }),
        [1, 1]
    );
}

#[test]
fn links_look_at_the_time_on_the_way_back() {
    let to = |pc: u32| HERE.with_pc(VAddr(pc));
    let block = |location: Location, exit: Exit| {
        let program = Program { location, ..program(Steps::default(), exit) };
        with_context(&[], |cx| emit_program(cx, &program, &[]))
    };
    let looks = |block: &Block| block.code.iter().filter(|word| **word >> 24 == 0xB7).count(); // tbnz x, #63
    let pc = HERE.pc().0;
    for (target, fast, times) in
        [(pc + 4, false, 0), (pc + 0x100, false, 0), (pc, false, 1), (pc - 4, false, 1), (pc, true, 0)]
    {
        let exit = if fast { Exit::LinkFast(to(target)) } else { Exit::Link(to(target)) };
        let block = block(HERE, exit);
        assert_eq!(looks(&block), times, "{target:#x}");
        assert_eq!(block.links.len(), 1);
        assert_eq!(block.links[0].target, to(target));
        assert_eq!(block.calls.last().unwrap(), &(block.code.len() as u32 * 4 - 4, Callout::ReturnToDispatcher));
    }
    // One that runs over the top of the address space has nothing ahead
    let top = Program {
        location: to(0xFFFF_FFFC),
        guest: vec![(VAddr(0xFFFF_FFFC), 8)],
        ..program(Steps::default(), Exit::Link(to(0)))
    };
    assert_eq!(looks(&with_context(&[], |cx| emit_program(cx, &top, &[]))), 1);
    // A step goes to the dispatcher
    let step = block(HERE.with_single_step(true), Exit::Link(to(pc + 4)));
    assert!(step.links.is_empty());
    // Both ways out, and Thumb is noted
    let both = Exit::If {
        cond: 0,
        then: Box::new(Exit::Link(to(pc).with_thumb(true))),
        other: Box::new(Exit::Link(to(pc + 4))),
    };
    let both = block(HERE, both);
    assert_eq!(both.links.iter().map(|link| link.target).collect::<Vec<_>>(), [to(pc + 4), to(pc).with_thumb(true)]);
    let str_upper = 0xB900_0000 | (UPPER / 4) << 10 | (STATE as u32) << 5 | TMP0 as u32;
    assert_eq!(both.code.iter().filter(|word| **word == str_upper).count(), 1);
}

#[test]
fn accesses_have_a_slow_way() {
    let block = |slow: &[(Location, u32)]| {
        let mut steps = Steps::default();
        let (a, b) = (steps.r(1), steps.r(2));
        let first = steps.op(IrOp::Load { log2: 2, exclusive: false }, &[a]);
        steps.set(0, first);
        steps.op(IrOp::Store { log2: 0, exclusive: false }, &[a, b]);
        let places = [8, 9, 7, 0, 0].map(Place::X);
        with_context(slow, |cx| emit_program(cx, &program(steps, Exit::Dynamic), &places))
    };
    let direct = block(&[]);
    assert!(direct.storable);
    assert_eq!(direct.code[..2], [0xB868_4B27, 0x3828_4B29]); // ldr w7, [x25, w8, uxtw]; strb w9, [x25, w8, uxtw]
    assert_eq!(
        direct.fastmem.iter().map(|access| (access.offset, access.number)).collect::<Vec<_>>(),
        [(0, 0), (4, 1)]
    );
    let calls: Vec<_> = direct.calls.iter().map(|(_, callout)| *callout).collect();
    assert_eq!(calls, [Callout::ReturnToDispatcher, Callout::Read { log2: 2 }, Callout::Write { log2: 0 }]);
    // The one that was refused often goes that way from the start, and the other keeps its number
    let refused = block(&[(HERE, 0)]);
    assert!(!refused.storable);
    assert_eq!(refused.fastmem.iter().map(|access| access.number).collect::<Vec<_>>(), [1]);
    assert_eq!(refused.calls[0].1, Callout::Read { log2: 2 });
}

/// Behind the guard around the view there is memory of someone else's.
#[test]
fn far_from_a_host_address_the_runtime_makes_the_access() {
    let guard = 1 << 20;
    for (distance, direct) in [
        (0, true),
        (0x2000, true),
        (-0x2000, true),
        (guard - 8, true),
        (8 - guard, true),
        (guard, false),
        (-guard, false),
        (i32::MAX, false),
        (i32::MIN, false),
    ] {
        let mut steps = Steps::default();
        let host = steps.op(Op::HostAddress, &[Operand::Reg(1)]);
        let distance_arg = imm(distance as u32 as u64);
        steps.op(Op::LoadAt { log2: 3 }, &[host, distance_arg]);
        steps.op(Op::StoreAt { log2: 0 }, &[host, distance_arg, Operand::Reg(2)]);
        let config = Config { guard_size: guard as u64, ..Config::default() };
        let block = with_context(&[], |cx| {
            let cx = TranslateContext { config: &config, ..*cx };
            emit_program(&cx, &program(steps, Exit::Dynamic), &[Place::X(0); 3])
        });
        assert_eq!(block.fastmem.len(), if direct { 2 } else { 0 }, "{distance:#x}");
        assert!(block.storable && block.calls.iter().any(|call| call.1 == Callout::Read { log2: 3 }));
    }
}

/// Tests of a bit reach 32 KiB.
#[test]
fn a_long_block_reaches_its_cold_code() {
    let mut steps = Steps::default();
    let to = steps.r(1);
    for n in 0..4000 {
        steps.op(IrOp::Load { log2: 2, exclusive: false }, &[to]);
        steps.op(Op::SetGeBytes, &[imm(n)]);
    }
    steps.op(Op::BxWritePc { end: HERE.advance_pc(4) }, &[to]);
    let places = vec![Place::X(8); steps.0.len()];
    let block = with_context(&[], |cx| emit_program(cx, &program(steps, Exit::Dynamic), &places));
    assert!(block.code.len() > 16_000);
}

/// Any block of the IR goes through the same code.
#[test]
fn terminals_of_the_ir() {
    let to = |pc| HERE.with_pc(VAddr(pc));
    let block = |terminal| IrBlock { location: HERE, insts: Vec::<Inst>::new(), terminal, ticks: 3, guest: vec![] };
    let calls = |terminal| {
        with_context(&[], |cx| {
            let block = emit_program(cx, &Program::of(&block(terminal)), &[]);
            (block.links.len(), block.calls.iter().map(|call| call.1).collect::<Vec<_>>())
        })
    };
    use Callout::*;
    assert_eq!(calls(Terminal::Next(to(8))), (1, vec![ReturnToDispatcher]));
    assert_eq!(calls(Terminal::Branch { condition: 1, taken: to(8), other: to(4) }).0, 2);
    assert_eq!(calls(Terminal::Dynamic), (0, vec![ReturnToDispatcher]));
    assert_eq!(calls(Terminal::Return), (0, vec![ReturnToDispatcher]));
    assert_eq!(calls(Terminal::Halt), (0, vec![ReturnFromRun]));
}

/// Which instructions are left to the interpreter is counted by what they are, in ARM code and in either half of a word.
#[test]
fn what_is_interpreted_is_counted() {
    struct Code(u32);
    impl Guest for Code {
        fn read_code(&self, addr: VAddr) -> Option<u32> {
            (addr == HERE.pc()).then_some(self.0)
        }
        fn read_only_word(&self, _: VAddr) -> Option<u32> {
            None
        }
        fn is_known(&self, _: Location) -> bool {
            false
        }
        fn is_checked(&self, _: VAddr) -> bool {
            false
        }
    }
    let count = |name: &str| interpreted().get(name).copied().unwrap_or(0);
    let make = |word, at: Location, exception: bool| {
        let mut steps = Steps::default();
        let args = [imm(at.0), imm(Exception::Undefined as u64)];
        steps.op(IrOp::Interpret, &args[..1 + exception as usize]);
        with_context(&[], |cx| {
            emit_program(&TranslateContext { guest: &Code(word), ..*cx }, &program(steps, Exit::Dynamic), &[])
        });
    };
    // rfeia r0; `rev r0, r0` in the upper half and `setend be` in the lower
    let thumb = HERE.with_thumb(true);
    for (word, at, name) in [
        (0xF890_0A00, HERE, "Rfe"),
        (0xBA00_B658, thumb.advance_pc(2), "Rev"),
        (0xBA00_B658, thumb, "Setend"),
        (0, HERE.advance_pc(8), "unmapped"),
    ] {
        let before = count(name);
        make(word, at, true);
        assert_eq!(count(name), before, "an exception is not interpreted");
        make(word, at, false);
        assert_eq!(count(name), before + 1, "{name}: {:?}", interpreted());
    }
}
