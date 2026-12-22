// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use Opcode::*;
use cal3ds_api::{PAddr, regions::*};
use cal3ds_mem::{GuestMemory, PageTable};

/// Two pages at the start of the heap.
fn guest() -> AddressSpace {
    let memory = GuestMemory::new(true).unwrap();
    let space = memory.space(&PageTable::new());
    space.map(VAddr(BASE), 2 * PAGE_SIZE, PAddr(FCRAM_PADDR));
    space
}
const BASE: u32 = HEAP_VADDR;

fn arm(space: &AddressSpace, pc: u32, code: &[u32]) -> Vec<FastOp> {
    let mut out = vec![];
    for (i, &word) in code.iter().enumerate() {
        space.write(VAddr(pc + i as u32 * 4), word);
    }
    decode(space, pc, false, &mut out);
    out
}
fn thumb(space: &AddressSpace, pc: u32, code: &[u16]) -> Vec<FastOp> {
    let mut out = vec![];
    for (i, &half) in code.iter().enumerate() {
        space.write(VAddr(pc + i as u32 * 2), half);
    }
    decode(space, pc, true, &mut out);
    out
}
fn handlers(ops: &[FastOp]) -> Vec<Opcode> {
    ops.iter().map(|op| op.handler).collect()
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Encodings that random words seldom hit: the fixed bits and those to fill in.
const FORMS: [(u32, u32); 23] = [
    (0xE12F_FF10, 0x0000_002F), // bx
    (0xE6BF_0F30, 0x0040_F08F), // rev
    (0xE600_0F10, 0x007F_F0EF), // parallel
    (0xEEB0_0A40, 0x004F_F1EF), // vmov to vcvt
    (0xEE00_0A00, 0x00FF_F1FF), // VFP
    (0xF57F_F000, 0x0000_007F), // clrex, barriers
    (0xF550_F000, 0x028F_0FFF), // pld
    (0xE100_0080, 0x006F_FF6F), // smulxy
    (0xE180_0090, 0x007F_F00F), // ldrex
    (0xE000_0090, 0x00FF_FF0F), // mul
    (0xE680_0010, 0x007F_FFEF), // extend, saturate, pack
    (0xE700_0010, 0x00FF_FFEF), // usad8, bit fields
    (0xEE00_0F10, 0x00FF_F0EF), // mrc
    (0xEC40_0A10, 0x001F_F12F), // vmov of two
    (0xEE00_0A10, 0x001F_F08F), // vmov of one
    (0xE310_0000, 0x006F_0FFF), // comparison with an immediate
    (0xE110_0000, 0x006F_000F), // with a register
    (0xE250_0000, 0x000F_FFFF), // subs
    (0xE050_0000, 0x000F_F00F),
    (0xE1B0_0000, 0x0000_FFEF), // movs
    (0xE16F_0F10, 0x0000_F00F), // clz
    (0xE10F_0000, 0x0040_F000), // mrs
    (0xF380_8800, 0x000F_0000), // msr in Thumb
];

fn random_code(rng: &mut Rng, thumb: bool) -> Vec<u32> {
    let mut code = vec![];
    while code.len() < 33 {
        let v = rng.next();
        let (w, roll) = ((v >> 32) as u32, v & 7);
        let (fixed, open) = FORMS[(v >> 3) as usize % FORMS.len()];
        let form = fixed | w & open;
        let word = match (thumb, roll) {
            (true, 0) => form.rotate_left(16),
            (true, 1 | 2) => w & 0x7FFF_7FFF,
            (true, 3 | 4) => 0xD000_0000 | w & 0x0FFF_7FFF,
            (true, _) => w,
            (false, 0) => w,
            (false, 1) => w & 0xF0FF_FFFF | 0x0A00_0000,
            (false, 2) => w & 0x0FFF_FFFF | 0xE000_0000,
            (false, 3) => w & 0x03FF_FFFF | 0xE000_0000,
            (false, 7) if w >> 12 & 3 == 0 && code.len() < 30 => {
                // add, cmp, b
                let rd = w & 15;
                code.push(0xE280_0004 | rd << 12 | (w >> 4 & 15) << 16);
                code.push(0xE150_0000 | rd << 16 | w >> 8 & 15);
                0x0A00_0000 | w & 0xF0FF_FFFF
            }
            (false, _) => form,
        };
        code.push(word);
    }
    code
}

/// The numbers are of `fastinterp_decode.cpp` itself, built for the PC with its instructions zeroed before use, and
/// with one of the two repairs of this port: flags are live where `ldm` and `pop` load the PC. The other one changes a
/// single op of these: flags are live where the offset of a load or store is shifted by `rrx`.
#[test]
fn blocks_of_random_code_are_those_of_the_cpp() {
    let space = guest();
    let run = |is_thumb: bool| {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mut hash = 0xCBF2_9CE4_8422_2325u64;
        let mut eat = |bytes: &[u8]| {
            for &byte in bytes {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3);
            }
        };
        let mut stats = FusionStats::default();
        let mut block = BasicBlock::default();
        for number in 0..100_000 {
            let offset = ((rng.next() >> 40) as u32 % PAGE_SIZE) & if is_thumb { !1 } else { !3 };
            block.start_pc = BASE + offset;
            for (i, word) in random_code(&mut rng, is_thumb).into_iter().enumerate() {
                space.write(VAddr(block.start_pc + i as u32 * 4), word);
            }
            block.decode(&space, is_thumb, &mut stats);
            for (i, op) in block.ops.iter().enumerate() {
                let mut handler = op.handler;
                if (is_thumb, number, i) == (false, 92_527, 1) {
                    // adds; ldrb with rrx; subs
                    assert_eq!(handler, Opcode::AddS);
                    handler = Opcode::Add;
                }
                eat(format!("{handler:?}").as_bytes());
                eat(&[op.rd, op.rn, op.rm, op.rs]);
                eat(&op.ticks.to_le_bytes());
                eat(&op.imm.to_le_bytes());
                eat(&op.aux.to_le_bytes());
                eat(&[op.cond, op.amount, op.shift as u8, op.mode as u8, op.flags, op.size]);
            }
            eat(&(block.end_pc - block.start_pc).to_le_bytes());
        }
        (hash, stats)
    };
    let (hash, stats) = run(false);
    assert_eq!(
        stats,
        FusionStats {
            blocks_decoded: 100_000,
            fusions_attempted: 28091,
            fusions_applied: 8188,
            // One less than there.
            dead_flags_eliminated: 3726,
            subs_bcc_fusions: 1066,
            cmp_bcc_fusions: 1100,
            tst_bcc_fusions: 313,
            teq_bcc_fusions: 350,
            add_cmp_bcc_fusions: 5359,
            ..FusionStats::default()
        }
    );
    assert_eq!(hash, 0x9079_1E71_E01C_60B5);
    let (hash, stats) = run(true);
    assert_eq!(
        stats,
        FusionStats {
            blocks_decoded: 100_000,
            fusions_attempted: 28434,
            fusions_applied: 6302,
            dead_flags_eliminated: 38784,
            tst_bcc_fusions: 87,
            thumb_fusions: 6302,
            ..FusionStats::default()
        }
    );
    assert_eq!(hash, 0xAE08_212C_8AB0_C9A3);
}

