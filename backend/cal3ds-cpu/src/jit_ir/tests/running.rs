// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-ir-regalloc`: random programs through the front end, the passes, the allocator, `jit_ops` and
//! `jit_runtime`, against the reference interpreter: what `tests/A32/fuzz_arm.cpp` and `fuzz_thumb.cpp` of dynarmic do.

use super::*;
use crate::jit_runtime::{JitRuntime, Translated};
use crate::ref_decode::{decode_arm, decode_thumb};
use crate::{CpuEnv, ExclusiveMonitor, RunContext, jit_ops, jit_thumb, ref_exec};
use cal3ds_api::{CpuState, Halt, PAddr, SvcExit, regions::*};
use cal3ds_mem::AddressSpace;

const CODE: u32 = HEAP_VADDR;
const DATA: u32 = HEAP_VADDR + PAGE_SIZE;
const BYTES: u32 = 4 * PAGE_SIZE;
const THUMB: u32 = 0x20;
/// What an instruction loads that takes it from beside the code, up to 0x300.
const LITERALS: u32 = 0x100;

/// Stops at call 0.
struct Time(u64);
impl CpuEnv for Time {
    fn svc(&mut self, _: &mut CpuState, _: u32) -> SvcExit {
        SvcExit::Stop
    }
    fn ticks_left(&self) -> u64 {
        self.0
    }
    fn add_ticks(&mut self, ticks: u64) {
        self.0 = self.0.saturating_sub(ticks);
    }
}

/// As the kernel would say of a program's code.
struct Program<'a>(&'a TranslateContext<'a>);
impl Guest for Program<'_> {
    fn read_code(&self, addr: VAddr) -> Option<u32> {
        self.0.guest.read_code(addr)
    }
    fn read_only_word(&self, addr: VAddr) -> Option<u32> {
        (CODE + LITERALS..CODE + PAGE_SIZE).contains(&addr.0).then(|| self.0.space.read(addr))
    }
    fn is_known(&self, location: Location) -> bool {
        self.0.guest.is_known(location)
    }
    fn is_checked(&self, pc: VAddr) -> bool {
        self.0.guest.is_checked(pc)
    }
}

/// Instructions: what they are, which bits may be anything, and where registers are named.
#[rustfmt::skip]
const ARM: &[(u32, u32, &[u32])] = &[
    // Loads and stores around r10, and with any address
    (0x059A_0000, 0xFFF, &[12]), (0x058A_0000, 0xFFF, &[12]), (0x051A_0000, 0x0FF, &[12]), (0x050A_0000, 0x0FF, &[12]),
    (0x059A_0000, 0x0FC, &[12]), (0x058A_0000, 0x0FC, &[12]), (0x059A_0000, 0x0FC, &[12]), (0x058A_0000, 0x0FC, &[12]),
    (0x05DA_0000, 0xFFF, &[12]), (0x05CA_0000, 0xFFF, &[12]), (0x01DA_00B0, 0xF0F, &[12]), (0x01CA_00B0, 0xF0F, &[12]),
    (0x01DA_00F0, 0xF0F, &[12]), (0x01DA_00D0, 0xF0F, &[12]), (0x01CA_00D0, 0x6F0C, &[]), (0x01CA_00F0, 0x6F0C, &[]),
    (0x089A_0001, 0x53FF, &[]), (0x088A_0001, 0x53FF, &[]), (0x0590_0000, 0xFFF, &[12, 16]), (0x0580_0000, 0xFFF, &[12, 16]),
    (0x019A_0F9F, 0, &[12]), (0x018A_0F90, 0, &[0, 12]),
    // Constants beside the code
    (0x059F_0100, 0xFC, &[12]), (0x059F_0100, 0xFC, &[12]), (0x05DF_0100, 0xFF, &[12]), (0x0D9F_0A40, 0x0040_F03F, &[]),
    // `mov`, `mvn`, multiplications, packed numbers
    (0x01A0_0000, 0x0010_0FE0, &[0, 12]), (0x01E0_0000, 0x0010_0FE0, &[0, 12]), (0x03A0_0000, 0x0010_0FFF, &[12]),
    (0x0000_0090, 0x0010_0000, &[0, 8, 16]), (0x0020_0090, 0x0010_0000, &[0, 8, 12, 16]),
    (0x0080_0090, 0x0070_0000, &[0, 8, 12, 16]), (0x0040_0090, 0, &[0, 8, 12, 16]), (0x0100_0080, 0x60, &[0, 8, 12, 16]),
    (0x0610_0F10, 0x60, &[0, 12, 16]), (0x0650_0F10, 0x60, &[0, 12, 16]), (0x0650_0F90, 0, &[0, 12, 16]), (0x0610_0FF0, 0, &[0, 12, 16]),
    (0x0620_0F10, 0x60, &[0, 12, 16]), (0x0670_0F10, 0x60, &[0, 12, 16]), (0x0680_0FB0, 0, &[0, 12, 16]),
    (0x0780_0010, 0, &[0, 8, 12, 16]), (0x06BF_0F30, 0x80, &[0, 12]), (0x06FF_0FB0, 0, &[0, 12]), (0x016F_0F10, 0, &[0, 12]),
    (0x06A0_0010, 0x001F_0FC0, &[0, 12]), (0x06E0_0010, 0x001F_0FC0, &[0, 12]), (0x06AF_0070, 0x0040_0C00, &[0, 12]),
    (0x06B0_0070, 0x0040_0C00, &[0, 12, 16]), (0x0680_0010, 0xFC0, &[0, 12, 16]), (0x0100_0050, 0x0060_0000, &[0, 12, 16]),
    (0x010F_0000, 0, &[12]), (0x0128_F000, 0, &[0]),
    // Floating point numbers
    (0x0D9A_0A00, 0x0040_F0FF, &[]), (0x0D8A_0A00, 0x0040_F0FF, &[]), (0x0D9A_0B00, 0xF0FF, &[]), (0x0D8A_0B00, 0xF0FF, &[]),
    (0x0E30_0A00, 0x004F_F0EF, &[]), (0x0E30_0B00, 0x000F_F04F, &[]), (0x0E20_0A00, 0x004F_F0AF, &[]),
    (0x0E20_0B00, 0x000F_F00F, &[]), (0x0E80_0A00, 0x004F_F0AF, &[]), (0x0E00_0A00, 0x004F_F0AF, &[]),
    (0x0EB4_0A40, 0x0040_F0AF, &[]), (0x0EB4_0B40, 0xF08F, &[]), (0x0EF1_FA10, 0, &[]), (0x0EF1_FA10, 0, &[]),
    (0x0EB1_0A40, 0x0040_F0AF, &[]), (0x0EB0_0A40, 0x0040_F0AF, &[]), (0x0EB7_0AC0, 0xF02F, &[]), (0x0EB7_0BC0, 0x0040_F00F, &[]),
    (0x0EB8_0A40, 0x0040_F0AF, &[]), (0x0EBC_0A40, 0x0041_F0AF, &[]), (0x0E00_0A10, 0x000F_0080, &[12]),
    (0x0E10_0A10, 0x000F_0080, &[12]), (0x0EF1_0A10, 0, &[12]),
];

