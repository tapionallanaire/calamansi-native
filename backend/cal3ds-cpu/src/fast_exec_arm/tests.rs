// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::vfp::fpscr;
use crate::{CpuEnv, ExclusiveMonitor};
use cal3ds_api::{PAddr, regions::*};
use cal3ds_mem::GuestMemory;

const CODE: u32 = 0x0010_0000;
const DATA: u32 = HEAP_VADDR;
const SVC_1: u32 = 0xEF00_0001;
const NOP: u32 = 0xE1A0_0000;

/// ARM without what the other units have to add. A pair that `fast_decode` joins ends the program.
fn table() -> &'static Handlers {
    static TABLE: LazyLock<Handlers> = LazyLock::new(|| {
        let mut table = arm_handlers();
        table[Opcode::Invalid as usize] = |f, op| {
            f.halt = Some(Halt::Fault { pc: VAddr(f.pc) });
            f.chains_left = 0;
            f.leave(op)
        };
        table
    });
    &TABLE
}

/// `svc` adds its number to r0 and stops if it is odd.
#[derive(Default)]
struct Env {
    left: i64,
    used: u64,
    breakpoint: Option<u32>,
    debugging: bool,
    on_svc: Option<fn(&mut CpuState)>,
}
impl CpuEnv for Env {
    fn svc(&mut self, state: &mut CpuState, number: u32) -> SvcExit {
        state.ctx.r[0] = state.ctx.r[0].wrapping_add(number);
        if let Some(on_svc) = self.on_svc {
            on_svc(state);
        }
        if number & 1 != 0 { SvcExit::Stop } else { SvcExit::Continue }
    }
    fn ticks_left(&self) -> u64 {
        self.left.max(0) as u64
    }
    fn add_ticks(&mut self, ticks: u64) {
        self.left -= ticks as i64;
        self.used += ticks;
    }
    fn breakpoint(&self, pc: VAddr) -> bool {
        self.breakpoint == Some(pc.0)
    }
    fn debugging(&self) -> bool {
        self.debugging
    }
}

struct Console {
    core: FastInterpreter,
    space: AddressSpace,
    monitor: ExclusiveMonitor,
    state: CpuState,
    env: Env,
}

/// A page of code and four of data.
fn space() -> AddressSpace {
    let memory = GuestMemory::new(true).unwrap();
    let space = memory.space(&PageTable::new());
    space.map(VAddr(CODE), PAGE_SIZE, PAddr(FCRAM_PADDR));
    space.map(VAddr(DATA), 4 * PAGE_SIZE, PAddr(FCRAM_PADDR + 0x10_0000));
    space
}

impl Console {
    fn new(code: &[u32]) -> Self {
        let mut state = CpuState::default();
        state.ctx.cpsr = 0x10;
        state.ctx.r[15] = CODE;
        let console = Self {
            core: FastInterpreter::with_handlers(table()),
            space: space(),
            monitor: ExclusiveMonitor::new(2),
            state,
            env: Env { left: 1000, ..Env::default() },
        };
        console.write(code);
        console
    }
    fn write(&self, code: &[u32]) {
        self.space.write_block(VAddr(CODE), bytemuck::cast_slice(code));
    }
    fn cx<'a>(space: &'a AddressSpace, monitor: &'a ExclusiveMonitor, env: &'a mut Env) -> RunContext<'a> {
        RunContext { core: 0, space, monitor, env }
    }
    fn run(&mut self) -> Halt {
        self.core.run(&mut self.state, &mut Self::cx(&self.space, &self.monitor, &mut self.env))
    }
    fn step(&mut self) -> Halt {
        self.core.step(&mut self.state, &mut Self::cx(&self.space, &self.monitor, &mut self.env))
    }
    /// From the start, up to `svc 1`.
    fn run_code(&mut self, code: &[u32]) {
        self.write(code);
        self.space.write(VAddr(CODE + code.len() as u32 * 4), SVC_1);
        self.core.clear_code();
        self.state.ctx.r[15] = CODE;
        self.env.left = 1000;
        let r0 = self.state.ctx.r[0];
        assert_eq!(self.run(), Halt::Reschedule, "{code:08X?}, r0 was {r0:08X}");
        self.state.ctx.r[0] = self.state.ctx.r[0].wrapping_sub(1);
    }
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