/// A small core for data processing and branches.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Core {
    r: [u32; 16],
    n: bool,
    z: bool,
    c: bool,
    v: bool,
}

impl Core {
    fn holds(&self, condition: u8) -> bool {
        let Self { n, z, c, v, .. } = *self;
        let base = [z, c, n, v, c && !z, n == v, n == v && !z, true][usize::from(condition >> 1)];
        base != (condition & 1 != 0)
    }

    /// The second operand and the shifter's carry.
    fn operand(&self, op: &FastOp) -> (u32, bool) {
        if op.rm == NO_REG {
            let inverted = op.flags & IMM_INVERTED != 0;
            let carry = if op.flags & CARRY_IS_BIT_31 != 0 { (op.imm >> 31 != 0) != inverted } else { self.c };
            return (op.imm, carry);
        }
        let value = self.r[usize::from(op.rm)];
        let amount = match (op.rs, op.shift, op.amount) {
            (NO_REG, Shift::Lsl, amount) => amount.into(),
            (NO_REG, Shift::Ror, 0) => return (u32::from(self.c) << 31 | value >> 1, value & 1 != 0),
            (NO_REG, _, 0) => 32,
            (NO_REG, _, amount) => amount.into(),
            (rs, ..) => self.r[usize::from(rs)] & 0xFF,
        };
        // One bit at a time.
        (0..amount).fold((value, self.c), |(value, _), _| match op.shift {
            Shift::Lsl => (value << 1, value >> 31 != 0),
            Shift::Lsr => (value >> 1, value & 1 != 0),
            Shift::Asr => ((value as i32 >> 1) as u32, value & 1 != 0),
            Shift::Ror => (value.rotate_right(1), value & 1 != 0),
        })
    }

