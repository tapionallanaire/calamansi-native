// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-interface-state`: CPU core trait, thread context, save state, exclusive monitor, CP15 coprocessor and ARM11 tick table.

pub mod exception;
pub mod ticks;

pub use ticks::{ticks_of_arm, ticks_of_thumb};

use bytemuck::Pod;
use cal3ds_api::{CpuState, Halt, StateError, StateReader, StateWriter, SvcExit, VAddr};
use cal3ds_mem::AddressSpace;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// What a core asks of the emulator while it runs.
pub trait CpuEnv {
    fn svc(&mut self, state: &mut CpuState, number: u32) -> SvcExit;
    /// Instructions this core may still run in the slice (`GetInstructionTicksLeft`).
    fn ticks_left(&self) -> u64;
    /// Reports instructions that ran. SVCs and register reads see the time, so report before each.
    fn add_ticks(&mut self, ticks: u64);
    /// Whether the debugger wants a stop at this instruction. The cores ask once per block unless
    /// `debugging` is on.
    fn breakpoint(&self, _pc: VAddr) -> bool {
        false
    }
    fn debugging(&self) -> bool {
        false
    }
    /// For native execution, whose runner then answers some supervisor calls itself. `None`: they all go to
    /// [`Self::svc`], which is slower.
    fn kernel_facts(&self) -> Option<KernelFacts> {
        None
    }
}

/// What the kernel knows of the core that runs.
#[derive(Clone, Copy, Debug)]
pub struct KernelFacts {
    pub ticks: u64,
    /// Console cycles for a tick that a core reports: a third where a title has asked for the clock of the New 3DS.
    pub clock_scale: f64,
    /// 0 for none.
    pub thread_id: u32,
    /// Of the handles of the process that runs: a number that changes when one of them closes.
    pub handle_epoch: Option<u64>,
}

/// What a run needs besides the registers.
pub struct RunContext<'a> {
    pub core: usize,
    pub space: &'a AddressSpace,
    pub monitor: &'a ExclusiveMonitor,
    pub env: &'a mut dyn CpuEnv,
}