/// Fixed bits of instructions, and those to fill in.
#[rustfmt::skip]
const FORMS: [(u32, u32); 49] = [
    // Data processing.
    (0xE000_0000, 0x01FF_FFEF), (0xE000_0000, 0x01FF_FFEF), (0xE000_0010, 0x01FF_FF6F), (0xE200_0000, 0x01FF_FFFF),
    (0xE200_0000, 0x01FF_FFFF), (0xE110_0000, 0x006F_0FEF), (0xE1B0_0000, 0x0040_FFEF), (0xE1B0_0060, 0x0040_F00F),
    // Loads and stores.
    (0xE400_0000, 0x03FF_FFFF), (0xE600_0000, 0x01FF_FFEF), (0xE000_0090, 0x01FF_FF6F), (0xE1C0_00D0, 0x001F_E00F),
    (0xE800_0000, 0x01FF_FFFF), (0xE800_0000, 0x01FF_7FFF),
    // Branches.
    (0xEA00_0000, 0x0100_0007), (0xEA00_0000, 0x0100_0007), (0xE12F_FF10, 0x0000_002F),
    // Multiplies, saturation, clz, mrs, msr, CP15, svc.
    (0xE000_0090, 0x00FF_FF0F), (0xE100_0080, 0x006F_FF6F), (0xE100_0050, 0x006F_F00F), (0xE16F_0F10, 0x0000_F00F),
    (0xE10F_0000, 0x0000_F000), (0xE120_F000, 0x000D_000F), (0xE320_F000, 0x000D_0FFF), (0xEE0D_0F10, 0x0010_F060),
    (0xEF00_0000, 0x00FF_FFFF),
    // Byte order, parallel arithmetic, extend, saturate, pack, sel, usad8, bit fields, movw and movt.
    (0xE6BF_0F30, 0x0040_F08F), (0xE600_0F10, 0x007F_F0EF), (0xE600_0F10, 0x007F_F0EF), (0xE600_0F10, 0x007F_F0EF),
    (0xE680_0070, 0x007F_FC0F), (0xE6A0_0010, 0x005F_FFEF), (0xE680_0010, 0x000F_FFCF), (0xE680_0FB0, 0x000F_F00F),
    (0xE780_0010, 0x000F_FF0F), (0xE7C0_0010, 0x001F_FF8F), (0xE7A0_0050, 0x005F_FF8F), (0xE300_0000, 0x004F_FFFF),
    // Exclusive access.
    (0xE190_0F9F, 0x006F_F000), (0xE180_0F90, 0x006F_F00F), (0xF57F_F01F, 0),
    // VFP loads, stores and moves.
    (0xED00_0A00, 0x009F_F13F), (0xED00_0A00, 0x00DF_F03F), (0xECA0_0A00, 0x001F_F107), (0xED20_0A00, 0x001F_F107),
    (0xEC80_0A00, 0x003F_F107), (0xEE00_0A10, 0x001F_F080), (0xEC40_0B10, 0x001F_F00F), (0xEEF1_FA10, 0),
];

/// Up to six random instructions and `svc 1`.
fn program(rng: &mut Rng) -> Vec<u32> {
    let mut out = vec![];
    let first = rng.next();
    for _ in 0..1 + (first >> 40) % 6 {
        let v = rng.next();
        let (fixed, open) = FORMS[(v >> 8) as usize % FORMS.len()];
        let mut w = fixed | (v >> 32) as u32 & open;
        // What the C++ does wrong, or undefined in C++: the odd word of `fldmx`, a pair of moves to one register, and
        // bit fields without bits.
        if w & 0x0E00_0F00 == 0x0C00_0B00 {
            w &= !1;
        }
        if w & 0x0FF0_00F0 == 0x0C50_0010 && w >> 12 & 15 == w >> 16 & 15 {
            w ^= 1 << 12;
        }
        if w & 0x0FE0_0070 == 0x07C0_0010 && (w >> 16 & 31) < (w >> 7 & 31) {
            w &= !0xF80;
        }
        // The C++ compares the size of an exclusive store with that of the load, the monitor of all cores does not.
        if w & 0x0F80_0FF0 == 0x0180_0F90 {
            w = w & !0x0060_0000 | first as u32 & 0x0060_0000;
        }
        // No stores over the program itself.
        let is_store = matches!(w >> 25 & 7, 2 | 4 | 6)
            || w & 0x0E00_0010 == 0x0600_0000
            || w & 0x0E00_0090 == 0x90 && w & 0x60 != 0;
        if is_store && w & 1 << 20 == 0 && w >> 16 & 15 == 15 {
            w ^= 1 << 16;
        }
        let cond = v as u32 & 63;
        if w >> 28 == 14 && cond < 14 {
            w = w & 0x0FFF_FFFF | cond << 28;
        }
        // Keeps comparisons and branches apart.
        if w & 0x0E00_0000 == 0x0A00_0000 {
            out.push(NOP);
        }
        out.push(w);
    }
    out.push(SVC_1);
    out
}