    fn calculate(&mut self, op: &FastOp) {
        let (b, carry) = self.operand(op);
        let a = self.r[usize::from(op.rn)];
        let (sum, logical) = match op.handler {
            And | AndS | Tst => (None, a & b),
            Eor | EorS | Teq => (None, a ^ b),
            Orr | OrrS => (None, a | b),
            Bic | BicS => (None, a & !b),
            Mov | MovS => (None, b),
            Mvn | MvnS => (None, !b),
            Add | AddS | Cmn => (Some((a, b, false)), 0),
            Adc | AdcS => (Some((a, b, self.c)), 0),
            Sub | SubS | Cmp => (Some((a, !b, true)), 0),
            Sbc | SbcS => (Some((a, !b, self.c)), 0),
            Rsb | RsbS => (Some((b, !a, true)), 0),
            Rsc | RscS => (Some((b, !a, self.c)), 0),
            other => panic!("{other:?}"),
        };
        let (result, c, v) = match sum {
            Some((x, y, one)) => {
                let wide = u64::from(x) + u64::from(y) + u64::from(one);
                let result = wide as u32;
                (result, wide >> 32 != 0, (x ^ result) & (y ^ result) & 1 << 31 != 0)
            }
            None => (logical, carry, self.v),
        };
        if op.handler >= AndS || (Tst..=Cmn).contains(&op.handler) {
            (self.n, self.z, self.c, self.v) = (result >> 31 != 0, result == 0, c, v);
        }
        if !(Tst..=Cmn).contains(&op.handler) {
            self.r[usize::from(op.rd)] = result;
        }
    }

    /// Runs a block that starts at `pc`. `Err` is the target of a branch, `Ok` the address behind the block.
    fn run(&mut self, ops: &[FastOp], mut pc: u32) -> Result<u32, u32> {
        for op in ops {
            let next = pc + u32::from(op.size);
            // Reading it is an error unless `PcSetup` was just there.
            let is_setup = op.handler == PcSetup;
            if self.holds(op.cond) {
                match op.handler {
                    EndBlock => return Ok(pc),
                    PcSetup => self.r[15] = op.imm,
                    B | ThumbB | ThumbBCond => return Err(op.imm),
                    Mul | MulS | ThumbMul => {
                        let result = self.r[usize::from(op.rm)].wrapping_mul(self.r[usize::from(op.rs)]);
                        self.r[usize::from(op.rd)] = result;
                        if op.handler != Mul {
                            (self.n, self.z) = (result >> 31 != 0, result == 0);
                        }
                    }
                    handler if handler.is_alu() => self.calculate(op),
                    handler => {
                        if let Some(sum) = self.simple(op, handler) {
                            self.calculate(&sum);
                        }
                        if handler >= FusedSubsBcc && self.holds(op.rs) {
                            return Err(op.aux);
                        }
                    }
                }
            }
            if !is_setup {
                self.r[15] = 0xBAD0_0BAD;
            }
            pc = next;
        }
        panic!("no EndBlock")
    }

    /// The ARM calculation in a Thumb or fused op.
    fn simple(&mut self, op: &FastOp, handler: Opcode) -> Option<FastOp> {
        let by_register = FastOp { rs: op.rm, rm: op.rd, ..*op };
        let fused = |handler| {
            let (rm, flags) = if op.rm == IMM_SETS_CARRY { (NO_REG, CARRY_IS_BIT_31) } else { (op.rm, 0) };
            FastOp { handler, rm, flags, rs: NO_REG, ..*op }
        };
        let high = |handler| FastOp { handler, rn: op.rd, rs: NO_REG, ..*op };
        let same = |handler| FastOp { handler, ..*op };
        Some(match handler {
            ThumbAddReg3 | ThumbAddImm3 | ThumbAddImm8 => same(AddS),
            ThumbSubReg3 | ThumbSubImm3 | ThumbSubImm8 => same(SubS),
            ThumbMovImm8 | ThumbLslImm | ThumbLsrImm | ThumbAsrImm => same(MovS),
            ThumbCmpImm8 | ThumbCmpReg => same(Cmp),
            ThumbLslReg | ThumbLsrReg | ThumbAsrReg | ThumbRor => FastOp { handler: MovS, ..by_register },
            ThumbAnd => same(AndS),
            ThumbEor => same(EorS),
            ThumbOrr => same(OrrS),
            ThumbBic => same(BicS),
            ThumbMvn => same(MvnS),
            ThumbAdc => same(AdcS),
            ThumbSbc => same(SbcS),
            ThumbTst => same(Tst),
            ThumbCmn => same(Cmn),
            ThumbNeg => FastOp { rn: op.rm, handler: RsbS, ..op.with_immediate(0) },
            ThumbAddHi => high(Add),
            ThumbCmpHi => high(Cmp),
            ThumbMovHi => high(Mov),
            FusedSubsBcc | FusedSubsRegBcc | ThumbFusedSubsBcc => fused(SubS),
            FusedCmpBcc | FusedCmpRegBcc | ThumbFusedCmpBcc | ThumbFusedCmpRegBcc => fused(Cmp),
            FusedTstBcc | FusedTstRegBcc | ThumbFusedTstBcc => fused(Tst),
            FusedTeqBcc | FusedTeqRegBcc => fused(Teq),
            FusedAddCmpBcc => {
                self.calculate(&FastOp { handler: Add, rm: NO_REG, ..*op });
                FastOp { rn: op.rd, ..fused(Cmp) }
            }
            other => panic!("{other:?}"),
        })
    }
}

