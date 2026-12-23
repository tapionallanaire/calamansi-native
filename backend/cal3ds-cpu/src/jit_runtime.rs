// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-runtime`: arm64 JIT runtime: code memory, dispatcher, entry tables, invalidation, fault handling, watchdog.
//!
//! Keeps translated code and runs it. Ported from the fork of dynarmic (0BSD) that azahar-rf uses, for the one set of
//! options that azahar-rf runs it with: the guest's registers and flags stay in the host's, blocks look each other up
//! in place, and what `jit_direct` can translate it does.
//!
//! - [`placed`]: the code there is, how it is linked and thrown away.
//! - [`prelude`]: the way in and out, the dispatcher and the calls out.
//! - [`state`]: what translated code works on.
//! - [`access`]: what becomes of an access the host refuses.
//! - [`memory`], [`watchdog`], [`stored`]: memory for code and the entry tables, programs that do not come back, and
//!   blocks that are kept on disk.
//!
//! # What a block of `jit_ops` has to know
//!
//! What `jit_direct` says of its own code holds at both ends of a block, whoever made it: r0 to r14 in
//! [`abi::GUEST_GPR`](crate::jit_asm::abi::GUEST_GPR) with r13 as host address, the first 24 S registers in
//! [`abi::guest_fpr`](crate::jit_asm::abi::guest_fpr), NZCV and the FPSR in the host's, the ticks left less one in
//! [`host_reg::TICKS`](crate::jit_asm::host_reg::TICKS), and `DIRECT_BASES` in theirs. Everything else is in the
//! [`State`]. A block that writes the modes of FPSCR writes them to `State::upper` and the host's FPCR, and calls
//! [`Callout::RefreshEntryTable`].
//!
//! The guest runs as a slice of what is left of `CpuEnv::ticks_left`. A block takes its ticks off at its end, and
//! looks whether any are left (`tbnz` of bit 63) where it goes backwards or to an address in a register.

pub mod access;
mod memory;
mod placed;
mod prelude;
pub mod state;
pub mod stored;
#[cfg(test)]
mod tests;
mod watchdog;

use crate::interface::Reservation;
use crate::jit_asm::{Location, abi, host_reg};
use crate::jit_direct::{self, Guest, JUMP_TARGET, Origin, Region, STATISTICS};
use crate::{RunContext, ref_decode, ref_exec};
use cal3ds_api::{CpuState, Halt, SvcExit, VAddr};
use cal3ds_mem::{AddressSpace, FaultClient, PageTable, add_fault_client, remove_fault_client};
use placed::{Found, PlacedCode};
use state::{DispatchEntry, HostRegisters, StackFrame, State};
use std::any::Any;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use watchdog::RunWatchdog;

pub use placed::SlowAccesses;

/// What a translator may assume about the run.
pub struct TranslateContext<'a> {
    /// For the direct translator. The IR path goes by the same layout, pinned registers and entry table.
    pub config: &'a jit_direct::Config,
    /// The guest's code, and what the runtime knows: which code there is, and which accesses look before they are made
    /// because they faulted often. It says of no word that nothing writes it: only the kernel knows. Whoever wants loads
    /// folded wraps it in a `Guest` of its own that asks there.
    pub guest: &'a dyn Guest,
    pub space: &'a AddressSpace,
    /// Loads and stores go through the 4 GiB view; faults end in the slow path. If it is `false` there is no view, and
    /// the direct translator is of no use: every access is a [`Callout`].
    pub fastmem: bool,
    /// Accesses of IR blocks that have faulted often and go the slow way from now on, see [`Self::goes_direct`].
    pub slow_accesses: &'a SlowAccesses,
}

impl TranslateContext<'_> {
    /// Whether an access of an IR block is made through the view. `number` tells the accesses of the block apart, and
    /// is the same each time the block is translated: [`FastmemAccess::number`].
    pub fn goes_direct(&self, block: Location, number: u32) -> bool {
        self.fastmem && !self.slow_accesses.contains(&(block, number))
    }
}

/// A branch out of a block to one that may be linked later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    /// Byte offset of the branch in the block. The instruction there is written by the runtime: `b` to the target, or
    /// `nop` as long as it has no code. So what is behind it leaves by [`Callout::ReturnToDispatcher`].
    pub offset: u32,
    pub target: Location,
}

/// Code that is not placed yet.
#[derive(Clone, Debug)]
pub enum Translated {
    /// Of `jit_direct::translate`, or kept from an earlier translation. It has several entries.
    Direct(Region),
    /// The same, with where it leads to as far as there is code for that, and where that leads to: these pieces one by
    /// one would cost a way out of the program's code each, and the processor would have to be told of new code each
    /// time. The first is the one that was asked for. The others are left out where there is code already
    /// or no room. See [`Self::together`].
    Together(Vec<(Location, Arc<Region>)>),
    /// What the direct translator gives `None` for: Thumb, and instructions it leaves out.
    Ir(Block),
}