/// Not an address in Luma3DS's alias of memory, which the C++ was built without.
fn word(v: u64) -> u32 {
    let w = (v >> 32) as u32;
    if matches!(w >> 28, 9 | 10) { w ^ 1 << 30 } else { w }
}
/// Half of the values are addresses of data.
fn value(rng: &mut Rng) -> u32 {
    const SPECIAL: [u32; 8] = [0, 1, 0x7FFF_FFFF, 0x8000_0000, 0xFFFF_FFFF, 0x7FFF_8000, 0x00FF_00FF, 31];
    let v = rng.next();
    let w = word(v);
    match v & 7 {
        0..=3 => DATA + 0x1000 + (w & 0x1FFC),
        4 => SPECIAL[(w >> 8) as usize % 8],
        5 => w & 63,
        _ => w,
    }
}

/// The digest is of the registers, ticks and memory that `fastinterp.cpp` itself leaves, built for x86-64 with these
/// changes: `blx` reads its register before it writes `lr`, `uhsub8` keeps its bytes apart, `msr` and `mcr` change what
/// user mode may change, flags are live where `ldm` loads the PC, an instruction that is not known stops it, and so do
/// Thumb and a jump out of the page of code.
#[test]
fn random_programs_end_as_in_the_cpp() {
    const SLOTS: usize = 64;
    let mut console = Console::new(&[]);
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    let mut eat = |word: u32| hash = (hash ^ u64::from(word)).wrapping_mul(0x100_0000_01B3);
    for case in 0..64 * 1024 {
        let slot = case % SLOTS;
        let Console { core, space, monitor, state, env } = &mut console;
        if slot == 0 {
            space.write_block(VAddr(CODE), bytemuck::cast_slice(&[0xE7F0_00F0u32; 1024]));
            let data: Vec<u32> = (0..4096).map(|_| word(rng.next())).collect();
            space.write_block(VAddr(DATA), bytemuck::cast_slice(&data));
            state.ctx.fpr.fill_with(|| (rng.next() >> 32) as u32);
            core.clear_code();
        }
        let at = CODE + slot as u32 * 64;
        space.write_block(VAddr(at), bytemuck::cast_slice(&program(&mut rng)));
        state.ctx.r[..15].fill_with(|| value(&mut rng));
        state.ctx.r[15] = at;
        let v = rng.next();
        state.ctx.cpsr = 0x10 | v as u32 & 0xF80F_0000;
        state.ctx.fpscr = (v >> 32) as u32 & NZCV;
        (state.uprw, state.tls) = ((v >> 36) as u32, (v >> 40) as u32);
        monitor.clear_all();
        *env = Env { left: 60, ..Env::default() };

        let mut cx = Console::cx(space, monitor, env);
        core.use_table_of(cx.space);
        let mut f = FastFrame::new(state, &mut cx);
        while f.halt.is_none() && f.cx.env.ticks_left() > 0 && !f.is_thumb() && f.pc & !PAGE_MASK == CODE {
            core.run_blocks(&mut f);
            f.report_ticks();
        }
        f.store();

        state.ctx.r.into_iter().for_each(&mut eat);
        [state.ctx.cpsr, state.ctx.fpscr, state.uprw, env.used as u32].into_iter().for_each(&mut eat);
        if slot == SLOTS - 1 {
            state.ctx.fpr.into_iter().for_each(&mut eat);
            (0..4096).for_each(|i| eat(space.read(VAddr(DATA + i * 4))));
        }
    }
    assert_eq!(hash, 0xC60B_2AEA_98D6_C883);
    // One block more than there: `msr` leaves the block if it changes the order of bytes.
    let stats = console.core.stats;
    assert_eq!((stats.blocks_decoded, stats.dead_flags_eliminated), (80044, 454));
}

