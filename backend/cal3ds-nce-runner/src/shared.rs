// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/nce_shared.h. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-host`: what the emulator (a 64-bit process) and the runner (a 32-bit process that executes the guest's
//! code on the host's processor as it is) share: one piece of memory, and the rules for it.
//!
//! Both programs compile this file, so it uses nothing but `core`. The layout is that of the C++, version 19: `repr(C)`,
//! fixed widths, no pointers. Every word is atomic because the other side writes it too; a relaxed access is a plain
//! load or store on both.

use core::mem::offset_of;
use core::sync::atomic::{AtomicI32, AtomicU8, AtomicU32, AtomicU64};

/// "NCE1"
pub const MAGIC: u32 = 0x3145_434E;
pub const VERSION: u32 = 19;

/// The descriptors the runner is started with.
pub const FD_CONTROL: i32 = 3;
pub const FD_BACKING: i32 = 4;

/// The guest's address space ends here: everything below belongs to the guest's program in the runner, everything of the
/// runner's own is above, except the stubs below.
pub const GUEST_TOP: u32 = 0x4000_0000;
/// Where the emulator maps (the processes of a 3DS begin at 0x00100000).
pub const GUEST_BOTTOM: u32 = 0x0010_0000;
/// Below that, the runner's stubs for supervisor calls (a branch from the program's code reaches 32 MiB), and the lowest
/// address the runner reserves.
pub const STUB_BASE: u32 = 0x0001_0000;
pub const STUB_END: u32 = GUEST_BOTTOM;
pub const PAGE: u32 = 4096;

pub const MAX_CORES: usize = 4;
pub const MAX_OPS: usize = 1024;
/// Size of the shared memory; [`Control`] is at its start.
pub const CONTROL_SIZE: usize = 0x4_0000;

/// [`Control::runner_state`]
pub mod runner_state {
    pub const STARTING: u32 = 0;
    pub const READY: u32 = 1;
    pub const FAILED: u32 = 2;
}

/// Why a core stopped running the guest's program ([`Handover::stop_reason`]).
pub mod stop {
    pub const NONE: u32 = 0;
    /// A supervisor call; `stop_arg` is its number. The program counter is behind it.
    pub const SVC: u32 = 1;
    /// The emulator asked for it (a signal): the slice is over.
    pub const PREEMPT: u32 = 2;
    /// An access to memory that is not there for the program as it is here (not mapped, kept by the renderer,
    /// read-only): `stop_arg` is the address. The instruction has not run.
    pub const FAULT: u32 = 3;
    /// An instruction the host does not run (undefined here, a breakpoint, ...): `stop_arg` is its word, `stop_arg2` the
    /// signal. Not run.
    pub const UNDEFINED: u32 = 4;
    /// A write to the floating-point status and control register that asks for short vectors, which the host does not
    /// have. (It keeps the fields at zero whatever is written, so the write is caught before it is made:
    /// [`op_flag::FPSCR_WRITE`](super::op_flag::FPSCR_WRITE).) The instruction has not run; `stop_arg` is its word.
    pub const VECTOR_MODE: u32 = 5;
}

/// [`Op::kind`]
pub mod op {
    /// `length` bytes of the backing from `backing_offset` on show at `address`; writable with
    /// [`op_flag::WRITABLE`](super::op_flag::WRITABLE).
    pub const MAP: u32 = 1;
    /// Nothing is at `address` for `length` bytes any more.
    pub const UNMAP: u32 = 2;
    /// The memory at `address` may have changed under code the runner made its own copy of.
    pub const INVALIDATE: u32 = 3;
    /// Nothing is anywhere in the guest's address space any more.
    pub const RESET: u32 = 4;
    /// The runner ends.
    pub const QUIT: u32 = 5;
    /// The instruction word at `address`, where it is the one in `length`, is the one in `backing_offset` in the runner's
    /// own copy of its page from now on: an instruction the host only runs by way of its kernel, and what does the same
    /// there itself. With [`op_flag::FPSCR_WRITE`](super::op_flag::FPSCR_WRITE) the word in `length` is a write of the
    /// floating-point status and control register (`vmsr fpscr, Rt`) and the runner chooses what stands in its place: the
    /// way to a stub of its own that makes the write where it asks for no short vectors, and stops the program in front
    /// of it where it does ([`stop::VECTOR_MODE`](super::stop::VECTOR_MODE)).
    pub const REPLACE: u32 = 6;
}

