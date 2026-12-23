// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-nce-host`: tests of the parts that need guest memory. Those with a runner are in [`running`], against
//! [`fake_runner`], and run on Android's C library only.

#[cfg(target_os = "android")]
mod fake_runner;
#[cfg(target_os = "android")]
mod running;

use super::access::emulate_access;
use super::patch::{Patch, find_patches};
use crate::ref_exec::RefInterpreter;
use crate::{CpuCore, CpuEnv, ExclusiveMonitor, RunContext};
use cal3ds_api::regions::*;
use cal3ds_api::{CpuState, Halt, PAddr, SvcExit, VAddr};
use cal3ds_mem::{AddressSpace, GuestMemory, PageTable};

const CODE: u32 = PROCESS_IMAGE_VADDR;
const DATA: u32 = LINEAR_HEAP_VADDR;

/// Code in the second MiB of main memory, and `pages` pages of data at its start.
fn space(memory: &std::sync::Arc<GuestMemory>, code: &[u32], pages: u32) -> AddressSpace {
    let table = PageTable::new();
    memory.register_table(&table);
    let space = memory.space(&table);
    space.map(VAddr(CODE), 4 * PAGE_SIZE, PAddr(FCRAM_PADDR + 0x10_0000));
    space.map(VAddr(DATA), pages * PAGE_SIZE, PAddr(FCRAM_PADDR));
    space.write_block(VAddr(CODE), bytemuck::cast_slice(code));
    space
}

#[derive(Default)]
struct Env {
    left: u64,
    used: u64,
    calls: Vec<u32>,
    /// The call after which another thread runs.
    stop_at: Option<u32>,
    debugging: bool,
}

impl CpuEnv for Env {
    fn svc(&mut self, state: &mut CpuState, number: u32) -> SvcExit {
        self.calls.push(number);
        state.ctx.r[0] = 0;
        state.ctx.r[1] = state.ctx.r[1].wrapping_add(number);
        if self.stop_at == Some(number) { SvcExit::Stop } else { SvcExit::Continue }
    }
    fn ticks_left(&self) -> u64 {
        self.left.saturating_sub(self.used)
    }
    fn add_ticks(&mut self, ticks: u64) {
        self.used += ticks;
    }
    fn debugging(&self) -> bool {
        self.debugging
    }
}

/// xorshift
struct Rng(u32);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
    fn below(&mut self, end: u32) -> u32 {
        self.next() % end
    }
}

/// Every access that is made here has to come out like in the reference interpreter.
#[test]
fn accesses_like_the_reference_interpreter() {
    const PAGES: u32 = 4;
    let memory = GuestMemory::new(true).unwrap();
    let space = space(&memory, &[], PAGES);
    let monitor = ExclusiveMonitor::new(1);
    let mut rng = Rng(0x1234_5678);
    let mut made = [0; 8];
    let mut before = vec![0u8; (PAGES * PAGE_SIZE) as usize];
    before.as_chunks_mut::<4>().0.iter_mut().for_each(|word| *word = rng.next().to_le_bytes());
    let mut after = [before.clone(), before.clone()];
    for _ in 0..60_000 {
        let class = [0, 2, 3, 4, 6][rng.below(5) as usize];
        let mut word = 0xE << 28 | class << 25 | rng.next() & 0x01FF_FFFF;
        match class {
            0 => word |= 0x90,
            3 => word &= !0x10,
            // The console has 16 doubles, and there are transfers of core registers in between.
            6 => {
                word = word & !0xF00 | 0xA00 | rng.below(2) << 8;
                if word & 0x100 != 0 {
                    word &= !(1 << 22);
                }
                // Not past the last register, which the interpreter wraps.
                word = word & !0xFF | rng.below(17);
            }
            _ => {}
        }
        let mut state = CpuState::default();
        // Addresses in the middle, and small numbers.
        for (n, r) in state.ctx.r.iter_mut().enumerate() {
            *r = if n % 3 == 2 { rng.below(0x400) } else { DATA + 0x1800 + (rng.below(0x1000) & !3) };
        }
        state.ctx.fpr.iter_mut().for_each(|single| *single = rng.next());
        state.ctx.cpsr = 0x10 | rng.next() & 0xF000_0000;
        state.ctx.r[15] = CODE + 0x10;
        space.write(VAddr(CODE + 0x10), word);

        let mut mine = state;
        space.write_block(VAddr(DATA), &before);
        let Some(is_load) = emulate_access(&mut mine, &space, DATA) else {
            assert_eq!(mine, state, "{word:08X} changed something");
            space.read_block(VAddr(DATA), &mut after[0]);
            assert!(after[0] == before, "{word:08X} changed memory");
            continue;
        };
        space.read_block(VAddr(DATA), &mut after[0]);

        let mut theirs = state;
        space.write_block(VAddr(DATA), &before);
        // The store may have gone there.
        space.write(VAddr(CODE + 0x10), word);
        let mut env = Env { left: 1, ..Env::default() };
        let mut cx = RunContext { core: 0, space: &space, monitor: &monitor, env: &mut env };
        // Another one each time, so that it does not keep the instruction.
        assert_eq!(RefInterpreter::new().step(&mut theirs, &mut cx), Halt::SliceEnd, "{word:08X}");
        space.read_block(VAddr(DATA), &mut after[1]);
        assert_eq!(mine, theirs, "{word:08X} from {state:X?}");
        assert!(after[0] == after[1], "{word:08X} stores something else");
        // LDRD has the load bit clear.
        assert_eq!(is_load, word >> 20 & 1 != 0);
        made[class as usize] += 1;
    }
    assert!([0, 2, 3, 4, 6].iter().all(|class| made[*class] > 1000), "{made:?}");
}

