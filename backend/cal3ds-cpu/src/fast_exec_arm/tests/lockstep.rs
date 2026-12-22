// SPDX-License-Identifier: GPL-3.0-or-later
//! The fast interpreter and the reference interpreter on the same random programs. `thumb` has those of unit
//! `arm-fastinterp-exec-thumb`: Thumb, and pairs of instructions that the fast one joins.

use super::*;
use crate::ref_exec::RefInterpreter;
use cal3ds_api::ThreadContext;

mod thumb;

const DATA_BYTES: usize = 0x4000;

/// Whether the program is over: it stopped, or it left the page of code or its instruction set.
fn is_over(halt: Halt, state: &CpuState, thumb: bool) -> bool {
    halt != Halt::SliceEnd || (state.ctx.cpsr & CPSR_T != 0) != thumb || state.ctx.r[15] & !PAGE_MASK != CODE
}
fn data(space: &AddressSpace) -> Vec<u8> {
    let mut bytes = vec![0; DATA_BYTES];
    space.read_block(VAddr(DATA), &mut bytes);
    bytes
}

/// Whether an ARMv6K in user mode says what an instruction does. The interpreters go their own ways where it does not, each
/// as in the C++: the fast one also knows some of ARMv7.
fn is_defined(w: u32) -> bool {
    let [n, d, s, m] = [16, 12, 8, 0].map(|at| w >> at & 15);
    let (group, op) = (w >> 25 & 7, w >> 20 & 31);
    let (load, writes_back, before) = (w & 1 << 20 != 0, w & 1 << 21 != 0, w & 1 << 24 != 0);
    let is_compare = op >> 3 == 2;
    let media = w & 0x0E00_0010 == 0x0600_0010;
    match group {
        // Multiplies, exclusive access and swaps.
        0 if w & 0xF0 == 0x90 => {
            let is_exclusive = op & 0x18 == 0x18;
            let is_own = is_exclusive && !load && (d == n || d == m || op & 6 == 2 && d == m + 1);
            let pairs = !is_exclusive || op & 6 != 2 || (if load { d } else { m }) & 1 == 0;
            // An exclusive load has ones for `m`, and a multiplication two results or none for `d`.
            let m = if is_exclusive && load { 0 } else { m };
            let s = if is_exclusive { 0 } else { s };
            let long = op & 0x1C >= 8 && op < 16;
            ![n, d, s, m].contains(&15) && !(long && n == d) && !is_own && pairs && (before || !(op == 5 || op == 7))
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
            _ => ![n, d, s, m].contains(&15),
        },
        0 if w & 0x10 != 0 => ![n, d, s, m].contains(&15),
        1 if is_compare && !load => writes_back && op == 18 && n != 0,
        // Without an SPSR.
        0 | 1 => is_compare || !load || d != 15,
        3 if media => {
            let is_v7 = op >= 26 || op == 11 && w >> 5 & 7 == 1 && s == 15 || op == 15 && w >> 5 & 7 == 1;
            // Extends without a sum.
            let sums = w >> 5 & 7 == 3;
            let takes_n = n != 15 || op >> 3 == 1 && (op & 3 != 0 || sums);
            !is_v7 && m != 15 && takes_n && if op == 16 || op == 24 { s != 15 } else { d != 15 }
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
        6 if op & 0x1E == 4 => d != 15 && n != 15 && !(load && n == d),
        6 => !(writes_back && n == 15) && (load || n != 15),
        7 if w >> 24 & 15 == 14 && w & 0x10 != 0 => d != 15 || w & 0x0FFF_0FFF == 0x0EF1_0A10,
        // Constants came with VFPv3, and a comparison with zero has no second register.
        7 if w & 0x0FB0_0050 == 0x0EB0_0000 => false,
        7 if w & 0x0FBF_0050 == 0x0EB5_0040 => w & 0x2F == 0,
        _ => true,
    }
}

/// Whether the program jumped to where no instruction can be, which leaves the rest to the processor. For the reference this
/// is any jump of `mov` and the like that is not to a whole word.
fn is_lost(w: Option<u32>, thumb: bool, fast: &ThreadContext, reference: &ThreadContext) -> bool {
    let is_thumb = |state: &ThreadContext| state.cpsr & 0x20 != 0;
    let is_half = |state: &ThreadContext| !is_thumb(state) && state.r[15] & 3 != 0;
    let is_sum = !thumb && w.is_none_or(|w| w >> 26 & 3 == 0 && w & 0x0FFF_FFD0 != 0x012F_FF10);
    is_half(fast) || is_half(reference) || is_sum && is_thumb(fast)
}

/// Whether a word of Thumb is `bl` or `blx`.
fn is_pair(w: u32) -> bool {
    w & 0xF800 == 0xF000
}

/// ARM instructions that both know, and `svc 1`.
fn arm_program(rng: &mut Rng) -> Vec<u32> {
    let mut code = program(rng);
    for w in &mut code {
        let v = rng.next();
        if *w != SVC_1 && v & 7 == 0 {
            // Arithmetic, comparisons and conversions of the VFP, which the digest of the C++ does without.
            *w = 0xEE00_0A00 | (v >> 32) as u32 & 0x00FF_F1EF;
        }
        if !is_defined(*w) {
            *w = NOP;
        } else if *w & 0x0F00_0000 == 0x0F00_0000 {
            // The fast one passes on the 8 bits of the number that the kernel looks at, the reference 16.
            *w &= !0x00FF_FF00;
        }
    }
    code
}

/// Runs `cases` programs on both. `stepped` compares after each instruction, else blocks run as a whole and the end is
/// compared. Programs of halfwords are Thumb. Returns how many programs came to an end, and what decoding did.
fn compare<W: bytemuck::Pod + std::fmt::Debug>(
    seed: u64,
    cases: usize,
    stepped: bool,
    mut program: impl FnMut(&mut Rng) -> Vec<W>,
) -> (usize, FusionStats) {
    let thumb = size_of::<W>() == 2;
    let mut rng = Rng(seed);
    let mut fast = Console::new(&[]);
    fast.core = FastInterpreter::new();
    let (mut reference, space, monitor) = (RefInterpreter::new(), space(), ExclusiveMonitor::new(2));
    let mut ended = 0;
    for case in 0..cases {
        let code = program(&mut rng);
        if case % 64 == 0 {
            let words: Vec<u32> = (0..DATA_BYTES / 4).map(|_| word(rng.next())).collect();
            fast.state.ctx.fpr.fill_with(|| (rng.next() >> 32) as u32);
            for space in [&fast.space, &space] {
                space.write_block(VAddr(DATA), bytemuck::cast_slice(&words));
            }
        }
        // `udf` where the program does not go on.
        let mut page = [if thumb { 0xDE00_DE00u32 } else { 0xE7F0_00F0 }; 1024];
        bytemuck::cast_slice_mut(&mut page)[..code.len()].copy_from_slice(&code);
        for space in [&fast.space, &space] {
            space.write_block(VAddr(CODE), bytemuck::cast_slice(&page));
        }
        fast.core.clear_code();
        reference.clear_code();
        fast.monitor.clear_all();
        monitor.clear_all();
        fast.state.ctx.r[..15].fill_with(|| value(&mut rng));
        fast.state.ctx.r[15] = CODE;
        let v = rng.next();
        fast.state.ctx.cpsr = 0x10 | v as u32 & 0xF80F_0000 | if thumb { CPSR_T } else { 0 };
        fast.state.ctx.fpscr = (v >> 32) as u32 & NZCV;
        (fast.state.uprw, fast.state.tls) = ((v >> 36) as u32, (v >> 40) as u32);
        fast.env = Env { left: 60, ..Env::default() };
        let (mut state, mut env) = (fast.state.clone(), Env { left: i64::MAX, ..Env::default() });
        let before = state.clone();

        let mut step = |state: &mut CpuState| reference.step(state, &mut Console::cx(&space, &monitor, &mut env));
        let mut over = false;
        if stepped {
            for _ in 0..60 {
                let w: u32 = space.read(VAddr(state.ctx.r[15]));
                let big_endian = state.ctx.cpsr & CPSR_E != 0;
                let halts = (fast.step(), step(&mut state));
                if thumb && is_pair(w) && !big_endian {
                    // The reference takes the halves of `bl` one by one. With big-endian data it runs for the fast one.
                    step(&mut state);
                }
                if is_lost(Some(w), thumb, &fast.state.ctx, &state.ctx) {
                    over = false;
                    break;
                }
                assert_eq!((halts.0, &fast.state.ctx), (halts.1, &state.ctx), "{code:04X?} from {:08X?}", before.ctx);
                over = is_over(halts.0, &state, thumb);
                if over {
                    break;
                }
            }
        } else {
            while !over && fast.env.left > 0 {
                let Console { core, space, monitor, state, env } = &mut fast;
                let mut cx = Console::cx(space, monitor, env);
                core.use_table_of(cx.space);
                let mut f = FastFrame::new(state, &mut cx);
                // As `run` does it.
                if f.state.ctx.cpsr & CPSR_E != 0 {
                    core.run_one(&mut f)
                } else {
                    core.run_blocks(&mut f)
                }
                f.report_ticks();
                f.store();
                let halt = f.halt.unwrap_or(Halt::SliceEnd);
                over = is_over(halt, &fast.state, thumb);
            }
            // One that goes round until its time is up ends at another instruction here.
            over = over
                && (0..200).any(|_| is_over(step(&mut state), &state, thumb))
                && !is_lost(None, thumb, &fast.state.ctx, &state.ctx)
                // Whether code that writes over itself runs as it was or as it is depends on the caches.
                && space.read::<[u32; 16]>(VAddr(CODE)) == page[..16];
        }
        if over {
            ended += 1;
            assert_eq!(fast.state.ctx, state.ctx, "{code:04X?} from {:08X?}", before.ctx);
            assert!(data(&fast.space) == data(&space), "{code:04X?} from {:08X?}", before.ctx);
        } else {
            space.write_block(VAddr(DATA), &data(&fast.space));
            fast.state.ctx.fpr = state.ctx.fpr;
        }
    }
    (ended, fast.core.stats)
}

#[test]
fn both_interpreters_agree_after_each_instruction() {
    assert!(compare(0x9E37_79B9_7F4A_7C15, 16 * 1024, true, arm_program).0 > 15 * 1024);
}

#[test]
fn both_interpreters_agree_after_each_program() {
    assert!(compare(0xD1B5_4A32_D192_ED03, 16 * 1024, false, arm_program).0 > 15 * 1024);
}