/// Data processing that does not write the PC, and conditional branches.
fn random_calculation(rng: &mut Rng, is_thumb: bool) -> u32 {
    let v = rng.next();
    let w = v as u32;
    let branch = (v >> 32).is_multiple_of(6);
    let condition = (v >> 36) as u32 % 14;
    if is_thumb {
        return match (v >> 40) % 8 {
            _ if branch => 0xD000 | condition << 8 | w & 0xFF,
            0..=2 => w & 0x1FFF,
            3 | 4 => 0x2000 | w & 0x1FFF,
            5 | 6 => 0x4000 | w & 0x3FF,
            // High registers, but neither `bx` nor the PC as destination.
            _ => 0x4400 | ((w >> 16) % 3) << 8 | if w & 0x87 == 0x87 { w & 0x7F } else { w & 0xFF },
        };
    }
    let cond = if (v >> 44).is_multiple_of(4) { condition } else { ALWAYS.into() } << 28;
    if branch {
        return condition << 28 | 0x0A00_0000 | w & 0xFF_FFFF;
    }
    let mut i = cond | w & 0x03FF_FFFF;
    if (v >> 46).is_multiple_of(3) {
        i &= !0xFF0; // A plain register.
    }
    if i >> 23 & 3 == 2 {
        i |= 1 << 20; // A comparison.
    }
    if i & 0x0200_0090 == 0x90 {
        i &= !0x80; // A multiplication or the like.
    }
    if i >> 12 & 15 == 15 {
        i ^= 1 << 13;
    }
    i
}

#[test]
fn each_pass_leaves_the_result_as_it_is() {
    let space = guest();
    let mut rng = Rng(2);
    let none = Passes { single: false, fold_pc: false, fuse: false, drop_flags: false };
    let passes = [
        Passes { fold_pc: true, ..none },
        Passes { fuse: true, ..none },
        Passes { drop_flags: true, ..none },
        Passes::ALL,
    ];
    let mut changed = [0; 4];
    for round in 0..40_000 {
        let is_thumb = round % 2 == 0;
        let size = if is_thumb { 2 } else { 4 };
        let start = BASE + (round % 64) * 4;
        let end = start + 12 * size;
        for pc in (start..end).step_by(size as usize) {
            let code = random_calculation(&mut rng, is_thumb);
            if is_thumb { space.write(VAddr(pc), code as u16) } else { space.write(VAddr(pc), code) }
        }
        let mut state = Core { r: [0; 16], n: false, z: false, c: false, v: false };
        // Some small, so that comparisons are equal and shifts short.
        state.r = std::array::from_fn(|_| rng.next() as u32 >> (rng.next() % 4 * 10));
        let flags = rng.next();
        [state.n, state.z, state.c, state.v] = [1, 2, 4, 8].map(|bit| flags & bit != 0);

        // Every way ends in a branch.
        space.write(VAddr(end), if is_thumb { 0xE000 } else { 0xEA00_0000u32 });
        let run = |passes| {
            let (mut core, mut pc, mut code) = (state, start, vec![]);
            let target = loop {
                let first = code.len();
                let len = build(&space, pc, is_thumb, passes, &mut FusionStats::default(), &mut code);
                match core.run(&code[first..], pc) {
                    Ok(next) => assert_eq!(next, pc + len),
                    Err(target) => break target,
                }
                pc += len;
            };
            core.r[15] = 0;
            ((target, core), code)
        };
        let (expected, plain) = run(none);
        for (passes, changed) in passes.iter().zip(&mut changed) {
            let (result, code) = run(*passes);
            assert_eq!(result, expected, "{is_thumb} {plain:#?} {code:#?}");
            *changed += u32::from(code != plain);
        }
    }
    assert!(changed.iter().all(|&count| count > 1000), "{changed:?}");
}