#[test]
fn accesses_left_to_the_jit() {
    let memory = GuestMemory::new(true).unwrap();
    let space = space(&memory, &[], 1);
    let run = |word: u32, thumb: bool, fault: u32| {
        space.write(VAddr(CODE), word);
        let mut state = CpuState::default();
        state.ctx.r = [DATA + 0x100; 16];
        state.ctx.r[15] = CODE;
        state.ctx.cpsr = if thumb { 0x30 } else { 0x10 };
        emulate_access(&mut state, &space, fault).map(|_| state)
    };
    assert!(run(0xE591_0000, false, DATA + 0x100).is_some(), "ldr r0, [r1]");
    for (word, what) in [
        (0xE191_0F9F, "ldrex r0, [r1]"),
        (0xE181_2F90, "strex r2, r0, [r1]"),
        (0xE101_0090, "swp r0, r0, [r1]"),
        (0xE4B1_0004, "ldrt r0, [r1], #4"),
        (0xE591_F000, "ldr pc, [r1]"),
        (0xE5B1_1004, "ldr r1, [r1, #4]!"),
        (0xE8D1_0001, "ldm r1, {r0}^"),
        (0xE891_8001, "ldm r1, {r0, pc}"),
        (0xE8B1_0003, "ldm r1!, {r0, r1}"),
        (0xE1C1_E0D0, "ldrd lr, [r1]"),
        (0xE651_0F92, "a media instruction"),
        (0xF5D1_F000, "pld [r1]"),
        (0xEF00_0001, "svc 1"),
        (0xEE07_0FBA, "mcr p15"),
    ] {
        assert!(run(word, false, DATA + 0x100).is_none(), "{what}");
    }
    assert!(run(0xE591_0000, true, DATA + 0x100).is_none(), "Thumb");
    assert!(run(0xE591_0000, false, CODE + 2).is_none(), "the instruction itself could not be read");

    // The upper 16 doubles are the host's only, but the runner may have them: vldr d17, [r1].
    space.write(VAddr(DATA + 0x100), 0x1122_3344_5566_7788u64);
    let state = run(0xEDD1_1B00, false, DATA + 0x100).unwrap();
    assert_eq!((state.ctx.fpr[34], state.ctx.fpr[35]), (0x5566_7788, 0x1122_3344));
}

#[test]
fn instructions_that_must_not_run() {
    const DMB: u32 = 0xEE07_0FBA;
    const DSB: u32 = 0xEE07_3F9A;
    const ISB: u32 = 0xEE07_CF95;
    const VMSR: u32 = 0xEEE1_0A10;
    let nop = 0xE320_F000;
    let mut code = vec![nop; 0xC00];
    code[1] = DMB;
    code[2] = DSB;
    code[3] = ISB;
    code[4] = VMSR;
    code[5] = 0x1EE1_2A10; // vmsrne fpscr, r2
    code[6] = 0xFEE1_0A10; // no condition
    code[7] = 0xEE07_DFBA; // from sp
    code[8] = 0x0E07_0FBA; // dmbeq, which stays with the kernel
    code[9] = 0xEEE1_FA10; // from pc
    // Constants: ldr r0, [pc, #0xFFC], from 0x100 to 0x1104.
    code[0x100 / 4] = 0xE59F_0FFC;
    code[0x1104 / 4] = DMB;
    // ldr r0, [pc, #-0x10], back to 0x1200.
    code[0x1208 / 4] = 0xE51F_0010;
    code[0x1200 / 4] = VMSR;
    // vldr d0, [pc, #8]: both words of 0x1310, and not the one behind.
    code[0x1300 / 4] = 0xED9F_0B02;
    code[0x1310 / 4] = DMB;
    code[0x1314 / 4] = DMB;
    code[0x1318 / 4] = DMB;
    // ldrd r0, [pc, #4] at 0x1400.
    code[0x1400 / 4] = 0xE1CF_00D4;
    code[0x1410 / 4] = DSB;
    // Thumb: ldr r0, [pc, #4] at 0x1502 loads from 0x1508.
    code[0x1500 / 4] = 0x4801_BF00;
    code[0x1508 / 4] = VMSR;
    // The last word of the area, whose neighbours are not mapped.
    code[0xBFF] = ISB;

    let memory = GuestMemory::new(true).unwrap();
    let space = space(&memory, &code, 1);
    space.unmap(VAddr(CODE + 3 * PAGE_SIZE), PAGE_SIZE);
    let mut found = Vec::new();
    find_patches(&space, CODE + 4..CODE + 8 * PAGE_SIZE, |address, word, patch| {
        assert_eq!(space.read::<u32>(VAddr(address)), word);
        found.push((address - CODE, patch));
    });
    let barrier = |last: u32| Patch::Replace(0xF57F_F000 | last);
    assert_eq!(
        found,
        [
            (4, barrier(0x5F)),
            (8, barrier(0x4F)),
            (12, barrier(0x6F)),
            (16, Patch::CatchFpscrWrite),
            (20, Patch::CatchFpscrWrite),
            (0x1318, barrier(0x5F)),
            (0x2FFC, barrier(0x6F)),
        ]
    );
}