fn arm(random: &mut Random) -> u32 {
    let (word, any, registers) = match random.below(3) {
        // Calculations: with a register shifted by a number, by a register, and with a number
        0 => {
            let op = random.below(16) as u32;
            let (all, shifted, by, number): (&[u32], _, _, _) = match op {
                8..=11 => (&[16], &[0, 16][..], &[0, 8, 16][..], 1 << 20),
                13 | 15 => (&[12], &[0, 12][..], &[0, 8, 12][..], 0),
                _ => (&[12, 16], &[0, 12, 16][..], &[0, 8, 12, 16][..], 0),
            };
            let word = op << 21 | number;
            random.of(&[
                (word, 0x0010_0FE0, shifted),
                (word | 0x10, 0x0010_0060, by),
                (word | 1 << 25, 0x0010_0FFF, all),
            ])
        }
        _ => random.of(ARM),
    };
    let mut word = word | random.next() & any;
    for at in registers {
        let register = random.of(&[0, 1, 2, 3, 4, 5, 9, 12, 13, 14]);
        word |= register << at;
    }
    word | random.of(&[14, 14, 14, 14, 0, 1, 1, 2, 12]) << 28
}
/// The two results are one register.
fn is_unpredictable(word: u32) -> bool {
    let nibble = |at: u32| word >> at & 15;
    word & 0x0F00_00F0 == 0x90 && nibble(12) == nibble(16) && word & 0x00C0_0000 != 0
        || word & 0x0FF0_0FF0 == 0x0180_0F90 && nibble(12) == nibble(0)
}

struct Reference {
    space: AddressSpace,
    monitor: ExclusiveMonitor,
    state: CpuState,
}
impl Reference {
    /// Up to behind the call. `false` if it does not come there.
    fn run(&mut self) -> bool {
        for _ in 0..60 {
            let pc = VAddr(self.state.ctx.r[15]);
            let op = match self.state.ctx.cpsr & THUMB {
                0 => decode_arm(self.space.read(pc)),
                _ => decode_thumb(self.space.read(pc)),
            };
            let mut time = Time(1000);
            let mut cx = RunContext { core: 0, space: &self.space, monitor: &self.monitor, env: &mut time };
            match ref_exec::execute(&op, &mut self.state, &mut cx) {
                None => {}
                Some(Halt::Reschedule) => return true,
                Some(_) => return false,
            }
        }
        false
    }
}

fn space() -> AddressSpace {
    let space = GuestMemory::new(true).unwrap().space(&PageTable::new());
    space.map(VAddr(CODE), BYTES, PAddr(FCRAM_PADDR));
    space
}
fn all_of(space: &AddressSpace) -> Vec<u8> {
    let mut data = vec![0; BYTES as usize];
    space.read_block(VAddr(CODE), &mut data);
    data
}

