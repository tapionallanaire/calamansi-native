// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-fastinterp-exec-thumb`: Thumb and fused pairs.

use super::*;

const THUMB_SVC_1: u16 = 0xDF01;
const THUMB_NOP: u16 = 0x46C0;

/// Whether an ARMv6K says what a halfword does by itself. The halves of `bl` are for [`pair`].
fn is_defined(t: u16) -> bool {
    let list = t & 0xFF;
    let base = t >> 8 & 7;
    match t >> 11 {
        // `blx pc`
        8 => t & 0xFFF8 != 0x47F8,
        // `stmia` with the base in its list, but not as the first register.
        24 => list != 0 && (list >> base & 1 == 0 || list.trailing_zeros() == u32::from(base)),
        25 => list != 0,
        // `push` and `pop` of nothing
        22 | 23 if t & 0x0600 == 0x0400 => t & 0x1FF != 0,
        29.. => false,
        _ => true,
    }
}

/// `bl` or `blx` to somewhere near.
fn pair(v: u32) -> [u16; 2] {
    let (first, second) = if v & 1 != 0 { (0xF000, v >> 4 & 15) } else { (0xF7FF, 0x7F8 | v >> 4 & 7) };
    [first, if v & 2 != 0 { 0xF800 | second } else { 0xE800 | second & !1 } as u16]
}

/// Up to eight random instructions and `svc 1`. Many comparisons with a branch behind them.
fn program(rng: &mut Rng) -> Vec<u16> {
    let mut out = vec![];
    for _ in 0..1 + rng.next() % 8 {
        let v = rng.next();
        let w = (v >> 32) as u32;
        let near = (w >> 16) % 11;
        let branch = 0xD000 | ((w >> 20) as u16 % 14) << 8 | (near as u16).wrapping_sub(4) & 0xFF;
        match v & 15 {
            0..=3 => {
                let (fixed, open) = [(0x2800, 0x7FF), (0x3800, 0x7FF), (0x4280, 0x3F), (0x4200, 0x3F)][v as usize & 3];
                out.extend([fixed | w as u16 & open, branch]);
            }
            4 => out.push(branch),
            5 => out.push(0xE000 | (near as u16).wrapping_sub(4) & 0x7FF),
            6 => out.extend(pair(w)),
            _ => out.extend(Some(w as u16).filter(|&t| is_defined(t) && t >> 12 < 13)),
        }
    }
    // No jumps to the second half of `bl`. The fast interpreter takes that for an instruction of Thumb-2, as the C++ does.
    for i in 0..out.len() {
        let offset = match out[i] >> 11 {
            26 | 27 => i32::from(out[i] as i8),
            28 => i32::from((out[i] << 5) as i16 >> 5),
            30 => i32::from(out[i + 1] & 0x7FF) - if out[i] == 0xF7FF { 0x800 } else { 0 },
            _ => continue,
        };
        let before = usize::try_from(i as i32 + 1 + offset).ok().and_then(|at| out.get(at));
        if before.is_some_and(|&t| is_pair(t.into())) {
            let halves = if out[i] >> 11 == 30 { 2 } else { 1 };
            out[i..i + halves].fill(THUMB_NOP);
        }
    }
    out.push(THUMB_SVC_1);
    out
}

/// ARM comparisons with a branch behind them, or `add`, `cmp` and a branch.
fn fused_arm_program(rng: &mut Rng) -> Vec<u32> {
    let mut out = vec![];
    for _ in 0..1 + rng.next() % 4 {
        let v = rng.next();
        let w = (v >> 32) as u32;
        let registers = w & 0x0007_7007;
        let immediate = 0x0200_0000 | w & if v & 16 != 0 { 0xFFF } else { 0xFF };
        // `add`, or `subs`, `cmp`, `tst` and `teq`. Only `subs` has a result.
        match v & 7 {
            0 | 1 => {
                let d = w >> 12 & 7;
                out.push(0xE080_0000 | registers & !7 | immediate);
                out.push(0xE150_0000 | d << 16 | ((w >> 24) % 15));
            }
            kind => {
                let fixed = [0xE050_0000, 0xE150_0000, 0xE110_0000, 0xE130_0000][kind as usize & 3];
                let registers = if kind & 3 == 0 { registers } else { registers & !0xF000 };
                out.push(fixed | if v & 8 != 0 { registers & !7 | immediate } else { registers });
            }
        }
        out.push(((v >> 8) as u32 % 14) << 28 | 0x0A00_0000 | ((v >> 16) as u32 % 7).wrapping_sub(2) & 0xFF_FFFF);
    }
    out.push(SVC_1);
    out
}

#[test]
fn each_halfword_does_the_same() {
    let all = || (0..=u16::MAX).filter(|&t| is_defined(t)).cycle();
    let mut code = all();
    let cases = 2 * (0..=u16::MAX).filter(|&t| is_defined(t)).count();
    let program = |_: &mut Rng| vec![code.next().unwrap(), THUMB_SVC_1];
    let (ended, _) = compare(0x9E37_79B9_7F4A_7C15, cases, true, program);
    assert!(ended > cases * 9 / 10, "{ended} of {cases}");
}