impl Translated {
    /// [`Self::Together`], of a region and what `find` has of those it leads to. A region that was kept is of no use, here
    /// or as [`Self::Direct`], if it was made from other memory, or if `guest.is_checked` of an instruction in it: it
    /// would fault there for ever.
    pub fn together(
        location: Location,
        region: Arc<Region>,
        guest: &dyn Guest,
        mut find: impl FnMut(Location) -> Option<Arc<Region>>,
    ) -> Self {
        const MOST: usize = 24;
        let mut all = vec![(location, region)];
        let mut next = 0;
        while let Some((_, from)) = all.get(next).cloned() {
            next += 1;
            for target in from.links.iter().map(|link| link.target) {
                if all.len() == MOST {
                    return Self::Together(all);
                }
                let has_it = |(_, one): &(_, Arc<Region>)| one.entries.iter().any(|(entry, _)| *entry == target);
                if !guest.is_known(target)
                    && !all.iter().any(has_it)
                    && let Some(region) = find(target)
                {
                    all.push((target, region));
                }
            }
        }
        Self::Together(all)
    }
}

/// How a region that was kept differs from the one that is made of the same code now, for the log. `None`: not at all.
pub fn difference(kept: &Region, now: &Region) -> Option<String> {
    let things = |region: &Region| region.origins.iter().map(|(_, origin)| *origin).collect::<Vec<_>>();
    let (kept_things, now_things) = (things(kept), things(now));
    if kept_things != now_things {
        return Some(format!("other instructions ({} against {})", kept_things.len(), now_things.len()));
    }
    if kept.code != now.code {
        let (a, b) = (&kept.code, &now.code);
        let at = a.iter().zip(b).take_while(|(a, b)| a == b).count();
        let near = kept.origins.iter().take_while(|(offset, _)| *offset as usize <= at * 4).last();
        let near = near.map(|(_, origin)| *origin);
        let word = |code: &[u32]| code.get(at).copied().unwrap_or(0);
        return Some(format!(
            "code differs at word {at} of {}/{} (near {near:x?}): {:08x} against {:08x}",
            a.len(),
            b.len(),
            word(a),
            word(b)
        ));
    }
    if kept.relocations.len() != now.relocations.len() {
        return Some("other relocations".into());
    }
    (kept.entries != now.entries).then(|| "other entries".into())
}

/// Code of one block from `jit_ops`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Block {
    pub code: Vec<u32>,
    pub links: Vec<Link>,
    /// Byte offsets of instructions that the runtime writes, and what they go to.
    pub calls: Vec<(u32, Callout)>,
    pub fastmem: Vec<FastmemAccess>,
    /// Guest ranges the block was made from.
    pub guest: Vec<(VAddr, u32)>,
    /// Words of the guest's memory that are in the code as constants (multiples of 4). They are watched like code.
    pub constants: Vec<VAddr>,
    /// It may be kept on disk: there is no address of the host's in the code, and no access goes the slow way because
    /// of [`TranslateContext::goes_direct`].
    pub storable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FastmemAccess {
    /// Of the load or store, in bytes.
    pub offset: u32,
    /// Where the block goes on if that faults, in bytes: code that makes the access by a [`Callout`]. The link register
    /// is lost on the way there.
    pub slow_path: u32,
    /// See [`TranslateContext::goes_direct`].
    pub number: u32,
}

/// Where blocks of `jit_ops` go that is no other block.
///
/// All but the first two are calls (`bl`). They change the link register, and otherwise only what is said of each:
/// flags, FPSR and every other register stay as they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Callout {
    /// Goes on where the PC in the [`State`] says, or leaves if the time is up or a halt was asked for.
    ReturnToDispatcher,
    /// Leaves at once.
    ReturnFromRun,
    /// Of 1 << `log2` bytes. The address is in w16; the value comes in x16, its upper bits zero.
    Read { log2: u8 },
    /// The address in w16, the value in x17.
    Write { log2: u8 },
    /// `ldrex`: as [`Self::Read`], and sets `State::exclusive`.
    ReadExclusive { log2: u8 },
    /// `strex`: as [`Self::Write`]. x16 becomes 0 if it was stored, and 1 if not. Clears `State::exclusive`.
    WriteExclusive { log2: u8 },
    /// The number in w16. The PC in the state is that of the next instruction. The kernel sees and may change every
    /// register, also those in the host's, and sees the time as it is. Whether it asks for a halt is seen by the
    /// dispatcher, which the block has to go to next.
    Svc,
    /// An [`Exception`] in w16, at the address in w17. Otherwise as [`Self::Svc`].
    Exception,
    /// The instruction at the PC in the state is carried out by the reference interpreter, which moves the PC.
    /// Otherwise as [`Self::Svc`].
    Interpret,
    /// `State::upper` has another floating point mode: puts its table into the register.
    RefreshEntryTable,
}

impl Callout {
    const ALL: [Self; 22] = {
        use Callout::*;
        [
            ReturnToDispatcher,
            ReturnFromRun,
            Read { log2: 0 },
            Read { log2: 1 },
            Read { log2: 2 },
            Read { log2: 3 },
            Write { log2: 0 },
            Write { log2: 1 },
            Write { log2: 2 },
            Write { log2: 3 },
            ReadExclusive { log2: 0 },
            ReadExclusive { log2: 1 },
            ReadExclusive { log2: 2 },
            ReadExclusive { log2: 3 },
            WriteExclusive { log2: 0 },
            WriteExclusive { log2: 1 },
            WriteExclusive { log2: 2 },
            WriteExclusive { log2: 3 },
            Svc,
            Exception,
            Interpret,
            RefreshEntryTable,
        ]
    };
    const COUNT: usize = Self::ALL.len();
    /// In [`Self::ALL`].
    fn index(self) -> usize {
        let of_size = |first: usize, log2: u8| {
            assert!(log2 < 4, "an access of 1 << {log2} bytes");
            first + log2 as usize
        };
        match self {
            Self::ReturnToDispatcher => 0,
            Self::ReturnFromRun => 1,
            Self::Read { log2 } => of_size(2, log2),
            Self::Write { log2 } => of_size(6, log2),
            Self::ReadExclusive { log2 } => of_size(10, log2),
            Self::WriteExclusive { log2 } => of_size(14, log2),
            Self::Svc => 18,
            Self::Exception => 19,
            Self::Interpret => 20,
            Self::RefreshEntryTable => 21,
        }
    }
    fn is_call(self) -> bool {
        self.index() >= 2
    }
}