/// Against the definitions: every condition with every value of the flags, and sums of all signs and carries.
#[test]
fn flags_and_conditions() {
    for nzcv in 0..16u32 {
        let [v, c, z, n] = [0, 1, 2, 3].map(|bit| nzcv >> bit & 1 != 0);
        let holds =
            [z, !z, c, !c, n, !n, v, !v, c && !z, !c || z, n == v, n != v, !z && n == v, z || n != v, true, true];
        for (condition, holds) in holds.into_iter().enumerate() {
            assert_eq!(passes(condition as u8, nzcv << 28), holds, "{condition} {nzcv:04b}");
        }
    }
    let values = [0, 1, 2, 0x7FFF_FFFE, 0x7FFF_FFFF, 0x8000_0000, 0x8000_0001, 0xFFFF_FFFE, 0xFFFF_FFFFu32];
    for (a, b) in values.into_iter().flat_map(|a| values.map(|b| (a, b))) {
        for carry in [false, true] {
            let (sum, nzcv) = add_with_carry(a, b, carry);
            let signed = i64::from(a as i32) + i64::from(b as i32) + i64::from(carry);
            let unsigned = u64::from(a) + u64::from(b) + u64::from(carry);
            let expected = [(signed as i32) < 0, sum == 0, unsigned > 0xFFFF_FFFF, i32::try_from(signed).is_err()];
            assert_eq!(sum, unsigned as u32);
            assert_eq!([31, 30, 29, 28].map(|bit| nzcv >> bit & 1 != 0), expected, "{a:X} {b:X} {carry}");
        }
        assert_eq!(subtract(a, b).1 & CARRY != 0, a >= b);
        assert_eq!(subtract(a, b).1 & OVERFLOW != 0, (a as i32).checked_sub(b as i32).is_none());
    }
}

#[test]
fn what_the_cpp_gets_wrong() {
    let mut console = Console::new(&[]);
    // blx lr
    console.write(&[0xE12F_FF3E, SVC_1, NOP, SVC_1]);
    console.state.ctx.r[14] = CODE + 8;
    assert_eq!(console.run(), Halt::Reschedule);
    assert_eq!((console.state.ctx.r[14], console.state.ctx.r[15]), (CODE + 4, CODE + 16));

    // uhsub8 r1, r2, r3
    (console.state.ctx.r[2], console.state.ctx.r[3]) = (0x0000_0010, 0x0000_0120);
    console.run_code(&[0xE672_1FF3]);
    assert_eq!(console.state.ctx.r[1], 0x0000_FFF8);

    // msr cpsr_fsxc, r1: neither the mode, nor Thumb, nor the masks of interrupts.
    console.state.ctx.r[1] = 0xFFFF_FDFF;
    console.run_code(&[0xE12F_F001]);
    assert_eq!(console.state.ctx.cpsr, 0xF80F_0010);

    // ldrexb and strex of the last byte, through the monitor of all cores.
    (console.state.ctx.r[1], console.state.ctx.r[2]) = (DATA, 7);
    console.space.write(VAddr(DATA), 5u32);
    console.run_code(&[0xE191_3F9F]);
    assert!(console.monitor.store(0, &console.space, VAddr(DATA), 6u32));
    console.run_code(&[0xE181_3F92]);
    assert_eq!((console.state.ctx.r[3], console.space.read::<u32>(VAddr(DATA))), (1, 6));
    console.run_code(&[0xE191_3F9F, 0xE181_3F92]);
    assert_eq!((console.state.ctx.r[3], console.space.read::<u32>(VAddr(DATA))), (0, 7));
    console.run_code(&[0xE191_3F9F, 0xF57F_F01F, 0xE181_3F92]);
    assert_eq!(console.state.ctx.r[3], 1);
}