/// [`Op::flags`]
pub mod op_flag {
    pub const WRITABLE: u32 = 1;
    pub const FPSCR_WRITE: u32 = 2;
}

/// The fields of the floating-point status and control register that ask for short vectors (LEN in bits 16 to 18, STRIDE
/// in bits 20 and 21).
pub const FPSCR_VECTOR_BITS: u32 = 0x0037_0000;

/// A change to the guest's address space.
#[repr(C)]
pub struct Op {
    pub kind: AtomicU32,
    pub address: AtomicU32,
    pub length: AtomicU32,
    pub backing_offset: AtomicU32,
    pub flags: AtomicU32,
}

/// [`Control::features`], what the runner found the host to do.
pub mod feature {
    /// A short vector length that is written reads back as zero.
    pub const FPSCR_LEN_IGNORED: u32 = 1;
    pub const HAS_SECCOMP: u32 = 2;
}

/// How many thread handles the runner may know the ids of ([`Control::thread_handles`]).
pub const THREAD_HANDLES: usize = 8;

pub const EDGE_SLOTS: usize = 8192;
pub const EDGE_PROBES: usize = 16;
/// The first slot to look for a cell in.
pub const fn edge_hash(cell: u32) -> usize {
    (cell.wrapping_mul(0x9E37_79B1) >> 19) as usize
}

/// Accesses to pages the renderer keeps something of. The emulator shows such a page readable only, or not at all while
/// the renderer holds something newer of it than memory has; but most of what a game reads and writes there only shares
/// the page with what the renderer keeps (Xenoblade Chronicles 3D: 54,000 stores a second, six of them into it; Luigi's
/// Mansion: 420,000 loads and stores a second on one page), and each one came to the emulator by a fault.
///
/// The emulator keeps a table in the backing (`guard_offset`, 0 for none): two 64-bit words for each page of main memory
/// (`fcram_pages` pages of the backing from `fcram_page` on) and then of video memory, a bit for each 64-byte cell of the
/// page, the lowest for the first, set in the first word where a store has to be handed over and in the second where a
/// load has to. The runner has a load or store that faulted come through a stub; from then on it looks the cells up
/// itself and, where none is set, makes the access through a second, writable view of the backing. A page that is not
/// mapped is found by its address: main memory shows from its start at `linear_address` and, all of it, at
/// `new_linear_address`, video memory at `vram_address`.
///
/// What the renderer keeps begins and ends anywhere, and a game's own data shares the first and the last cell of it (Fire
/// Emblem Awakening: 27,000 loads a second of the word in front of a framebuffer). For such a cell the emulator has a
/// slot in a second table (`edge_offset`, [`EDGE_SLOTS`] slots, 0 for none): five 64-bit words, the cell's number (64
/// times its page in the first table, plus the cell) plus one, two words of the emulator's own, and the bytes of the cell,
/// a bit each, a store has to be handed over for and those a load has to. A slot is found from [`edge_hash`] of the cell's
/// number on, within [`EDGE_PROBES`] slots, the search ending at a slot whose first word is 0. A cell whose bit is set and
/// that has no slot is the emulator's altogether.
#[repr(C)]
pub struct Watch {
    pub guard_offset: AtomicU32,
    pub guard_pages: AtomicU32,
    pub fcram_page: AtomicU32,
    pub fcram_pages: AtomicU32,
    pub vram_page: AtomicU32,
    pub vram_pages: AtomicU32,
    pub linear_address: AtomicU32,
    pub linear_pages: AtomicU32,
    pub new_linear_address: AtomicU32,
    pub new_linear_pages: AtomicU32,
    pub vram_address: AtomicU32,
    pub edge_offset: AtomicU32,
    pub reserved0: [AtomicU32; 4],