/// Executes guest code. It keeps no guest state between calls: registers are in [`CpuState`], so the
/// kernel can switch threads and the user can switch cores at any slice.
pub trait CpuCore: Send {
    fn run(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt;
    /// One instruction.
    fn step(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt;
    fn invalidate_code(&mut self, addr: VAddr, len: u32);
    fn clear_code(&mut self);
    /// Another process runs from now on. Cores that keep code per process look it up here.
    fn switch_process(&mut self, _process_id: u32, _space: &AddressSpace) {}
    /// Code pages were loaded for the first time: a JIT may translate them ahead on its workers. `read_only`: the
    /// process cannot write there, so that what is loaded from there is known. `executable`: not constants only.
    fn code_loaded(&mut self, _space: &AddressSpace, _addr: VAddr, _len: u32, _read_only: bool, _executable: bool) {}
    /// Run-Ahead was switched on or off while a game runs. It protects pages of the address space, so code that goes
    /// around them must be translated again. `true` if code was dropped, and the next frame is a slow one.
    fn set_run_ahead(&mut self, _on: bool) -> bool {
        false
    }
    /// Whether `run` stops at the very instruction that hit a watchpoint or an unmapped page. If not, the debugger
    /// warns that the place it shows is not exact.
    fn exact_breaks(&self) -> bool {
        false
    }
    /// Whether the game runs on the processor of the host, in a process of its own. Its memory cannot be taken back.
    fn is_native(&self) -> bool {
        false
    }
    /// For profiling: a line for each block of translated code, with the number of this core, the address and size of
    /// the block's host code, and its location (the guest address in the low 32 bits), all in hexadecimal. Code that was
    /// invalidated is still listed until all of it is cleared.
    fn dump_block_locations(&self, _core: usize, _out: &mut dyn io::Write) -> io::Result<()> {
        Ok(())
    }
    /// For profiling: the host code of each block, with what `dump_block_locations` says of it and, where that is
    /// known, where the code of each guest instruction begins.
    fn dump_translated_code(&self, _core: usize, _out: &mut dyn io::Write) -> io::Result<()> {
        Ok(())
    }
}

/// Raise it when a field is appended to [`CpuState`], and fill the field for older states.
const CORE_STATE_VERSION: u16 = 1;

/// The registers of one core, for save states and Run-Ahead. Page table and timer belong to the kernel and the timing.
/// After loading, the caller clears the monitor, and after a save state also the code of all cores.
pub fn save_core(state: &CpuState, w: &mut StateWriter<'_>) {
    w.section(*b"CORE", CORE_STATE_VERSION, |w| w.pod(state));
}

/// Leaves `state` as it was if the data is bad.
pub fn load_core(state: &mut CpuState, r: &mut StateReader<'_>) -> Result<(), StateError> {
    *state = r.section(*b"CORE", |r, version| match version {
        CORE_STATE_VERSION => r.pod(),
        found => Err(StateError::Version { found, want: CORE_STATE_VERSION }),
    })?;
    Ok(())
}

/// `ldrex` and `strex` across cores. There is one for all of them, because a store of one core takes the
/// reservation of another; that is why it is not in [`CpuState`]. The backend clears a core's entry when
/// the core switches threads.
///
/// All cores run on the emulation thread, one after the other, so the monitor needs no lock. A game that spins on a lock
/// (the opening video of Monster Hunter 4 does, for the whole of every frame) spent a third of the thread's time taking
/// it. The atomics only make the monitor `Sync`.
///
/// The JIT inlines the fast path, so `reservations` has a fixed layout: address, then value, 8 bytes each.
pub struct ExclusiveMonitor {
    pub(crate) reservations: Box<[Reservation]>,
}

#[derive(Debug)]
#[repr(C)]
pub(crate) struct Reservation {
    /// The exact address, or [`Reservation::NONE`], which no guest address equals.
    pub address: AtomicU64,
    /// What the load returned, in the low bytes. A narrow load leaves the bytes above as they were.
    pub value: AtomicU64,
}

impl Reservation {
    pub const NONE: u64 = u64::MAX;
}

impl ExclusiveMonitor {
    pub fn new(cores: usize) -> Self {
        let none = || Reservation { address: AtomicU64::new(Reservation::NONE), value: AtomicU64::new(0) };
        Self { reservations: std::iter::repeat_with(none).take(cores).collect() }
    }
    /// The value is what `load` returns; it is kept to compare at the store. `T` is an integer of up to 8 bytes.
    pub fn load<T: Pod>(&self, core: usize, space: &AddressSpace, addr: VAddr) -> T {
        self.reserve(core, addr.0, || space.read(addr))
    }
    /// `true` if stored.
    pub fn store<T: Pod + Eq>(&self, core: usize, space: &AddressSpace, addr: VAddr, value: T) -> bool {
        self.store_with(core, addr.0, |expected| space.write_exclusive(addr, value, expected))
    }
    pub fn clear(&self, core: usize) {
        self.reservations[core].address.store(Reservation::NONE, Relaxed);
    }
    /// For all cores: a state was loaded.
    pub fn clear_all(&self) {
        (0..self.reservations.len()).for_each(|core| self.clear(core));
    }

    pub(crate) fn reserve<T: Pod>(&self, core: usize, addr: u32, read: impl FnOnce() -> T) -> T {
        const { assert!(size_of::<T>() <= 8) };
        let reservation = &self.reservations[core];
        reservation.address.store(addr.into(), Relaxed);
        let value = read();
        let mut bytes = reservation.value.load(Relaxed).to_le_bytes();
        bytes[..size_of::<T>()].copy_from_slice(bytemuck::bytes_of(&value));
        reservation.value.store(u64::from_le_bytes(bytes), Relaxed);
        value
    }

    /// `write` gets the value to compare with. A store takes every reservation of its address, whether or not the
    /// comparison succeeds, but only if the core had one itself.
    pub(crate) fn store_with<T: Pod>(&self, core: usize, addr: u32, write: impl FnOnce(T) -> bool) -> bool {
        const { assert!(size_of::<T>() <= 8) };
        let addr = u64::from(addr);
        if self.reservations[core].address.load(Relaxed) != addr {
            return false;
        }
        for reservation in self.reservations.iter().filter(|r| r.address.load(Relaxed) == addr) {
            reservation.address.store(Reservation::NONE, Relaxed);
        }
        let bytes = self.reservations[core].value.load(Relaxed).to_le_bytes();
        write(bytemuck::pod_read_unaligned(&bytes[..size_of::<T>()]))
    }
}

/// `mrc p15` from user mode: the two thread registers. `None` is an undefined instruction, and so are the other
/// coprocessor instructions (`mrc2`, `mrrc`, `cdp`, `ldc`). The ARM11 has no counter that user mode can read.
pub fn cp15_read(state: &CpuState, op1: u32, crn: u32, crm: u32, op2: u32) -> Option<u32> {
    match (crn, op1, crm, op2) {
        (13, 0, 0, 2) => Some(state.uprw),
        (13, 0, 0, 3) => Some(state.tls),
        _ => None,
    }
}

/// `mcr p15` from user mode. `false` if the register is not writable there.
pub fn cp15_write(state: &mut CpuState, op1: u32, crn: u32, crm: u32, op2: u32, value: u32) -> bool {
    match (crn, op1, crm, op2) {
        // Flush of the prefetch buffer, data synchronisation and data memory barrier: cores run in turns, so there is
        // nothing to order, and the value means nothing.
        (7, 0, 5, 4) | (7, 0, 10, 4 | 5) => {}
        (13, 0, 0, 2) => state.uprw = value,
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::StateMode;
    use std::cell::Cell;

    /// One word of memory with the compare-and-swap of `AddressSpace::write_exclusive`.
    fn swap(memory: &Cell<u32>, new: u32) -> impl FnOnce(u32) -> bool {
        move |expected| {
            let same = memory.get() == expected;
            if same {
                memory.set(new);
            }
            same
        }
    }

    #[test]
    fn a_reservation_serves_one_store() {
        let (monitor, memory) = (ExclusiveMonitor::new(4), Cell::new(5));
        assert!(!monitor.store_with(0, 0x100, swap(&memory, 6)), "without a load");
        assert_eq!(monitor.reserve(0, 0x100, || memory.get()), 5);
        assert!(monitor.store_with(0, 0x100, swap(&memory, 6)));
        assert!(!monitor.store_with(0, 0x100, swap(&memory, 7)), "used up");
        assert_eq!(memory.get(), 6);
    }

    #[test]
    fn a_store_takes_the_reservations_of_other_cores() {
        let (monitor, memory) = (ExclusiveMonitor::new(4), Cell::new(5));
        for core in 0..2 {
            monitor.reserve(core, 0x100, || memory.get());
        }
        monitor.reserve(2, 0x104, || 9u32);
        // It writes the same value, so only the monitor can make the other one fail.
        assert!(monitor.store_with(1, 0x100, swap(&memory, 5)));
        assert!(!monitor.store_with(0, 0x100, swap(&memory, 6)));
        assert!(monitor.store_with(2, 0x104, |expected: u32| expected == 9), "another address");
    }

    #[test]
    fn a_store_elsewhere_fails_and_keeps_the_reservation() {
        let (monitor, memory) = (ExclusiveMonitor::new(2), Cell::new(5));
        monitor.reserve(0, 0x100, || memory.get());
        assert!(!monitor.store_with(0, 0x104, |_: u32| panic!("not reserved")));
        assert!(monitor.store_with(0, 0x100, swap(&memory, 6)));
    }

    #[test]
    fn a_plain_write_and_a_thread_switch_break_it() {
        let (monitor, memory) = (ExclusiveMonitor::new(2), Cell::new(5));
        monitor.reserve(0, 0x100, || memory.get());
        memory.set(8);
        assert!(!monitor.store_with(0, 0x100, swap(&memory, 6)));
        memory.set(5);
        assert!(!monitor.store_with(0, 0x100, swap(&memory, 6)), "the failed store used it up");

        monitor.reserve(0, 0x100, || memory.get());
        monitor.reserve(1, 0x200, || memory.get());
        monitor.clear(0);
        assert!(!monitor.store_with(0, 0x100, swap(&memory, 6)));
        monitor.clear_all();
        assert!(!monitor.store_with(1, 0x200, swap(&memory, 6)));
    }

    #[test]
    fn guest_memory_behind_the_monitor_and_the_crash_report() {
        use cal3ds_api::{PAddr, regions::*};
        let memory = cal3ds_mem::GuestMemory::new(true).unwrap();
        let space = memory.space(&cal3ds_mem::PageTable::new());
        let at = VAddr(HEAP_VADDR);
        space.map(at, PAGE_SIZE, PAddr(FCRAM_PADDR));

        let monitor = ExclusiveMonitor::new(2);
        space.write(at, 5u32);
        assert_eq!(monitor.load::<u32>(0, &space, at), 5);
        assert!(monitor.store(0, &space, at, 6u32));
        assert!(!monitor.store(0, &space, at, 7u32));
        assert_eq!(monitor.load::<u32>(1, &space, at), 6);
        space.write(at, 8u32);
        assert!(!monitor.store(1, &space, at, 7u32), "written in between");
        assert_eq!(space.read::<u32>(at), 8);

        // Half of the dumped stack is mapped.
        let mut state = CpuState::default();
        state.ctx.r[13] = HEAP_VADDR + PAGE_SIZE - 128;
        let report =
            exception::ExceptionHandler::default().raise(exception::ExceptionType::Break, None, &state, &space);
        let exception::Raised::Stop(report) = report else { panic!("{report:?}") };
        assert_eq!(report.matches("00 00 00 00").count(), 32);
        assert_eq!(report.matches("?? ?? ?? ??").count(), 32);
    }

    #[test]
    fn values_of_each_size_come_back() {
        fn check<T: Pod + Eq>(monitor: &ExclusiveMonitor, addr: u32, value: T) {
            assert!(monitor.reserve(0, addr, || value) == value);
            assert!(monitor.store_with(0, addr, |expected: T| expected == value));
        }
        let monitor = ExclusiveMonitor::new(1);
        check(&monitor, 0, 0x1122_3344_5566_7788u64);
        check(&monitor, 2, 0xAABBu16);
        check(&monitor, 4, 0xCCDD_EEFFu32);
        // The last address is a guest address too, not the mark for "none".
        assert!(!monitor.store_with(0, u32::MAX, |_: u8| true));
        check(&monitor, u32::MAX, 0xFFu8);
    }

    #[test]
    fn user_mode_reaches_only_its_cp15_registers() {
        let mut state = CpuState { tls: 0x1FF8_2000, uprw: 1, ..CpuState::default() };
        let (mut readable, mut writable) = (vec![], vec![]);
        for crn in 0..16 {
            for op1 in 0..8 {
                for crm in 0..16 {
                    for op2 in 0..8 {
                        if let Some(value) = cp15_read(&state, op1, crn, crm, op2) {
                            readable.push((op1, crn, crm, op2, value));
                        }
                        if cp15_write(&mut state.clone(), op1, crn, crm, op2, 0) {
                            writable.push((op1, crn, crm, op2));
                        }
                    }
                }
            }
        }
        assert_eq!(readable, [(0, 13, 0, 2, 1), (0, 13, 0, 3, 0x1FF8_2000)]);
        assert_eq!(writable, [(0, 7, 5, 4), (0, 7, 10, 4), (0, 7, 10, 5), (0, 13, 0, 2)]);

        let before = state;
        assert!(cp15_write(&mut state, 0, 7, 10, 5, 0xDEAD));
        assert_eq!(state, before);
        assert!(cp15_write(&mut state, 0, 13, 0, 2, 0xBEEF));
        assert_eq!(state, CpuState { uprw: 0xBEEF, ..before });
    }

    #[test]
    fn a_core_survives_a_state() {
        let mut state = CpuState::default();
        for (i, word) in bytemuck::cast_slice_mut::<_, u32>(std::slice::from_mut(&mut state)).iter_mut().enumerate() {
            *word = 0x0101_0101 * (i as u32 + 1);
        }
        for mode in [StateMode::SaveState, StateMode::RunAhead] {
            let mut data = Vec::new();
            let mut w = StateWriter::new(&mut data, mode);
            save_core(&state, &mut w);
            save_core(&CpuState::default(), &mut w);

            let mut r = StateReader::new(&data, mode);
            let mut loaded = CpuState::default();
            assert_eq!(load_core(&mut loaded, &mut r), Ok(()));
            assert_eq!(loaded, state);
            assert_eq!(load_core(&mut loaded, &mut r), Ok(()));
            assert_eq!(loaded, CpuState::default());

            loaded = state;
            assert_eq!(load_core(&mut loaded, &mut StateReader::new(&data[..100], mode)), Err(StateError::Truncated));
            data[4] = 9;
            let version = Err(StateError::Version { found: 9, want: CORE_STATE_VERSION });
            assert_eq!(load_core(&mut loaded, &mut StateReader::new(&data, mode)), version);
            assert_eq!(loaded, state);
        }
    }
}