#[test]
fn thumb_agrees_after_each_instruction() {
    let (ended, _) = compare(0x2545_F491_4F6C_DD1D, 16 * 1024, true, program);
    assert!(ended > 13 * 1024, "{ended}");
}

#[test]
fn thumb_agrees_after_each_program() {
    let (ended, stats) = compare(0xD1B5_4A32_D192_ED03, 32 * 1024, false, program);
    assert!(ended > 24 * 1024, "{ended}");
    assert!(stats.thumb_fusions > 16 * 1024 && stats.dead_flags_eliminated > 1024, "{stats:?}");
}

#[test]
fn fused_arm_agrees_after_each_program() {
    let (ended, stats) = compare(0x6A09_E667_F3BC_C909, 32 * 1024, false, fused_arm_program);
    assert!(ended > 24 * 1024, "{ended}");
    let counts = [
        stats.subs_bcc_fusions,
        stats.cmp_bcc_fusions,
        stats.tst_bcc_fusions,
        stats.teq_bcc_fusions,
        stats.add_cmp_bcc_fusions,
    ];
    assert!(counts.iter().all(|&count| count > 2048), "{stats:?}");
}

/// Else the op goes to the reference interpreter, and all comparisons with it hold.
#[test]
fn no_op_is_left_out() {
    let mut table: Handlers = [|_, _| panic!("no handler"); handler::COUNT];
    crate::fast_exec_thumb::install(&mut table);
    let mut console = Console::new(&[]);
    let Console { space, monitor, state, env, .. } = &mut console;
    let mut run = |op: FastOp| {
        let before = *state;
        let mut cx = Console::cx(space, monitor, env);
        let mut f = FastFrame::new(state, &mut cx);
        table[op.handler as usize](&mut f, &op);
        *state = before;
    };
    let mut seen = std::collections::BTreeSet::new();
    let mut ops = vec![];
    let halves = (0..=u16::MAX).filter(|&t| t < 0xE800).map(|t| [t, 0]);
    for code in halves.chain([[0xF000, 0xF800], [0xF000, 0xE800]]) {
        space.write_block(VAddr(CODE), bytemuck::cast_slice(&code));
        ops.clear();
        decode_one(space, CODE, true, &mut ops);
        for &op in ops.iter().filter(|op| op.handler >= Opcode::ThumbLslImm) {
            seen.insert(op.handler);
            run(op);
        }
    }
    use Opcode::*;
    #[rustfmt::skip]
    let joined = [
        FusedSubsBcc, FusedSubsRegBcc, FusedCmpBcc, FusedCmpRegBcc, FusedTstBcc, FusedTstRegBcc, FusedTeqBcc,
        FusedTeqRegBcc, ThumbFusedSubsBcc, ThumbFusedCmpBcc, ThumbFusedCmpRegBcc, ThumbFusedTstBcc, FusedAddCmpBcc,
        ThumbUnrolledSubsLoop, ArmUnrolledSubsLoop, ThumbUnrolledCmpLoop,
    ];
    for handler in joined {
        seen.insert(handler);
        run(FastOp { handler, ..FastOp::default() });
    }
    assert_eq!(seen.len(), ThumbUnrolledCmpLoop as usize - ThumbLslImm as usize + 1);
}

/// Runs a loop of one fused op, and `svc 1` behind it, from this r0 and r2. Returns the turns by the ticks.
fn run_loop(code: u32, thumb: bool, r0: u32, r2: u32, left: i64) -> (Console, Halt, u64) {
    let mut console = Console::new(&[]);
    console.core = FastInterpreter::new();
    let turn = if thumb {
        console.write(&[code, 0xDE00_DF01]);
        console.state.ctx.cpsr |= CPSR_T;
        2
    } else {
        console.write(&[code, 0x1AFF_FFFD, SVC_1]); // bne to the start
        5
    };
    (console.state.ctx.r[0], console.state.ctx.r[2]) = (r0, r2);
    console.env.left = left;
    let halt = console.run();
    assert_eq!(console.core.stats.hot_blocks_reoptimized, 1);
    let call = if halt == Halt::SliceEnd {
        0
    } else if thumb {
        1
    } else {
        crate::interface::ticks_of_arm(SVC_1)
    };
    let ticks = console.env.used - u64::from(call);
    assert_eq!(ticks % turn, 0);
    (console, halt, ticks / turn)
}