#[test]
fn reads_of_the_pc() {
    let space = guest();
    // ldr r0, [pc, #8]; add r1, pc, #4; mov r2, pc, lsr #4; movs r3, pc, lsl #4, whose carry is not bit 31; sub pc, pc, #4
    let ops = arm(&space, BASE, &[0xE59F_0008, 0xE28F_1004, 0xE1A0_222F, 0xE1B0_320F, 0xE24F_F004]);
    assert_eq!(handlers(&ops), [LdrLit, Mov, Mov, PcSetup, MovS, Mov, EndBlock]);
    let constants = [&ops[0], &ops[1], &ops[2], &ops[3], &ops[5]].map(|op| op.imm);
    assert_eq!(constants, [BASE + 16, BASE + 16, (BASE + 16) >> 4, BASE + 20, BASE + 20]);
    assert_eq!((ops[3].size, ops[3].ticks), (0, ops[2].ticks));
    assert_eq!((ops[4].rm, ops[4].shift, ops[4].amount), (15, Shift::Lsl, 4));

    // A store of the PC reads it, `rrx` needs carry: adc r0, pc, #0; str pc, [r1]; mov r0, pc, rrx
    let ops = arm(&space, BASE, &[0xE2AF_0000, 0xE1A0_006F, 0xE581_F000]);
    assert_eq!(handlers(&ops), [PcSetup, Adc, PcSetup, Mov, PcSetup, Str, EndBlock]);

    // add r0, pc; mov pc, pc
    let ops = thumb(&space, BASE, &[0x4478, 0x46FF]);
    assert_eq!(handlers(&ops), [Add, PcSetup, ThumbMovHi, EndBlock]);
    assert_eq!((ops[0].rn, ops[0].imm, ops[1].imm), (0, BASE + 4, BASE + 6));
}

#[test]
fn a_block_has_a_slot_for_its_end() {
    let space = guest();
    let nop = 0xE1A0_0000;
    assert_eq!(arm(&space, BASE, &[nop; 40]).len(), MAX_BLOCK_SIZE);
    // An instruction that needs two slots does not fit any more, and starts the next block.
    let mut code = [nop; 40];
    code[30] = 0xE2AF_0000;
    let mut ops = arm(&space, BASE, &code);
    assert_eq!((ops.len(), ops[29].handler, ops[30].handler), (31, Mov, EndBlock));
    ops.clear();
    assert_eq!(decode(&space, BASE, false, &mut ops), 120);
    code[29] = 0xE2AF_0000;
    let ops = arm(&space, BASE, &code);
    assert_eq!((ops.len(), ops[30].handler, ops[31].handler), (32, Adc, EndBlock));
}

/// A read of an unmapped page is reported as an error of the guest.
#[test]
fn decoding_does_not_read_unmapped_pages_ahead() {
    use std::sync::{Arc, Mutex};
    let space = guest();
    let reads = Arc::new(Mutex::new(vec![]));
    let log = reads.clone();
    space.set_watch_handler(Some(Arc::new(move |addr: VAddr, _, _| log.lock().unwrap().push(addr.0))));
    let end = BASE + 2 * PAGE_SIZE;

    // The code behind these would be decoded as well, or looked at for a branch: ldmia sp!, {pc}; cmp r0, #1;
    // add r0, r0, #4; and the last with cmp r0, r1 behind it.
    for (code, last) in [(&[0xE8BD_8000][..], Ldm), (&[0xE350_0001], Cmp), (&[0xE280_0004], Add)] {
        assert_eq!(handlers(&arm(&space, end - 4, code)), [last, EndBlock]);
    }
    assert_eq!(handlers(&arm(&space, end - 8, &[0xE280_0004, 0xE150_0001])), [Add, Cmp, EndBlock]);
    // pop {pc}; cmp r0, #1; and two of them, the second at the last halfword
    assert_eq!(handlers(&thumb(&space, end - 2, &[0xBD00])), [ThumbPop, EndBlock]);
    assert_eq!(handlers(&thumb(&space, end - 2, &[0x2801])), [ThumbCmpImm8, EndBlock]);
    let mut ops = vec![];
    space.write(VAddr(end - 4), [0x2801u16, 0x2801]);
    assert_eq!(decode(&space, end - 4, true, &mut ops), 2);
    assert_eq!(*reads.lock().unwrap(), []);

    // Code that is really to run there.
    ops.clear();
    decode(&space, end, false, &mut ops);
    assert!(reads.lock().unwrap().iter().all(|&addr| addr == end));
    assert!(!reads.lock().unwrap().is_empty());
}