#[test]
fn programs_do_what_the_interpreter_does() {
    let mut random = Random(5);
    let mut reference = Reference { space: space(), monitor: ExclusiveMonitor::new(2), state: CpuState::default() };
    let (ours, monitor) = (space(), ExclusiveMonitor::new(2));
    let mut runtime = JitRuntime::new(16 << 20).expect("this host runs it");
    let (mut finished, mut shared, mut folded, mut fewer) = (0, 0, 0, 0);
    for at in (0..BYTES).step_by(4) {
        // Small numbers of both kinds
        let word = random.next() & 0x807F_FFFF | 0x3F00_0000;
        ours.write(VAddr(CODE + at), word);
        reference.space.write(VAddr(CODE + at), word);
    }
    for case in 0..20_000 {
        let thumb = case % 4 == 3;
        let mut code = [0xEF00_0000_u32; 18];
        if thumb {
            let mut halves = [0xDF00_u16; 36];
            for half in &mut halves[..24] {
                *half = loop {
                    // Up to the loads and stores by the stack pointer, without what goes to the PC or compares it
                    let half = (random.next() % 0xA000) as u16;
                    let to_pc = half & 0x87 == 0x87 || half >> 8 == 0x45 && half >> 3 & 15 == 15;
                    let two_low = half >> 8 == 0x45 && half & 0xC0 == 0;
                    if half >> 8 != 0x47 && !(half >> 10 == 0x11 && (to_pc || two_low)) {
                        break half;
                    }
                };
            }
            code.copy_from_slice(bytemuck::cast_slice(&halves));
        } else {
            for word in &mut code[..16] {
                *word = loop {
                    let word = arm(&mut random);
                    if !is_unpredictable(word) {
                        break word;
                    }
                };
            }
        }
        let mut state = CpuState::default();
        for r in &mut state.ctx.r {
            *r = match random.below(4) {
                0 => random.next(),
                1 => random.next() % 64,
                _ => DATA + 0x400 + random.next() % 0x800,
            };
        }
        state.ctx.fpr.fill_with(|| random.next() & 0x807F_FFFF | 0x3F00_0000);
        state.ctx.r[10] = DATA + 0x200 + random.next() % 64 * 4;
        state.ctx.r[15] = CODE;
        state.ctx.cpsr = random.next() & 0xF80F_0000 | 0x10 | if thumb { THUMB } else { 0 };
        state.ctx.fpscr = random.next() & 0xF2C0_001F;
        for space in [&ours, &reference.space] {
            space.write_block(VAddr(CODE), bytemuck::cast_slice(&code));
        }
        reference.state = state;
        reference.monitor.clear(0);
        let is_done = reference.run();
        // A program that stores into its own code is right only if it says so
        if all_of(&reference.space)[..size_of_val(&code)] != *bytemuck::cast_slice::<_, u8>(&code) {
            reference.space.write_block(VAddr(CODE), &all_of(&ours));
            continue;
        }
        assert!(is_done, "{code:08X?}");

        runtime.clear();
        monitor.clear(0);
        let most_instructions = 1 + random.below(24);
        let start = state;
        let mut translate = |cx: &TranslateContext<'_>, location: Location| {
            let config = Config { most_instructions, alu_interworks: false, ..cx.config.clone() };
            let guest = Program(cx);
            let cx = TranslateContext { config: &config, guest: &guest, ..*cx };
            let mut block = jit_thumb::translate(&cx, location);
            let before = block.insts.len();
            let constants = optimize_for(&cx, &mut block);
            fewer += before.saturating_sub(block.insts.len());
            folded += constants.len();
            shared += block.insts.iter().filter(|inst| inst.op == IrOp::HostAddress).count();
            let mut code = jit_ops::emit(&cx, &block);
            code.constants = constants;
            Translated::Ir(code)
        };
        let mut time = Time(4000);
        let mut cx = RunContext { core: 0, space: &ours, monitor: &monitor, env: &mut time };
        assert_eq!(
            runtime.run(&mut state, &mut cx, &mut translate),
            Halt::Reschedule,
            "{case}: {code:08X?} from {start:X?}"
        );
        // Denormal numbers are noted by the interpreter also where they are not taken for zero, and it keeps bits that
        // mean nothing.
        let mut want = reference.state;
        want.ctx.fpscr &= 0xFFF7_001F;
        state.ctx.fpscr &= !(1 << 7);
        assert_eq!(state, want, "{case}: {code:08X?} from {start:X?}");
        assert!(
            case % 16 != 0 || all_of(&ours) == all_of(&reference.space),
            "{case} or one before it stores something else"
        );
        finished += 1;
    }
    assert!(finished > 19_000, "{finished}");
    println!("{finished} programs, {fewer} operations fewer, {folded} words folded, {shared} addresses shared");
    assert!(fewer > 10_000 && folded > 1000 && shared > 1000);
}