/// What a program does that it cannot go on from, and hints, which nothing comes of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Exception {
    /// An encoding that is no instruction.
    Undefined,
    Unpredictable,
    DecodeError,
    /// `sev`, `sevl`, `wfi`, `wfe`, `yield`
    SendEvent,
    SendEventLocal,
    WaitForInterrupt,
    WaitForEvent,
    Yield,
    /// `bkpt`
    Breakpoint,
    /// `pld`, `pldw`, `pli`
    PreloadData,
    PreloadDataWithIntentToWrite,
    PreloadInstruction,
    /// Nothing is mapped where the program is to go on.
    NoExecute,
}

/// What ends a run, in the word that the dispatcher looks at.
mod halt {
    pub const STEP: u32 = 1;
    pub const STOP: u32 = 2;
    pub const BREAKPOINT: u32 = 4;
    pub const FAULT: u32 = 8;
    /// A function that code called has panicked.
    pub const PANIC: u32 = 16;
}

/// For the log and the tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Accesses of direct code that faulted,
    pub faults: u64,
    /// places that look before they access because of that,
    pub checked: u64,
    /// and accesses that were not made there, as the page was not open.
    pub not_open: u64,
    /// Programs that did not come back by themselves.
    pub forced_out: u64,
}

/// One code cache. Several cores may share it.
pub struct JitRuntime(Box<Runtime>);

struct Runtime {
    code: PlacedCode,
    config: jit_direct::Config,
    /// Of the address space that the code was made for. It is not kept alive, but no other can be at its address.
    table: Weak<PageTable>,
    /// The host address of its view, 0 without one, and the bytes for its pages. A page table keeps its view.
    view: u64,
    page_access: *const u8,
    state: Box<State>,
    halt: Box<u32>,

    /// Instructions that look whether the page is open first,
    direct_checked: std::collections::HashSet<u32>,
    /// and how often others faulted since when.
    direct_faults: HashMap<u32, (Instant, u32)>,
    slow_accesses: SlowAccesses,
    slow_access_faults: HashMap<(Location, u32), u32>,
    counters: Counters,
    tuning: Tuning,

    faults: Arc<CodeFaults>,
    client: Arc<dyn FaultClient>,
    watchdog: Option<RunWatchdog>,
}