    // The counts are the runner's, for reports.
    /// Loads and stores that come through a stub, and those given back to the processor because they nearly always found
    /// plain memory.
    pub sites: AtomicU32,
    pub sites_dropped: AtomicU32,
    /// Accesses made in the runner: to plain memory, stores and loads beside what the renderer keeps; and accesses handed
    /// over.
    pub plain: AtomicU32,
    pub stores_beside: AtomicU32,
    pub loads_beside: AtomicU32,
    pub handed: AtomicU32,
    pub reserved1: [AtomicU32; 10],
}

/// The hand-over of a run. The guest's cores take turns, so one thread of the runner runs the program of every core: it is
/// never asleep when a core that runs seldom gets its turn. `command` and `status` are counts: the emulator writes the
/// core's registers ([`Core`]), which core it is and what the runner answers calls from, adds one to `command` and wakes
/// the runner's thread, which runs the program from them; when that stops it writes the registers back, says why, sets
/// `status` to the command it served and wakes the emulator. Only one side touches a core's block at a time.
///
/// Laid out by who writes what and when, a cache line (64 bytes) at a time, since every line both sides touch goes from
/// one processor to the other and back, which is most of what a stop costs:
/// - what the emulator writes before a run (the runner reads it all through the run, for the calls it answers itself, and
///   nobody writes it meanwhile);
/// - the clock, which the emulator writes all through a run (the runner reads it once, as the program starts, and for a
///   tick count it answers);
/// - all the runner writes at a stop;
/// - what the runner writes at other times, which the emulator does not look at while it watches a run.
///
/// Neither side reads the host's timer for a run. Some kernels do that read themselves for a program (Qualcomm's for the
/// Snapdragon 865: 120 to 250 ns a read, for 64-bit and 32-bit programs alike, where the processor would take a few), and
/// a wait for an event that follows such a read does not wait, since the return from the kernel counts as one. Time here
/// is counted in rounds of the emulator's watch of a run instead: it watches without resting, a round takes a few
/// nanoseconds, and it writes their count into `clock` as it goes. The runner reads that when the program starts and says
/// so at the stop (`entered_at`); the stop's own time is when the emulator sees it, so the runner does not read the clock
/// a second time. The emulator knows how long its rounds are (it times one run in many).
#[repr(C)]
pub struct Handover {
    /// Futex.
    pub command: AtomicU32,
    /// The core whose program the run `command` is of.
    pub core: AtomicU32,
    /// The command the slice-ending signal is meant for: one that arrives later is dropped.
    pub preempt_command: AtomicU32,
    pub reserved2: AtomicU32,
    /// The clock when the emulator gave the command (the runner counts how long it took until the program ran,
    /// [`Core::resume_wait_sum`]).
    pub command_at: AtomicU64,
    /// Supervisor calls the runner answers itself in this run, without a stop, from:
    /// - the running thread's id, 0 if not to be answered (`GetThreadId` of the current thread);
    /// - whether the handles in [`Control::thread_handles`] are of the process that runs (`GetThreadId` of another handle);
    /// - the guest's tick count when the run starts, ticks per round of the clock and per console cycle (both times
    ///   65536), and the time a stop adds to the run's measure, in rounds of the clock (`GetSystemTick`: never more than
    ///   the emulator counts later).
    pub current_thread_id: AtomicU32,
    pub thread_handles_usable: AtomicU32,
    pub tick_base: AtomicU64,
    pub ticks_per_count_q16: AtomicU32,
    pub ticks_per_cycle_q16: AtomicU32,
    pub stop_overhead_counts: AtomicU32,
    pub reserved3: [AtomicU32; 3],

    /// The time, in rounds of the emulator's watch of all runs so far: it only moves while a program runs.
    pub clock: AtomicU64,
    pub reserved4: [AtomicU32; 14],

    /// Futex.
    pub status: AtomicU32,
    /// Why the run stopped ([`stop`]) and what with.
    pub stop_reason: AtomicU32,
    pub stop_arg: AtomicU32,
    pub stop_arg2: AtomicU32,
    /// Whether the stop came through a stub (1) or a signal (0): what the stop cost the measured program time differs.
    pub stopped_in_stub: AtomicU32,
    /// The floating-point status register at the stop (also with the core's registers).
    pub stop_fpscr: AtomicU32,
    /// The clock when the runner last read it before the program of this run ran.
    pub entered_at: AtomicU64,
    pub runner_waiting: AtomicU32,
    pub reserved0: [AtomicU32; 7],