#[test]
fn moves_of_the_vfp_that_do_not_fit_an_op() {
    let mut console = Console::new(&[]);
    (console.state.ctx.r[1], console.state.ctx.r[2]) = (DATA, 0x1234_5678);
    // vmov.32 d1[1], r2; vmov s6, s7, r1, r2; vmov.32 r3, d1[1]; vmrs r4, fpsid; vmsr fpscr, r2; vmrs r5, fpscr
    console.run_code(&[0xEE21_2B10, 0xEC42_1A13, 0xEE31_3B10, 0xEEF0_4A10, 0xEEE1_2A10, 0xEEF1_5A10]);
    assert_eq!(console.state.ctx.fpr[3], 0x1234_5678);
    assert_eq!(console.state.ctx.fpr[6..8], [DATA, 0x1234_5678]);
    assert_eq!(console.state.ctx.r[1..6], [DATA, 0x1234_5678, 0x1234_5678, 0x4101_20B4, 0x1234_5678]);
    // fstmiax r1!, {d0, d1}; fldmdbx r1!, {d4, d5}
    console.state.ctx.fpr[..4].copy_from_slice(&[1, 2, 3, 4]);
    console.run_code(&[0xECA1_0B05]);
    assert_eq!(console.state.ctx.r[1], DATA + 20);
    console.run_code(&[0xED31_4B05]);
    assert_eq!((console.state.ctx.r[1], &console.state.ctx.fpr[8..12]), (DATA, &[1, 2, 3, 4][..]));
    // vldmia r1, {s30 to s61}: there are 32 singles, and the C++ takes the words behind them.
    console.run_code(&[0xEC91_FA20]);
}

/// With every mode of rounding, flush to zero, default NaN, set and cleared flags and short vectors.
#[test]
fn arithmetic_is_that_of_the_vfp_unit() {
    let mut console = Console::new(&[]);
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    #[rustfmt::skip]
    let operations = [
        0xEE00_0A00u32, 0xEE00_0A40, 0xEE10_0A00, 0xEE10_0A40, 0xEE20_0A00, 0xEE20_0A40, 0xEE30_0A00, 0xEE30_0A40,
        0xEE80_0A00, 0xEEB0_0A40, 0xEEB0_0AC0, 0xEEB1_0A40, 0xEEB1_0AC0, 0xEEB4_0A40, 0xEEB4_0AC0, 0xEEB5_0A40,
        0xEEB5_0AC0, 0xEEB7_0AC0, 0xEEB8_0A40, 0xEEB8_0AC0, 0xEEBC_0A40, 0xEEBC_0AC0, 0xEEBD_0A40, 0xEEBD_0AC0,
    ];
    for round in 0..200 * operations.len() {
        // Double precision with every other one; random registers in the banks.
        let v = rng.next();
        let word = operations[round % operations.len()] | ((round / operations.len() % 2) as u32 * 0x100);
        let registers = if word & 0x00B0_0000 == 0x00B0_0000 { 0x0040_F02F } else { 0x004F_F0AF };
        // Doubles have 16 registers.
        let registers = if word & 0x100 != 0 { registers & !0x0040_00A0 } else { registers };
        let word = word | v as u32 & registers;
        console.write(&[word]);
        let Console { space, monitor, state, env, .. } = &mut console;
        let mut ops = vec![];
        decode_one(space, CODE, false, &mut ops);
        assert_ne!(ops[0].handler, Opcode::Invalid, "{word:08X}");
        for _ in 0..200 {
            let v = rng.next();
            let modes = if v & 3 == 0 { 0x03F7_009F } else { 0x03C0_009F };
            state.ctx.fpscr = (v >> 32) as u32 & modes | if v & 12 != 0 { fpscr::IXC } else { 0 };
            for i in 0..32 {
                let v = rng.next();
                let w = (v >> 32) as u32;
                state.ctx.fpr[i] = match v & 7 {
                    0 => w & 0x8000_0000,
                    1 => w,
                    2 => w & 0x80FF_FFFF | 0x7F00_0000,
                    3 => w & 0x81FF_FFFF,
                    4 => w & 0x81FF_F000 | 0x3F00_0000,
                    5 => w & 0x8000_0003 | 0x3F80_0000,
                    _ => w & 0x8FFF_FFFF | 0x3000_0000,
                };
            }
            let mut expected = *state;
            assert!(crate::vfp::data_processing(&mut expected, word));
            let mut cx = Console::cx(space, monitor, env);
            let mut f = FastFrame::new(state, &mut cx);
            f.pc = CODE;
            assert_eq!(table()[ops[0].handler as usize](&mut f, &ops[0]), 1);
            assert_eq!(state.ctx.fpr, expected.ctx.fpr, "{word:08X} {:08X}", expected.ctx.fpscr);
            assert_eq!(state.ctx.fpscr, expected.ctx.fpscr, "{word:08X}");
        }
    }
}

