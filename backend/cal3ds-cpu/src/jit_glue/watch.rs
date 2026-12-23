// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-glue-ahead`: says where in the program a watched write came from, in profiling builds.
//!
//! `SetDebugWatch` and `TakeDebugWatchHit` of the C++. Who watches the pages ([`AddressSpace::set_watchpoint`]) also has the
//! handler of their accesses, and passes on what is written into the stretch it is asked about.
//!
//! The C++ stops the program from the write, which is seen where the code looks at its time next. Here nobody but the
//! program has a hand on that, so as long as something is watched it is given no more than one tick at a time: it comes
//! out at each of the same places. That makes loops slow, but counts the same time.

use super::Areas;
use crate::interface::KernelFacts;
use crate::{CpuEnv, RunContext};
use cal3ds_api::{CpuState, Halt, SvcExit, VAddr};
use cal3ds_mem::{AddressSpace, PageTable};
use std::fmt::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

/// The page table with the stretch, by address. 0: none.
static WATCHED: AtomicUsize = AtomicUsize::new(0);
/// The last write into it that was not looked at yet: address, and in the upper half the length. 0: none.
static HIT: AtomicU64 = AtomicU64::new(0);

/// Something in this address space is watched from now on, or nothing any more. There is one such request at a time, and
/// it is taken back before the address space goes.
pub fn set_debug_watch(space: Option<&AddressSpace>) {
    WATCHED.store(space.map_or(0, address_of), Relaxed);
    HIT.store(0, Relaxed);
}
/// The program has written so many bytes into the stretch that is watched.
pub fn note_watched_write(addr: VAddr, len: u32) {
    HIT.store(u64::from(len) << 32 | u64::from(addr.0), Relaxed);
}

fn address_of(space: &AddressSpace) -> usize {
    let table: *const PageTable = Arc::as_ptr(&space.table);
    table as usize
}
pub fn is_on(space: &AddressSpace) -> bool {
    WATCHED.load(Relaxed) == address_of(space)
}

/// Runs a program of which something is watched for the rest of its slice. `run` is a run of the recompiler.
pub fn run(
    state: &mut CpuState,
    cx: &mut RunContext<'_>,
    code: [&Areas; 2],
    mut run: impl FnMut(&mut CpuState, &mut RunContext<'_>) -> Halt,
) -> Halt {
    loop {
        let mut env = Shortly(&mut *cx.env);
        let halt = run(state, &mut RunContext { core: cx.core, space: cx.space, monitor: cx.monitor, env: &mut env });
        report(state, cx.space, code);
        if halt != Halt::SliceEnd || cx.env.ticks_left() == 0 {
            return halt;
        }
    }
}

/// Has the program come back wherever it looks at its time.
struct Shortly<'a>(&'a mut dyn CpuEnv);

impl CpuEnv for Shortly<'_> {
    fn svc(&mut self, state: &mut CpuState, number: u32) -> SvcExit {
        self.0.svc(state, number)
    }
    fn ticks_left(&self) -> u64 {
        self.0.ticks_left().min(1)
    }
    fn add_ticks(&mut self, ticks: u64) {
        self.0.add_ticks(ticks);
    }
    fn breakpoint(&self, pc: VAddr) -> bool {
        self.0.breakpoint(pc)
    }
    fn debugging(&self) -> bool {
        self.0.debugging()
    }
    fn kernel_facts(&self) -> Option<KernelFacts> {
        self.0.kernel_facts()
    }
}

/// If there was a write, logs it with the registers, which are the program's near the store.
pub fn report(state: &CpuState, space: &AddressSpace, code: [&Areas; 2]) {
    let hit = HIT.swap(0, Relaxed);
    if hit == 0 {
        return;
    }
    let line = line(state, space, code, VAddr(hit as u32), (hit >> 32) as usize);
    log::info!("{line}");
    #[cfg(test)]
    LINES.lock().push(line);
}
#[cfg(test)]
pub static LINES: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());

pub(super) fn line(state: &CpuState, space: &AddressSpace, code: [&Areas; 2], address: VAddr, len: usize) -> String {
    // It is still what was written: a later write there would have been noted itself.
    let mut value = [0; 4];
    for (n, byte) in value.iter_mut().enumerate().take(len) {
        *byte = space.read(address.offset(n as u32));
    }
    let r = &state.ctx.r;
    let mut line = format!(
        "Watched write {:08X} = {:08X}: stopped at pc {:08X} lr {:08X} sp {:08X} r0 {:08X} r1 {:08X} r2 {:08X} r3 {:08X} \
         r4 {:08X} r5 {:08X}; calls on the stack:",
        address.0,
        u32::from_le_bytes(value),
        r[15],
        r[14],
        r[13],
        r[0],
        r[1],
        r[2],
        r[3],
        r[4],
        r[5],
    );
    for call in calls_on_stack(space, r[13], code) {
        let _ = write!(line, " {call:08X}");
    }
    line
}

/// Return addresses: words in the code whose instruction before is a call.
fn calls_on_stack(space: &AddressSpace, sp: u32, code: [&Areas; 2]) -> impl Iterator<Item = u32> {
    let is_code = move |addr: u32| code.iter().any(|areas| areas.of_word(addr).is_some());
    (0..160)
        .map(move |n| VAddr(sp.wrapping_add(4 * n)))
        .take_while(|at| space.is_mapped(*at, 4))
        .map(|at| space.read::<u32>(at))
        .filter(move |&word| {
            word & 3 == 0 && word >= 4 && is_code(word) && is_code(word - 4) && is_call(space.read(VAddr(word - 4)))
        })
        .take(14)
}

/// `bl`, `blx` of an address and `blx` of a register, in ARM.
fn is_call(word: u32) -> bool {
    word & 0x0F00_0000 == 0x0B00_0000 || word & 0xFE00_0000 == 0xFA00_0000 || word & 0x0FFF_FFF0 == 0x012F_FF30
}