/// The end, the flags and the time are those of the loop run turn by turn.
#[test]
fn unrolled_loops_count_down() {
    for turns in [40_000, 40_001, 40_015, 40_016, 40_017] {
        for step in [1, 2, 3, 255] {
            // subs r0, #step; bne and subs r0, r0, #step; bne
            for (code, thumb) in [(0xD1FD_3800 | step, true), (0xE250_0000 | step, false)] {
                let (console, halt, counted) = run_loop(code, thumb, turns * step, 0, i64::MAX);
                assert_eq!((halt, counted), (Halt::Reschedule, turns.into()), "{code:08X}");
                assert_eq!(console.state.ctx.r[0], 1, "0, and 1 from the call");
                // Zero, and no borrow.
                assert_eq!(console.state.ctx.cpsr & NZCV, 0x6000_0000);
                assert_eq!(console.state.ctx.r[15], CODE + if thumb { 6 } else { 12 });
            }
        }
    }
    // From 0 it goes round, and by 0 it goes nowhere. An odd step in the wrong place passes 0 by.
    for (start, step) in [(0, 1), (7, 0), (0x8000_0000, 1), (1000, 7)] {
        for (code, thumb) in [(0xD1FD_3800 | step, true), (0xE250_0000 | step, false)] {
            let (console, halt, turns) = run_loop(code, thumb, start, 0, 200_001);
            assert_eq!((halt, console.state.ctx.r[15]), (Halt::SliceEnd, CODE));
            assert!(console.env.left > -17 * 16 * 5 && console.env.left <= 0);
            let before = start.wrapping_sub(step * (turns as u32 - 1));
            assert_eq!(console.state.ctx.r[0], before.wrapping_sub(step), "{code:08X}");
            assert_eq!(console.state.ctx.cpsr & NZCV, subtract(before, step).1);
        }
    }
}

#[test]
fn unrolled_loops_that_do_not_count_wait() {
    // subs r1, r0, #1; bne
    let (console, halt, _) = run_loop(0xE250_1001, false, 5, 0, 100_000);
    assert_eq!((halt, console.state.ctx.r[..2].to_vec(), console.state.ctx.r[15]), (Halt::SliceEnd, vec![5, 4], CODE));
    // cmp r0, r2; bne. Another thread ends it.
    let (mut console, halt, _) = run_loop(0xD1FD_4290, true, 5, 6, 100_000);
    assert_eq!((halt, console.state.ctx.r[15], console.state.ctx.cpsr & NZCV), (Halt::SliceEnd, CODE, 0x8000_0000));
    console.state.ctx.r[2] = 5;
    console.env.left = 100;
    assert_eq!(console.run(), Halt::Reschedule);
    assert_eq!((console.state.ctx.r[15], console.state.ctx.cpsr & NZCV), (CODE + 6, 0x6000_0000));
}

/// Each instruction takes one tick, in a pair as well, wherever the block is left. `bl` is one instruction.
#[test]
fn thumb_takes_a_tick_for_each_instruction() {
    // Where these jump, they skip one `nop`.
    let cases: [(&[u16], u64); 16] = [
        (&[0xD000, THUMB_NOP], 1),         // beq, taken
        (&[0xD100, THUMB_NOP], 2),         // bne, not taken
        (&[0xE000, THUMB_NOP], 1),         // b
        (&[0xF000, 0xF801, THUMB_NOP], 1), // bl
        (&[0x4708, THUMB_NOP], 1),         // bx r1
        (&[0x4788, THUMB_NOP], 1),         // blx r1
        (&[0x468F, THUMB_NOP], 1),         // mov pc, r1
        (&[0x4497, THUMB_NOP], 1),         // add pc, r2
        (&[0xBD00, THUMB_NOP], 1),         // pop {pc}
        (&[0xDF02, THUMB_NOP], 2),         // svc 2
        (&[0x2A00, 0xD000, THUMB_NOP], 2), // cmp r2, #0; beq, taken
        (&[0x2A00, 0xD100, THUMB_NOP], 3), // and bne, not taken
        (&[0x4292, 0xD000, THUMB_NOP], 2), // cmp r2, r2
        (&[0x4212, 0xD000, THUMB_NOP], 2), // tst r2, r2
        (&[0x3A00, 0xD000, THUMB_NOP], 2), // subs r2, #0
        (&[0x3A01, 0xD000, THUMB_NOP], 3), // subs r2, #1, not taken
    ];
    for (code, ticks) in cases {
        for before in [0, 3] {
            let mut console = Console::new(&[]);
            console.core = FastInterpreter::new();
            let mut program = vec![THUMB_NOP; before];
            program.extend(code);
            program.push(THUMB_SVC_1);
            console.space.write_block(VAddr(CODE), bytemuck::cast_slice(&program));
            let end = CODE + 2 * program.len() as u32 - 2;
            console.space.write(VAddr(DATA), end | 1);
            console.state.ctx.cpsr |= CPSR_T | 0x4000_0000;
            (console.state.ctx.r[1], console.state.ctx.r[13]) = (end | 1, DATA);
            assert_eq!((console.run(), console.state.ctx.r[15]), (Halt::Reschedule, end + 2), "{code:04X?}");
            assert_eq!(console.env.used, before as u64 + ticks + 1, "{code:04X?} behind {before}");
        }
    }
}