#[test]
fn a_product_rounded_up_to_the_smallest_normal_number_underflows() {
    let mut console = Console::new(&[]);
    // vmul.f32 s2, s0, s1: (1 - 2^-24) * 2^-126, rounding to nearest, and IXC is set already.
    for (mode, result) in [(0, 0x0080_0000), (fpscr::FLUSH_TO_ZERO, 0)] {
        console.state.ctx.fpr[..2].copy_from_slice(&[0x3F7F_FFFF, 0x0080_0000]);
        console.state.ctx.fpscr = mode | fpscr::IXC;
        console.run_code(&[0xEE20_1A20]);
        assert_eq!(console.state.ctx.fpr[2], result);
        assert_eq!(console.state.ctx.fpscr, mode | fpscr::IXC | fpscr::UFC);
    }
}

#[test]
fn the_slice_ends_and_calls_see_the_time() {
    // add r0, r0, #1; b .-4
    let mut console = Console::new(&[0xE280_0001, 0xEAFF_FFFD]);
    console.env.left = 100;
    assert_eq!(console.run(), Halt::SliceEnd);
    let turns = console.state.ctx.r[0];
    assert_eq!(console.state.ctx.r[15], CODE);
    // The core looks at the time after 17 blocks.
    assert_eq!((turns % 17, console.env.used % u64::from(turns)), (0, 0));
    assert!(console.env.left <= 0 && console.env.left > -100, "{}", console.env.left);
    assert_eq!(console.run(), Halt::SliceEnd);
    assert_eq!(console.state.ctx.r[0], turns, "nothing left");

    // The first call goes on, the second one stops behind itself, and the ticks before each are reported.
    let mut console = Console::new(&[NOP, 0xEF00_0002, NOP, NOP, SVC_1, NOP]);
    assert_eq!(console.run(), Halt::Reschedule);
    assert_eq!((console.state.ctx.r[0], console.state.ctx.r[15]), (3, CODE + 20));
    let all = console.env.used;
    let code = [NOP, 0xEF00_0002, NOP, NOP, SVC_1];
    assert_eq!(all, code.into_iter().map(crate::interface::ticks_of_arm).map(u64::from).sum::<u64>());
}

#[test]
fn a_call_may_switch_the_thread() {
    // cmp r1, r1 sets Z and C; the other thread has N, runs `addmi r2, r2, #1` and ends.
    let mut console = Console::new(&[0xE151_0001, 0xEF00_0002, 0xE7F0_00F0, 0xE7F0_00F0, 0x4282_2001, SVC_1]);
    console.env.on_svc = Some(|state| {
        if state.ctx.r[15] == CODE + 8 {
            assert_eq!(state.ctx.cpsr, 0x6000_0010);
            state.ctx = Default::default();
            state.ctx.cpsr = 0x8000_0010;
            state.ctx.r[15] = CODE + 16;
        }
    });
    assert_eq!(console.run(), Halt::Reschedule);
    assert_eq!(console.state.ctx.r[..3], [1, 0, 1]);
    assert_eq!(console.state.ctx.cpsr, 0x8000_0010);
}

#[test]
fn a_pc_without_code_uses_up_the_slice() {
    let mut console = Console::new(&[]);
    console.state.ctx.r[15] = 0x4000_0000;
    assert_eq!(console.run(), Halt::SliceEnd);
    assert_eq!((console.env.left, console.state.ctx.r[15]), (0, 0x4000_0000));
}

#[test]
fn changed_code_runs_after_it_was_invalidated() {
    let mut console = Console::new(&[0xE3A0_1001, SVC_1]);
    let r1 = |console: &mut Console| {
        console.state.ctx.r[15] = CODE;
        assert_eq!(console.run(), Halt::Reschedule);
        console.state.ctx.r[1]
    };
    assert_eq!(r1(&mut console), 1);
    console.write(&[0xE3A0_1002]);
    assert_eq!(r1(&mut console), 1, "decoded before");
    console.core.invalidate_code(VAddr(CODE + 8), 4);
    assert_eq!(r1(&mut console), 1, "behind the block");
    console.core.invalidate_code(VAddr(CODE), 4);
    assert_eq!(r1(&mut console), 2);
    console.write(&[0xE3A0_1003]);
    console.core.clear_code();
    assert_eq!(r1(&mut console), 3);
    // Another process has other code at the same address.
    console.space = space();
    console.write(&[0xE3A0_1004, SVC_1]);
    assert_eq!(r1(&mut console), 4);
}