    /// The runner's thread that runs the programs, for the signal that ends a slice.
    pub thread_id: AtomicU32,
    /// How fast that thread's processor ran when last measured (every 256th wait for a command): steps of a loop that
    /// takes one cycle a step, per tick of the generic timer, times 256. The time a program ran says how much it did only
    /// together with this.
    pub speed_q8: AtomicU32,
    /// What that thread has cost so far, as the kernel counts it: page faults it took, its time in the program and in the
    /// kernel in milliseconds, and how often it was taken off its processor for another thread.
    pub usage_faults: AtomicU32,
    pub usage_user_ms: AtomicU32,
    pub usage_kernel_ms: AtomicU32,
    pub usage_switches: AtomicU32,
    /// How often the thread has waited for an event at rest so far (ten thousand times a second at the most if the waits
    /// wait), how often it then went to sleep, and what one read of the generic timer costs it, in nanoseconds (measured
    /// once at the start).
    pub rests_done: AtomicU32,
    pub sleeps_done: AtomicU32,
    pub counter_read_ns: AtomicU32,
    pub reserved1: [AtomicU32; 7],
}

/// One guest core: its registers while the runner has them, and the runner's counts for it. By cache lines too: the
/// sixteen registers (which go to and fro at each stop), the rest of the registers, what the runner counts for the calls
/// it answers (which the emulator reads at each stop: on a line of its own, so that it only moves when there were such
/// calls), and counts for reports.
#[repr(C)]
pub struct Core {
    pub regs: [AtomicU32; 16],

    pub cpsr: AtomicU32,
    pub fpscr: AtomicU32,
    /// The two thread registers of coprocessor 15 (c13, c0, 3 read-only and c13, c0, 2).
    pub tpidr_uro: AtomicU32,
    pub tpidr_urw: AtomicU32,
    pub vfp: [AtomicU64; 32],
    pub reserved0: [AtomicU32; 12],

    /// Console cycles the calls answered in the runner cost, in all so far (the emulator counts what was added since it
    /// last looked), and how many calls.
    pub answered_cycles: AtomicU32,
    pub answered_calls: AtomicU32,
    pub reserved1: [AtomicU32; 14],

    /// Supervisor calls that came through a stub (no signal), and sites patched to one, so far.
    pub stub_calls: AtomicU32,
    pub sites_patched: AtomicU32,
    /// How long it took from the emulator's command until the program ran, in rounds of the clock (`resume_wait_sum` over
    /// `resumes`).
    pub resumes: AtomicU32,
    pub reserved2: AtomicU32,
    pub resume_wait_sum: AtomicU64,
    pub reserved3: [AtomicU32; 26],
}

/// The start of the shared memory.
#[repr(C)]
pub struct Control {
    pub magic: AtomicU32,
    pub version: AtomicU32,
    /// Futex. See [`runner_state`].
    pub runner_state: AtomicU32,
    pub features: AtomicU32,
    pub num_cores: AtomicU32,
    pub backing_size: AtomicU32,
    /// The runner's process id as it sees it.
    pub runner_pid: AtomicU32,
    /// The host processors the runner's thread for the programs may run on (a bit per processor), 0 for any.
    pub cpu_mask: AtomicU32,
    /// How many instruction words the runner has replaced at the emulator's word ([`op::REPLACE`]).
    pub words_replaced: AtomicU32,
    /// Ticks a second of the host's generic timer, as the runner reads it.
    pub counter_frequency: AtomicU32,
    /// The priority the runner gives its thread for the programs (as `nice` has it).
    pub thread_nice: AtomicI32,
    /// How that thread waits for the next command: watching for it for so many microseconds (most come within a few), then
    /// at rest for so many waits for an event (each ends when the command is written, or after 100 us at the latest), then
    /// asleep in the kernel.
    pub watch_us: AtomicU32,
    pub rest_rounds: AtomicU32,
    /// The emulator is about to wait for so many microseconds itself (`nap_seq` counts the times it said so): the thread,
    /// if it is at rest, sleeps in the kernel for a little less.
    pub nap_seq: AtomicU32,
    pub nap_us: AtomicU32,
    /// How many writes of the floating-point status and control register the runner has put a stub or a trap in place of
    /// ([`op_flag::FPSCR_WRITE`]).
    pub fpscr_sites: AtomicU32,