#[test]
fn flags_are_kept_where_the_block_is_left() {
    let space = guest();
    // cmp r0, #1; adds r1, #1; pop {pc}; cmp r0, #1
    let ops = thumb(&space, BASE, &[0x2801, 0x3101, 0xBD00, 0x2801, 0xDE00]);
    assert_eq!(handlers(&ops)[..3], [ThumbCmpImm8, ThumbAddImm8, ThumbPop]);
    assert_eq!((ops[2].imm, ops[2].rs, ops[2].first_offset(), ops[2].writeback()), (1 << 15, 1, 0, 4));
    // Without the PC in the list the last comparison overwrites them.
    let ops = thumb(&space, BASE, &[0x2801, 0x3101, 0xBC01, 0x2801, 0xDE00]);
    assert_eq!(handlers(&ops)[..3], [ThumbCmpImm8, Add, ThumbPop]);
    // adds r1, r1, #1; ldmia sp!, {r4, pc}; cmp r0, #1; udf
    let ops = arm(&space, BASE, &[0xE291_1001, 0xE8BD_8010, 0xE350_0001, 0xE7F0_00F0]);
    assert_eq!(handlers(&ops), [AddS, Ldm, Cmp, Invalid, EndBlock]);
    // What is undefined costs nothing.
    assert_eq!(ops[3].ticks, ops[2].ticks);
}

#[test]
fn loops_of_one_op_are_unrolled_when_hot() {
    let space = guest();
    let mut stats = FusionStats::default();
    let mut check = |is_thumb, code: u32, before, after| {
        space.write(VAddr(BASE), code);
        let mut block = BasicBlock { start_pc: BASE, ..BasicBlock::default() };
        block.decode(&space, is_thumb, &mut stats);
        assert_eq!(handlers(&block.ops), [before, EndBlock]);
        block.reoptimize(&mut stats);
        assert_eq!(handlers(&block.ops), [after, EndBlock]);
        // Only once, also after the address was decoded anew.
        block.decode(&space, is_thumb, &mut stats);
        block.reoptimize(&mut stats);
        assert_eq!(handlers(&block.ops), [before, EndBlock]);
    };
    space.write(VAddr(BASE + 4), 0x1AFF_FFFDu32); // bne to the start
    check(false, 0xE250_0001, FusedSubsBcc, ArmUnrolledSubsLoop); // subs r0, r0, #1
    check(false, 0xE350_0001, FusedCmpBcc, FusedCmpBcc);
    space.write(VAddr(BASE + 4), 0x0AFF_FFFDu32); // beq
    check(false, 0xE250_0001, FusedSubsBcc, FusedSubsBcc);
    check(true, 0xD1FD_3801, ThumbFusedSubsBcc, ThumbUnrolledSubsLoop);
    check(true, 0xD1FD_4288, ThumbFusedCmpRegBcc, ThumbUnrolledCmpLoop);
    check(true, 0xD1FC_3801, ThumbFusedSubsBcc, ThumbFusedSubsBcc); // elsewhere
    assert_eq!(stats.hot_blocks_reoptimized, 3);
}

#[test]
fn a_single_step_is_one_instruction() {
    let space = guest();
    let step = |is_thumb| {
        let mut ops = vec![];
        let len = decode_one(&space, BASE, is_thumb, &mut ops);
        (len, handlers(&ops))
    };
    space.write(VAddr(BASE), [0xE350_0001u32, 0x0A00_0000]);
    assert_eq!(step(false), (4, vec![Cmp, EndBlock]));
    space.write(VAddr(BASE), 0xE2AF_0000u32);
    assert_eq!(step(false), (4, vec![PcSetup, Adc, EndBlock]));
    space.write(VAddr(BASE), [0x2801u16, 0xD000]);
    assert_eq!(step(true), (2, vec![ThumbCmpImm8, EndBlock]));
    space.write(VAddr(BASE), [0xF000u16, 0xF801]);
    assert_eq!(step(true), (4, vec![ThumbBl, EndBlock]));
}