/// What the functions that code calls work with, for the time of a run.
pub(crate) struct Frame {
    runtime: *mut Runtime,
    cpu: *mut CpuState,
    /// With its lifetime left out: they are both borrowed for as long as the run takes.
    context: *mut RunContext<'static>,
    translate: *mut (dyn FnMut(&TranslateContext<'_>, Location) -> Translated + 'static),
    panic: Option<Box<dyn Any + Send>>,
}

// SAFETY: the pointers in it lead to what it owns, or are used during `enter` only, which has it by `&mut`.
unsafe impl Send for JitRuntime {}

const FAULTS_WITHIN: Duration = Duration::from_secs(1);

/// What a test may want otherwise. See [`JitRuntime::tune`].
#[derive(Clone, Copy, Debug)]
pub struct Tuning {
    /// An access of direct code that faults this often within a second is made to look before from then on.
    pub faults_before_check: u32,
    /// An access of an IR block that has faulted this often goes the slow way. One fault says little: a page is
    /// protected for a moment while something else is going on with it, and the instructions that run into that are the
    /// ones that read and write everything (a copy loop, a list walk). A fault is a few microseconds, but the slow way
    /// costs every later run of the access. With the first fault deciding, 3% of the time in recompiled code was in
    /// blocks with such an access after 18 seconds of a game, and it only ever grew.
    pub faults_before_slow_way: u32,
    /// [`jit_direct::Config::host_returns`]. All direct code of a runtime has to be made with the same.
    pub host_returns: bool,
}

impl Default for Tuning {
    fn default() -> Self {
        Self { faults_before_check: 16, faults_before_slow_way: 8, host_returns: true }
    }
}

/// What the direct translator needs of `HostView::guard`.
const NEEDED_GUARD: usize = 1 << 20;

impl JitRuntime {
    /// `None` if the host is not arm64 or gives no executable memory. The size is at least 8 MiB and at most 128 MiB.
    pub fn new(code_bytes: usize) -> Option<Self> {
        Self::with(code_bytes, true)
    }
    fn with(code_bytes: usize, tables: bool) -> Option<Self> {
        if !memory::RUNS {
            return None;
        }
        let runtime = Runtime::new(code_bytes, tables)?;
        add_fault_client(runtime.client.clone());
        Some(Self(runtime))
    }
    /// Before there is any code.
    pub fn tune(&mut self, tuning: Tuning) {
        self.0.config.host_returns = tuning.host_returns && self.0.config.entry_table;
        self.0.tuning = tuning;
    }
    /// All entries of a region that have no code yet get it. Its `read_only_words` are watched like code: a write to one of
    /// them drops the region.
    pub fn insert(&mut self, location: Location, code: Translated) {
        self.0.insert(location, code);
    }
    pub fn contains(&self, location: Location) -> bool {
        self.0.code.get(location).is_some()
    }
    /// The code is for this address space from now on; that of another goes. [`Self::run`] does it as well: this is for
    /// who inserts direct code before the first run.
    pub fn use_space(&mut self, space: &AddressSpace) {
        self.0.use_space(space);
    }
    /// Not while it runs: a kernel that changes code in an SVC says [`SvcExit::Stop`], and has this called then.
    pub fn invalidate(&mut self, addr: VAddr, len: u32) {
        self.0.code.invalidate(addr, len);
    }
    /// Which accesses of direct code faulted is forgotten too, but not when room is made for new code.
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Runs until a halt. `translate` is called for a block that is missing.
    ///
    /// `CpuEnv::breakpoint` is not asked: with a debugger, use [`Self::step`]. Panics of `translate` and of the
    /// environment come out of here once the program's code has been left.
    pub fn run(
        &mut self,
        state: &mut CpuState,
        cx: &mut RunContext<'_>,
        translate: &mut dyn FnMut(&TranslateContext<'_>, Location) -> Translated,
    ) -> Halt {
        self.enter(state, cx, translate, false)
    }
    /// One instruction. `translate` gets a location with [`Location::single_step`], which the direct translator does
    /// not take: a block of one instruction that goes to the dispatcher at its end.
    pub fn step(
        &mut self,
        state: &mut CpuState,
        cx: &mut RunContext<'_>,
        translate: &mut dyn FnMut(&TranslateContext<'_>, Location) -> Translated,
    ) -> Halt {
        self.enter(state, cx, translate, true)
    }

    /// Each piece of code: its location, the host's address of its code, and where the code for each thing of the
    /// guest's begins in it, where that is known. The parts of regions that are seldom run are left out.
    pub fn pieces(&self) -> impl Iterator<Item = (Location, usize, &[u32], &[(u32, Origin)])> {
        self.0.code.pieces()
    }
    pub fn counters(&self) -> Counters {
        self.0.counters
    }

    fn enter(
        &mut self,
        cpu: &mut CpuState,
        cx: &mut RunContext<'_>,
        translate: &mut dyn FnMut(&TranslateContext<'_>, Location) -> Translated,
        step: bool,
    ) -> Halt {
        self.0.use_space(cx.space);
        let page_access = self.0.page_access;
        self.0.state.take(cpu);
        self.0.state.exclusive = is_reserved(cx) as u32;
        // For writes that Run-Ahead has to hear of there is no way around the runtime. That is known for the whole run.
        let logs = cx.space.mem.logs_writes();
        self.0.state.page_table = if logs { std::ptr::null() } else { cx.space.table.ptrs.as_ptr() };
        *self.0.halt = 0;
        self.0.choose_entry_table();
        let location = self.0.state.location().with_single_step(step);
        let ticks = if step { 1 } else { cx.env.ticks_left().min(i64::MAX as u64) as i64 };

        // From here to the end of the code everything goes by these pointers.
        let runtime: *mut Runtime = &mut *self.0;
        // SAFETY: the lifetimes are made up, but the frame ends with this function and nobody keeps anything of it.
        let mut frame = unsafe {
            Frame {
                runtime,
                cpu,
                context: std::ptr::from_mut(cx).cast(),
                translate: std::mem::transmute::<
                    *mut (dyn FnMut(&TranslateContext<'_>, Location) -> Translated + '_),
                    *mut (dyn FnMut(&TranslateContext<'_>, Location) -> Translated + 'static),
                >(translate),
                panic: None,
            }
        };
        let frame = &raw mut frame;
        // SAFETY: nothing is borrowed for longer than one of these lines. The prelude is code of this type, and
        // `memory::RUNS` says that it is for this host.
        let ticks = unsafe {
            let entry = get_or_translate(frame, location);
            (*runtime).state.frame = frame;
            let state: *mut State = &mut *(*runtime).state;
            let halt: *const u32 = &*(*runtime).halt;
            let dispatch: *const DispatchEntry = (*runtime).code.dispatch.as_ptr();
            let (view, run) = ((*runtime).view, (*runtime).code.prelude.run);
            let run: prelude::Run = std::mem::transmute(run);
            let watch = |edge: fn(&RunWatchdog)| (*runtime).watchdog.as_ref().filter(|_| !step).map(edge);
            watch(RunWatchdog::begin);
            let ticks = run(entry, state, halt, ticks, step as u32, dispatch, page_access, view);
            watch(RunWatchdog::end);
            (*runtime).state.frame = std::ptr::null_mut();
            ticks
        };
        self.0.state.give(cpu);
        settle_reservation(&self.0.state, cx);
        cx.env.add_ticks(ticks as u64);

        // SAFETY: the code is over.
        let panic = unsafe { (*frame).panic.take() };
        let halted = *self.0.halt;
        if let Some(panic) = panic {
            resume_unwind(panic);
        }
        if halted & halt::FAULT != 0 {
            Halt::Fault { pc: VAddr(cpu.ctx.r[15]) }
        } else if halted & halt::BREAKPOINT != 0 {
            Halt::Breakpoint
        } else if halted & halt::STOP != 0 {
            Halt::Reschedule
        } else {
            Halt::SliceEnd
        }
    }
}

impl Drop for JitRuntime {
    fn drop(&mut self) {
        remove_fault_client(&self.0.client);
    }
}

impl Runtime {
    /// `tables`: has entry tables if the host has room for them, and code in its first 4 GiB.
    fn new(code_bytes: usize, tables: bool) -> Option<Box<Self>> {
        let mut code = PlacedCode::new(code_bytes, &CALLEES)?;
        code.tables = code.tables.filter(|_| tables);
        let entry_table = code.tables.is_some();
        let config = jit_direct::Config {
            layout: State::layout(),
            thread_words: State::THREAD_WORDS,
            pinned_fp_registers: abi::GUEST_FPR_COUNT_DIRECT,
            entry_table,
            host_returns: entry_table,
            ..jit_direct::Config::default()
        };
        let watchdog = code.tables.as_ref().map(|tables| {
            let all = tables.all.clone();
            RunWatchdog::new(move || all.lock().iter().for_each(|table| table.close()))
        });
        let faults =
            Arc::new(CodeFaults { code: code.range(), trampoline: code.prelude.fault, at: AtomicUsize::new(0) });
        Some(Box::new(Self {
            code,
            config,
            table: Weak::new(),
            view: 0,
            page_access: std::ptr::null(),
            state: State::new(),
            halt: Box::new(0),
            direct_checked: Default::default(),
            direct_faults: HashMap::new(),
            slow_accesses: SlowAccesses::default(),
            slow_access_faults: HashMap::new(),
            counters: Counters::default(),
            tuning: Tuning::default(),
            client: faults.clone(),
            faults,
            watchdog,
        }))
    }

    /// Code is made for one address space: where its view is, is part of the code, and without a view its page table is
    /// all that tells it from another. (Asked for once: `host_view` takes locks that the GPU's thread takes too.)
    fn use_space(&mut self, space: &AddressSpace) {
        if self.table.as_ptr() == Arc::as_ptr(&space.table) {
            return;
        }
        // The translator makes addresses out of its upper half, and goes past its ends.
        let view = space.host_view();
        let view = view.filter(|view| view.base.as_ptr() as u64 as u32 == 0 && view.guard >= NEEDED_GUARD);
        let base = view.map_or(0, |view| view.base.as_ptr() as u64);
        // What was inserted before there was any address space is for the first.
        if base != self.view || !self.table.ptr_eq(&Weak::new()) {
            self.clear();
            self.slow_accesses.clear();
            self.slow_access_faults.clear();
        }
        self.table = Arc::downgrade(&space.table);
        self.view = base;
        self.code.address_half = (base >> 32) as u32;
        self.config.guard_size = view.map_or(0, |view| view.guard as u64);
        self.page_access = view.map_or(std::ptr::null(), |view| view.access);
    }

    fn clear(&mut self) {
        self.code.clear();
        self.direct_checked.clear();
        self.direct_faults.clear();
    }

    fn choose_entry_table(&mut self) {
        self.state.entry_table = self.code.entry_table(self.state.upper);
    }

    fn insert(&mut self, location: Location, code: Translated) {
        assert!(
            self.view != 0 || matches!(code, Translated::Ir(_)),
            "direct code needs a view of the address space, see TranslateContext::fastmem"
        );
        match code {
            Translated::Direct(region) => self.code.place_direct([(location, Arc::new(region))]),
            Translated::Together(regions) => self.code.place_direct(regions),
            Translated::Ir(block) => self.code.place_ir(location, block),
        }
    }

    /// An access of direct code has faulted. If that happens often, the piece is made anew, and looks before.
    fn note_direct_fault(&mut self, location: Location, origin: Option<Origin>) {
        self.counters.faults += 1;
        let (Some(Origin::Instruction(pc) | Origin::BlockEnd(pc)), true) = (origin, self.config.entry_table) else {
            return;
        };
        let now = Instant::now();
        let (since, count) = self.direct_faults.entry(pc.0).or_insert((now, 0));
        if now.duration_since(*since) > FAULTS_WITHIN {
            (*since, *count) = (now, 0);
        }
        *count += 1;
        if *count >= self.tuning.faults_before_check && self.direct_checked.insert(pc.0) {
            self.counters.checked += 1;
            // If it is still the code of its location.
            let at = self.faults.at.load(Relaxed);
            if self.code.is_current(location, at) {
                self.code.throw_away(&[location]);
            }
        }
    }
}

/// What the translators are told of the guest.
struct RuntimeGuest<'a> {
    runtime: &'a Runtime,
    space: &'a AddressSpace,
}
impl Guest for RuntimeGuest<'_> {
    fn read_code(&self, addr: VAddr) -> Option<u32> {
        self.space.try_read(addr)
    }
    fn read_only_word(&self, _: VAddr) -> Option<u32> {
        None
    }
    fn is_known(&self, location: Location) -> bool {
        self.runtime.code.get(location).is_some()
    }
    fn is_checked(&self, pc: VAddr) -> bool {
        self.runtime.direct_checked.contains(&pc.0)
    }
}

/// # Safety
/// The frame is that of a run, and nothing of the runtime is borrowed.
unsafe fn get_or_translate(frame: *mut Frame, location: Location) -> usize {
    // SAFETY: as above. The translator gets no way to the runtime but the shared one.
    unsafe {
        let runtime = (*frame).runtime;
        if let Some(code) = (*runtime).code.get(location) {
            return code;
        }
        let space = (*(*frame).context).space;
        let translated = {
            let runtime = &*runtime;
            let guest = RuntimeGuest { runtime, space };
            let context = TranslateContext {
                config: &runtime.config,
                guest: &guest,
                space,
                fastmem: runtime.view != 0,
                slow_accesses: &runtime.slow_accesses,
            };
            (*(*frame).translate)(&context, location)
        };
        (*runtime).insert(location, translated);
        (*runtime).code.get(location).expect("what was translated is what was asked for")
    }
}

// The monitor's reservation of this core and `State::exclusive`, which code looks at

fn is_reserved(cx: &RunContext<'_>) -> bool {
    cx.monitor.reservations[cx.core].address.load(Relaxed) != Reservation::NONE
}
fn settle_reservation(state: &State, cx: &RunContext<'_>) {
    if state.exclusive == 0 {
        cx.monitor.clear(cx.core);
    }
}

// Faults

/// The part of the runtime that the handler of faults sees.
struct CodeFaults {
    code: Range<usize>,
    /// Where code goes on whose access has faulted.
    trampoline: usize,
    /// Where that was.
    at: AtomicUsize,
}

impl FaultClient for CodeFaults {
    /// Only notes the place: everything else is done outside of the handler, where memory may be allocated.
    fn fault(&self, _: *const u8, _: bool, context: *mut c_void) -> bool {
        // SAFETY: the handler gives the context of the thread that it interrupts.
        let Some(pc) = (unsafe { program_counter(context) }) else { return false };
        if !self.code.contains(&(*pc as usize)) {
            return false;
        }
        self.at.store(*pc as usize, Relaxed);
        *pc = self.trampoline as u64;
        true
    }
}

unsafe fn program_counter<'a>(context: *mut c_void) -> Option<&'a mut u64> {
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android")))]
    // SAFETY: the caller's.
    return unsafe { context.cast::<libc::ucontext_t>().as_mut().map(|context| &mut context.uc_mcontext.pc) };
    #[cfg(not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android"))))]
    None
}

// What translated code calls

/// What a callee works with. Nothing else has a borrow of these while it runs.
struct Called<'a> {
    runtime: &'a mut Runtime,
    cpu: &'a mut CpuState,
    cx: &'a mut RunContext<'static>,
    registers: &'a mut HostRegisters,
}

/// Runs `body`, and has the program left if it panics: there is no way through translated code for a panic.
///
/// # Safety
/// As translated code calls it.
unsafe fn called(
    frame: *mut Frame,
    registers: *mut HostRegisters,
    body: impl FnOnce(*mut Frame, *mut HostRegisters) -> u64,
) -> u64 {
    catch_unwind(AssertUnwindSafe(|| body(frame, registers))).unwrap_or_else(|panic| {
        // SAFETY: the caller's; `body` has ended.
        unsafe {
            (*frame).panic = Some(panic);
            *(*(*frame).runtime).halt |= halt::PANIC;
            let leave = (*(*frame).runtime).code.prelude.leave() as u64;
            // For those that return, and as the result for the others.
            (*registers).x[30] = leave;
            leave
        }
    })
}

impl<'a> Called<'a> {
    /// # Safety
    /// As translated code calls it, once in each call.
    unsafe fn new(frame: *mut Frame, registers: *mut HostRegisters) -> Self {
        // SAFETY: the caller's.
        unsafe {
            Self {
                runtime: &mut *(*frame).runtime,
                cpu: &mut *(*frame).cpu,
                cx: &mut *(*frame).context,
                registers: &mut *registers,
            }
        }
    }

    /// Has the emulator see the program as it is: its registers and its time.
    fn outside(&mut self, body: impl FnOnce(&mut CpuState, &mut RunContext<'static>) -> u32) {
        let Self { runtime, cpu, cx, registers } = self;
        let state = &mut *runtime.state;
        registers.give(state);
        state.give(cpu);
        settle_reservation(state, cx);
        // SAFETY: the frame of the code is right behind the registers, see prelude.
        let stack = unsafe { &mut *std::ptr::from_mut(*registers).add(1).cast::<StackFrame>() };
        let ticks = &mut registers.x[host_reg::TICKS as usize];
        cx.env.add_ticks((stack.cycles_to_run - *ticks as i64 - 1) as u64);
        // Told already, should the body panic.
        (stack.cycles_to_run, *ticks) = (0, -1i64 as u64);

        *runtime.halt |= body(cpu, cx);

        let left = cx.env.ticks_left().min(i64::MAX as u64) as i64;
        (stack.cycles_to_run, *ticks) = (left, (left - 1) as u64);
        state.take(cpu);
        state.exclusive = is_reserved(cx) as u32;
        runtime.choose_entry_table();
        registers.take(&runtime.state);
    }
}

/// Functions with the signature of [`prelude::Callee`]: a name, and a body that gets a [`Called`].
macro_rules! callees {
    ($($(#[$doc:meta])* fn $name:ident($called:ident) $body:block)*) => {$(
        $(#[$doc])*
        unsafe extern "C" fn $name(frame: *mut Frame, registers: *mut HostRegisters) -> u64 {
            // SAFETY: only translated code calls this.
            unsafe {
                called(frame, registers, |frame, registers| {
                    let $called = &mut Called::new(frame, registers);
                    $body
                })
            }
        }
    )*};
}

callees! {
    fn svc(called) {
        let number = called.registers.x[16] as u32;
        called.outside(|cpu, cx| match cx.env.svc(cpu, number) {
            SvcExit::Continue => 0,
            SvcExit::Stop => halt::STOP,
        });
        0
    }

    fn exception(called) {
        const HINTS: [Exception; 8] = [
            Exception::SendEvent,
            Exception::SendEventLocal,
            Exception::WaitForInterrupt,
            Exception::WaitForEvent,
            Exception::Yield,
            Exception::PreloadData,
            Exception::PreloadDataWithIntentToWrite,
            Exception::PreloadInstruction,
        ];
        let (kind, pc) = (called.registers.x[16] as u32, called.registers.x[17] as u32);
        called.outside(|cpu, cx| {
            if HINTS.iter().any(|&hint| hint as u32 == kind) {
                return 0;
            }
            cpu.ctx.r[15] = pc;
            if kind == Exception::Breakpoint as u32 && cx.env.debugging() { halt::BREAKPOINT } else { halt::FAULT }
        });
        0
    }

    fn interpret(called) {
        called.outside(|cpu, cx| {
            let pc = VAddr(cpu.ctx.r[15]);
            let op = if cpu.ctx.cpsr >> 5 & 1 != 0 {
                cx.space.try_read(pc).map(ref_decode::decode_thumb)
            } else {
                cx.space.try_read(pc).map(ref_decode::decode_arm)
            };
            match op.map(|op| ref_exec::execute(&op, cpu, cx)) {
                None => halt::FAULT,
                Some(None | Some(Halt::SliceEnd)) => 0,
                Some(Some(Halt::Reschedule)) => halt::STOP,
                Some(Some(Halt::Breakpoint)) => halt::BREAKPOINT,
                Some(Some(Halt::Fault { pc })) => {
                    cpu.ctx.r[15] = pc.0;
                    halt::FAULT
                }
            }
        });
        0
    }

    fn refresh_entry_table(called) {
        called.runtime.choose_entry_table();
        called.registers.x[host_reg::ENTRY_TABLE as usize] = called.runtime.state.entry_table as u64;
        0
    }

    /// The host refused an access of translated code. Goes on behind it.
    fn fault(called) {
        let at = called.runtime.faults.at.load(Relaxed);
        match called.runtime.code.find(at) {
            Some(Found::Direct { location, origin }) => {
                let word = called.runtime.code.read(at);
                if called.runtime.config.entry_table && access::table_index(word).is_some() {
                    return slow_jump(called, at);
                }
                called.runtime.note_direct_fault(location, origin);
                slow_access(called, at)
            }
            Some(Found::Ir { location, access: Some(access), slow_path }) => {
                let number = access.number;
                let runtime = &mut *called.runtime;
                let count = runtime.slow_access_faults.entry((location, number)).or_insert(0);
                *count += 1;
                if *count >= runtime.tuning.faults_before_slow_way && runtime.slow_accesses.insert((location, number)) {
                    runtime.code.throw_away(&[location]);
                }
                slow_path as u64
            }
            _ => panic!("translated code faulted at {at:#x}, where it makes no access"),
        }
    }

    fn soft_access(called) {
        called.runtime.counters.not_open += 1;
        let at = called.registers.x[30] as usize;
        slow_access(called, at)
    }

    /// A jump by the entry table to where there is no entry.
    fn miss_of_table(called) {
        // Which register the target is in: see `Emitter::indirect` of jit_direct.
        let here = called.runtime.code.prelude.miss as u64;
        let x = &mut called.registers.x;
        let target = if called.runtime.config.host_returns && x[30] == here {
            x[abi::GUEST_GPR[14] as usize]
        } else if called.runtime.config.host_returns && x[16] == here {
            x[16] = 0;
            x[JUMP_TARGET as usize]
        } else {
            // It was made with a load and a `blr`. The register in the load is the target's.
            x[access::index_of(called.runtime.code.read(x[30] as usize - 8)) as usize]
        } as u32;
        let upper = called.runtime.state.upper;
        if target & 1 != 0 {
            let location = Location((target & !1) as u64 | ((upper | 1) as u64) << 32);
            let code = called.runtime.code.jump_to_thumb(location);
            called.runtime.code.set_entry(upper, target, code);
            return code as u64;
        }
        let location = Location((target & !3) as u64 | (upper as u64) << 32);
        let code = called.get_or_translate(location);
        if target & 2 == 0 {
            called.runtime.code.set_entry(upper, target, code);
        }
        code as u64
    }

    /// The dispatcher has no code for where the program is.
    fn find(called) {
        let location = called.runtime.state.location();
        called.runtime.choose_entry_table();
        called.registers.x[host_reg::ENTRY_TABLE as usize] = called.runtime.state.entry_table as u64;
        let code = called.get_or_translate(location);
        // Making room for a new block may have emptied the table: this goes in after.
        called.runtime.code.note_for_dispatch(location, code);
        code as u64
    }

    fn read_8(called) { called.read::<u8>() }
    fn read_16(called) { called.read::<u16>() }
    fn read_32(called) { called.read::<u32>() }
    fn read_64(called) { called.read::<u64>() }
    fn write_8(called) { called.write(called.registers.x[17] as u8) }
    fn write_16(called) { called.write(called.registers.x[17] as u16) }
    fn write_32(called) { called.write(called.registers.x[17] as u32) }
    fn write_64(called) { called.write(called.registers.x[17]) }
    fn read_exclusive_8(called) { called.read_exclusive::<u8>() }
    fn read_exclusive_16(called) { called.read_exclusive::<u16>() }
    fn read_exclusive_32(called) { called.read_exclusive::<u32>() }
    fn read_exclusive_64(called) { called.read_exclusive::<u64>() }
    fn write_exclusive_8(called) { called.write_exclusive(called.registers.x[17] as u8) }
    fn write_exclusive_16(called) { called.write_exclusive(called.registers.x[17] as u16) }
    fn write_exclusive_32(called) { called.write_exclusive(called.registers.x[17] as u32) }
    fn write_exclusive_64(called) { called.write_exclusive(called.registers.x[17]) }
}

static CALLEES: prelude::Callees = prelude::Callees {
    find,
    fault,
    soft_access,
    miss: miss_of_table,
    #[rustfmt::skip]
    callouts: [
        find, find, // Both are made in the prelude.
        read_8, read_16, read_32, read_64, write_8, write_16, write_32, write_64,
        read_exclusive_8, read_exclusive_16, read_exclusive_32, read_exclusive_64,
        write_exclusive_8, write_exclusive_16, write_exclusive_32, write_exclusive_64,
        svc, exception, interpret, refresh_entry_table,
    ],
};

impl Called<'_> {
    fn get_or_translate(&mut self, location: Location) -> usize {
        let (frame, registers) = (self.runtime.state.frame, std::ptr::from_mut(self.registers));
        // SAFETY: what is borrowed here is not used until it is over, and then borrowed anew.
        unsafe {
            let code = get_or_translate(frame, location);
            *self = Called::new(frame, registers);
            code
        }
    }
    fn addr(&self) -> VAddr {
        VAddr(self.registers.x[16] as u32)
    }
    fn read<T: bytemuck::Pod + Into<u64>>(&mut self) -> u64 {
        self.registers.x[16] = self.cx.space.read::<T>(self.addr()).into();
        0
    }
    fn write<T: bytemuck::Pod>(&mut self, value: T) -> u64 {
        self.cx.space.write(self.addr(), value);
        0
    }
    fn read_exclusive<T: bytemuck::Pod + Into<u64>>(&mut self) -> u64 {
        self.runtime.state.exclusive = 1;
        self.registers.x[16] = self.cx.monitor.load::<T>(self.cx.core, self.cx.space, self.addr()).into();
        0
    }
    fn write_exclusive<T: bytemuck::Pod + Eq>(&mut self, value: T) -> u64 {
        // One try for each `ldrex`, also at another address.
        let stored = std::mem::take(&mut self.runtime.state.exclusive) != 0
            && self.cx.monitor.store(self.cx.core, self.cx.space, self.addr(), value);
        self.registers.x[16] = !stored as u64;
        0
    }
}

fn slow_access(called: &mut Called<'_>, at: usize) -> u64 {
    STATISTICS.slow_accesses.fetch_add(1, Relaxed);
    let Called { runtime, cx, registers, .. } = called;
    let count = access::carry_out(registers, |n| runtime.code.read(at + n * 4), cx.space, runtime.view);
    let Some(count) = count else { panic!("{:08x} at {at:#x} is no access", runtime.code.read(at)) };
    (at + count * 4) as u64
}

/// A jump by the entry table, to where nothing was looked for before: again, with something there.
fn slow_jump(called: &mut Called<'_>, at: usize) -> u64 {
    let Called { runtime, registers, .. } = called;
    let index = access::index_of(runtime.code.read(at));
    let target = registers.x[index as usize] as u32;
    let base = registers.x[host_reg::ENTRY_TABLE as usize];
    let table = runtime.code.tables.as_ref().and_then(|tables| tables.by_base(base)).expect("the table is there");
    if table.open() && (registers.x[host_reg::TICKS as usize] as i64) < 0 {
        // The program has run on and on without coming to a place where it looks at its time, see RunWatchdog: out of
        // it here.
        runtime.counters.forced_out += 1;
        runtime.state.regs[15] = target & !if target & 1 != 0 { 1 } else { 3 };
        runtime.state.upper |= target & 1;
        return runtime.code.prelude.dispatcher() as u64;
    }
    table.populate(target);
    at as u64
}

#[cfg(test)]
mod space_tests {
    use super::*;
    use cal3ds_api::PAddr;
    use cal3ds_api::regions::*;
    use cal3ds_mem::GuestMemory;

    /// Also where they have no view that tells them apart, as on the PC.
    #[test]
    fn code_is_for_one_address_space() {
        let memory = GuestMemory::new(false).unwrap();
        let spaces = [(); 2].map(|()| {
            let space = memory.space(&PageTable::new());
            space.map(VAddr(HEAP_VADDR), PAGE_SIZE, PAddr(FCRAM_PADDR));
            space
        });
        let mut runtime = Runtime::new(0, true).unwrap();
        let at = Location(HEAP_VADDR as u64);
        let block = || Translated::Ir(Block { code: vec![0; 2], ..Block::default() });
        runtime.use_space(&spaces[0]);
        runtime.insert(at, block());
        runtime.slow_accesses.insert((at, 1));
        runtime.use_space(&spaces[0].clone());
        assert!(runtime.code.get(at).is_some());
        runtime.use_space(&spaces[1]);
        assert!(runtime.code.get(at).is_none() && runtime.slow_accesses.is_empty());

        // One that is gone, and another in its place.
        let [first, second] = spaces;
        runtime.insert(at, block());
        drop((first, second));
        runtime.use_space(&memory.space(&PageTable::new()));
        assert!(runtime.code.get(at).is_none());
    }
}