    pub hand: Handover,

    /// Thread handles of one process and the ids of their threads, as the emulator's kernel answered `GetThreadId` for
    /// them (handle 0: none). The emulator empties them when a handle closes.
    pub thread_handles: [[AtomicU32; 2]; THREAD_HANDLES],

    pub watch: Watch,

    pub cores: [Core; MAX_CORES],

    /// Changes to the guest's address space: the emulator fills `ops`, sets `ops_count`, adds one to `ops_request` and
    /// wakes the runner's main thread, which carries them out in order and sets `ops_done` to the request it served. The
    /// first two are futexes.
    pub ops_request: AtomicU32,
    pub ops_done: AtomicU32,
    pub ops_count: AtomicU32,
    pub ops_failed: AtomicU32,
    pub ops: [Op; MAX_OPS],

    /// Why the runner gave up, if it did.
    pub message: [AtomicU8; 256],
}

/// The runner's assembly keeps these offsets too.
pub const CORE_SIZE: usize = 576;
pub const CORE_REGS: usize = 0;
pub const CORE_CPSR: usize = 64;
pub const CORE_FPSCR: usize = 68;
pub const CORE_TPIDR_URW: usize = 76;
pub const CORE_VFP: usize = 80;

// The numbers are what clang says of `nce_shared.h`, the same for armv7a and aarch64.
const _: () = {
    assert!(size_of::<Core>() == CORE_SIZE);
    assert!(offset_of!(Core, regs) == CORE_REGS);
    assert!(offset_of!(Core, cpsr) == CORE_CPSR);
    assert!(offset_of!(Core, fpscr) == CORE_FPSCR);
    assert!(offset_of!(Core, tpidr_urw) == CORE_TPIDR_URW);
    assert!(offset_of!(Core, vfp) == CORE_VFP);
    assert!(offset_of!(Core, answered_cycles) == 384);
    assert!(offset_of!(Core, stub_calls) == 448);
    assert!(offset_of!(Core, resume_wait_sum) == 464);

    assert!(size_of::<Handover>() == 256);
    assert!(offset_of!(Handover, command_at) == 16);
    assert!(offset_of!(Handover, tick_base) == 32);
    assert!(offset_of!(Handover, stop_overhead_counts) == 48);
    assert!(offset_of!(Handover, clock) == 64);
    assert!(offset_of!(Handover, status) == 128);
    assert!(offset_of!(Handover, stop_fpscr) == 148);
    assert!(offset_of!(Handover, entered_at) == 152);
    assert!(offset_of!(Handover, runner_waiting) == 160);
    assert!(offset_of!(Handover, thread_id) == 192);
    assert!(offset_of!(Handover, counter_read_ns) == 224);

    assert!(size_of::<Watch>() == 128);
    assert!(offset_of!(Watch, edge_offset) == 44);
    assert!(offset_of!(Watch, sites) == 64);
    assert!(offset_of!(Watch, handed) == 84);
    assert!(size_of::<Op>() == 20);

    assert!(offset_of!(Control, watch_us) == 44);
    assert!(offset_of!(Control, fpscr_sites) == 60);
    assert!(offset_of!(Control, hand) == 64);
    assert!(offset_of!(Control, thread_handles) == 320);
    assert!(offset_of!(Control, watch) == 384);
    assert!(offset_of!(Control, cores) == 512);
    assert!(offset_of!(Control, ops_request) == 2816);
    assert!(offset_of!(Control, ops) == 2832);
    assert!(offset_of!(Control, message) == 23312);
    assert!(size_of::<Control>() == 23568);
    assert!(size_of::<Control>() <= CONTROL_SIZE);
};