#[test]
fn a_step_is_one_instruction() {
    // mov r1, pc; bx r2
    let mut console = Console::new(&[0xE1A0_100F, 0xE12F_FF12, NOP]);
    console.state.ctx.r[2] = CODE + 9;
    assert_eq!(console.step(), Halt::SliceEnd);
    assert_eq!((console.state.ctx.r[1], console.state.ctx.r[15]), (CODE + 8, CODE + 4));
    assert_eq!(console.step(), Halt::SliceEnd);
    assert_eq!((console.state.ctx.r[15], console.state.ctx.cpsr), (CODE + 8, 0x10 | CPSR_T));
    assert_eq!(
        console.env.used,
        u64::from(crate::interface::ticks_of_arm(0xE1A0_100F) + crate::interface::ticks_of_arm(0xE12F_FF12))
    );
}

/// The decoder gives ARM handlers to the VFP instructions of Thumb-2.
#[test]
fn vfp_in_thumb_state() {
    let mut console = Console::new(&[]);
    // vadd.f32 s2, s0, s1 with a denormal, which only the encoding can do; vldr s3, [r1, #4]
    console.space.write_block(VAddr(CODE), bytemuck::cast_slice(&[0xEE30u16, 0x1A20, 0xEDD1, 0x1A01]));
    console.space.write(VAddr(DATA + 4), 77u32);
    console.state.ctx.cpsr |= CPSR_T;
    console.state.ctx.r[1] = DATA;
    console.state.ctx.fpr[..2].copy_from_slice(&[5, 6]);
    assert_eq!((console.step(), console.step()), (Halt::SliceEnd, Halt::SliceEnd));
    assert_eq!(console.state.ctx.fpr[..4], [5, 6, 11, 77]);
    assert_eq!(console.state.ctx.r[15], CODE + 8);
}

#[test]
fn breakpoints_stop_at_their_instruction() {
    let mut console = Console::new(&[NOP, NOP, NOP, SVC_1]);
    console.env.breakpoint = Some(CODE + 8);
    console.env.debugging = true;
    assert_eq!(console.run(), Halt::Breakpoint);
    assert_eq!(console.state.ctx.r[15], CODE + 8);
    // Without a debugger only the beginnings of blocks are looked at.
    console.env.debugging = false;
    console.state.ctx.r[15] = CODE;
    assert_eq!(console.run(), Halt::Reschedule);
}

#[test]
fn a_block_that_runs_often_is_looked_at_once() {
    // subs r0, r0, #1; nop; bne
    let mut console = Console::new(&[0xE250_0001, NOP, 0x1AFF_FFFC, SVC_1]);
    console.state.ctx.r[0] = 5000;
    console.env.left = i64::MAX;
    assert_eq!(console.run(), Halt::Reschedule);
    assert_eq!(console.state.ctx.r[0], 1);
    assert_eq!(console.core.stats.hot_blocks_detected, 1);
    assert_eq!(console.core.stats.hot_blocks_reoptimized, 0);
}

/// `swp`, `umaal`, `setend` and the like, and big-endian data.
#[test]
#[ignore = "needs unit arm-ref-interp-exec"]
fn unknown_instructions_go_to_the_reference_interpreter() {
    static TABLE: LazyLock<Handlers> = LazyLock::new(arm_handlers);
    let mut console = Console::new(&[]);
    console.core = FastInterpreter::with_handlers(&TABLE);
    (console.state.ctx.r[1], console.state.ctx.r[2]) = (DATA, 0x1122_3344);
    console.space.write(VAddr(DATA), 5u32);
    // swp r3, r2, [r1]; setend be; ldr r4, [r1]; setend le; ldr r5, [r1]
    console.run_code(&[0xE101_3092, 0xF101_0200, 0xE591_4000, 0xF101_0000, 0xE591_5000]);
    assert_eq!(console.state.ctx.r[3..6], [5, 0x4433_2211, 0x1122_3344]);
    console.write(&[0xE7F0_00F0]);
    console.core.clear_code();
    console.state.ctx.r[15] = CODE;
    assert_eq!(console.run(), Halt::Fault { pc: VAddr(CODE) });
}
