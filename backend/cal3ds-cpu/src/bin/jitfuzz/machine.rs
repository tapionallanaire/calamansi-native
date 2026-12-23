// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-jit-fuzz`: what a program runs in: memory of its own, a kernel that reads and writes registers, and one of
//! the engines.

use super::programs::*;
use cal3ds_api::regions::*;
use cal3ds_api::{CpuState, Halt, PAddr, SvcExit, VAddr};
use cal3ds_cpu::fast_exec_arm::FastInterpreter;
use cal3ds_cpu::jit_asm::{Fpscr, Location};
use cal3ds_cpu::jit_direct::{self, Config, Guest, Origin, Region};
use cal3ds_cpu::jit_glue::JitCore;
use cal3ds_cpu::jit_ir::{self, IrBlock, Operand, Place};
use cal3ds_cpu::jit_runtime::{Block, JitRuntime, TranslateContext, Translated, Tuning, stored};
use cal3ds_cpu::ref_decode::decode_arm;
use cal3ds_cpu::ref_exec::{self, RefInterpreter};
use cal3ds_cpu::{CpuCore, CpuEnv, ExclusiveMonitor, RunContext, jit_ops, jit_thumb};
use cal3ds_mem::{AccessKind, AddressSpace, GuestMemory, PageMark, PageTable, WriteLog};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// How translated code reaches the guest's memory. The interpreters always look into the page table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Every access is a call.
    Callbacks,
    /// A look into the table of pages, and calls for the rest.
    PageTable,
    /// Through the view of the host, with a signal for the rest.
    View,
    /// How the emulator runs once the renderer has taken pages: some cannot be written, or reached at all, where they are.
    /// What faults there is carried out by the runtime, and made to look first after a few times.
    ViewFaults,
}

impl Mode {
    pub const ALL: [(&str, Self); 4] =
        [("cb", Self::Callbacks), ("pt", Self::PageTable), ("fm", Self::View), ("ff", Self::ViewFaults)];
    pub fn has_view(self) -> bool {
        matches!(self, Self::View | Self::ViewFaults)
    }
}
impl FromStr for Mode {
    type Err = String;
    fn from_str(name: &str) -> Result<Self, String> {
        let found = Self::ALL.iter().find(|(known, _)| *known == name);
        found.map(|(_, mode)| *mode).ok_or_else(|| format!("no mode {name}: cb, pt, fm or ff"))
    }
}

/// How a recompiler is set up. The C++ has a word of switches here; most of what those choose between is the only way
/// there is in the port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JitOptions {
    /// `ir`: nothing is translated directly. (So it is in the modes without a view, whatever is said here.)
    pub ir: bool,
    /// `mixed`: every other block goes through the IR, so that the two kinds of code lead to each other everywhere.
    pub mixed: bool,
    /// `slow`: blocks of the IR make no access through the view.
    pub slow: bool,
    /// `checked`: direct code looks whether a page is open before each access.
    pub checked: bool,
    /// `fold`: loads from the program itself become constants.
    pub fold: bool,
    /// `ahead`: some of the program is translated ahead, now and then from something else than what is in memory.
    pub ahead: bool,
    /// `stored`: blocks of the IR go through the bytes they are kept as.
    pub stored: bool,
    /// `passes`: the passes over the IR and the allocator of registers. Without it values are put anywhere.
    pub passes: bool,
    /// `nolink`, `noconstants`, `noaddresses`, `nomerge`, `nocold` and `most=N`: see `jit_direct::Config`.
    pub link_blocks: bool,
    pub literal_constants: bool,
    pub literal_addresses: bool,
    pub merge_time: bool,
    pub cold_apart: bool,
    pub most_instructions: usize,
    /// `noreturns` and `faults=N`: see `jit_runtime::Tuning`.
    pub host_returns: bool,
    pub faults: Option<u32>,
}

impl Default for JitOptions {
    fn default() -> Self {
        let config = Config::default();
        Self {
            ir: false,
            mixed: false,
            slow: false,
            checked: false,
            fold: false,
            ahead: false,
            stored: false,
            passes: false,
            link_blocks: config.link_blocks,
            literal_constants: config.literal_constants,
            literal_addresses: config.literal_addresses,
            merge_time: config.merge_time,
            cold_apart: config.cold_apart,
            most_instructions: config.most_instructions,
            host_returns: config.host_returns,
            faults: None,
        }
    }
}

impl JitOptions {
    fn config(&self, of_runtime: &Config) -> Config {
        Config {
            link_blocks: self.link_blocks,
            literal_constants: self.literal_constants,
            literal_addresses: self.literal_addresses,
            merge_time: self.merge_time,
            cold_apart: self.cold_apart,
            most_instructions: self.most_instructions,
            host_returns: self.host_returns,
            ..of_runtime.clone()
        }
    }
}

impl JitOptions {
    fn tuning(&self) -> Tuning {
        let usual = Tuning::default();
        Tuning {
            faults_before_check: self.faults.unwrap_or(usual.faults_before_check),
            faults_before_slow_way: self.faults.unwrap_or(usual.faults_before_slow_way),
            host_returns: self.host_returns,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineKind {
    /// `ref`: the reference interpreter, step by step.
    Reference,
    /// `fast`: the fast interpreter.
    Fast,
    /// `jit`, or `jit:` and options with commas between them.
    Jit(JitOptions),
    /// `core`, or `core:folder=PATH`: the recompiler as the emulator has it, with its own thread that translates ahead
    /// while programs run. In the folder is what earlier runs came through, which the thread begins with.
    Core { folder: Option<PathBuf> },
}

impl EngineKind {
    pub fn is_jit(&self) -> bool {
        matches!(self, Self::Jit(_) | Self::Core { .. })
    }
    pub fn is_core(&self) -> bool {
        matches!(self, Self::Core { .. })
    }
}

impl FromStr for EngineKind {
    type Err = String;
    fn from_str(text: &str) -> Result<Self, String> {
        let list = match text {
            "ref" => return Ok(Self::Reference),
            "fast" => return Ok(Self::Fast),
            "core" => return Ok(Self::Core { folder: None }),
            "jit" => "",
            _ => {
                if let Some(folder) = text.strip_prefix("core:folder=").filter(|folder| !folder.is_empty()) {
                    return Ok(Self::Core { folder: Some(folder.into()) });
                }
                let options = text.strip_prefix("jit:");
                options
                    .ok_or_else(|| format!("no engine {text}: ref, fast, jit, jit:OPTIONS, core or core:folder=PATH"))?
            }
        };
        let mut options = JitOptions::default();
        for option in list.split(',').filter(|option| !option.is_empty()) {
            match option {
                "ir" => options.ir = true,
                "mixed" => options.mixed = true,
                "slow" => options.slow = true,
                "checked" => options.checked = true,
                "fold" => options.fold = true,
                "ahead" => options.ahead = true,
                "stored" => options.stored = true,
                "passes" => options.passes = true,
                "nolink" => options.link_blocks = false,
                "noconstants" => options.literal_constants = false,
                "noaddresses" => options.literal_addresses = false,
                "nomerge" => options.merge_time = false,
                "nocold" => options.cold_apart = false,
                "noreturns" => options.host_returns = false,
                _ => {
                    let number = |name| option.strip_prefix(name)?.parse().ok().filter(|&number: &u32| number > 0);
                    match (number("most="), number("faults=")) {
                        (Some(most), _) => options.most_instructions = most as usize,
                        (_, Some(faults)) => options.faults = Some(faults),
                        _ => return Err(format!("no option {option} of the recompiler")),
                    }
                }
            }
        }
        Ok(Self::Jit(options))
    }
}

/// The kernel and the time.
#[derive(Default)]
pub struct Env {
    pub ticks_left: u64,
    /// Not zero: the program is given at most this much time at once, so that it is left and come back to many times (as
    /// the emulator does from one event to the next).
    pub slice: u64,
    pub calls: u32,
    pub call_sum: u32,
    pub monitor: Option<Arc<ExclusiveMonitor>>,
}

impl CpuEnv for Env {
    /// What the emulated kernel does: reads the registers, writes some of them.
    fn svc(&mut self, state: &mut CpuState, number: u32) -> SvcExit {
        let mut sum = number.wrapping_mul(0x9E37_79B1).wrapping_add(state.ctx.cpsr & CPSR_KEPT);
        for r in &mut state.ctx.r[..15] {
            sum = sum.rotate_left(5) ^ *r;
        }
        self.calls += 1;
        self.call_sum = self.call_sum.wrapping_mul(31).wrapping_add(sum);
        let r = &mut state.ctx.r;
        r[0] ^= sum;
        r[1] = sum.wrapping_mul(3);
        r[2] = r[2].wrapping_add(number);
        r[7] ^= 0x00FF_00FF;
        // The kernel's return ends an exclusive access. The reference interpreter does this by itself, the others leave
        // it to who changes the threads.
        if let Some(monitor) = &self.monitor {
            monitor.clear(0);
        }
        SvcExit::Continue
    }
    fn ticks_left(&self) -> u64 {
        if self.slice == 0 {
            return self.ticks_left;
        }
        // Lengths that change, the same for both sides: from the time that is left
        let now = 1 + (self.ticks_left.wrapping_mul(2_654_435_761) >> 7) % self.slice;
        now.min(self.ticks_left)
    }
    fn add_ticks(&mut self, ticks: u64) {
        self.ticks_left = self.ticks_left.saturating_sub(ticks);
    }
}

/// What neither register has on the ARM11 is lost in translated code.
pub const CPSR_KEPT: u32 = !0x00F0_0000;
pub const FPSCR_KEPT: u32 = 0xFFF7_009F;

/// With a log of writes, nobody may write by the table of pages on his own: all goes through the runtime.
struct Unread;
impl WriteLog for Unread {
    fn before_write(&self, _: PAddr, _: u32) {}
    fn view_made_writable(&self, _: *const u8, _: *mut u8, _: usize, _: usize) {}
}

const DATA: std::ops::Range<u32> = DATA_BASE..DATA_BASE + DATA_SIZE + PAGE_SIZE;

/// The guest's memory: the code, and the data in pages of the linear heap.
pub struct Memory {
    mem: Arc<GuestMemory>,
    pub space: AddressSpace,
    pub monitor: Arc<ExclusiveMonitor>,
    next: u32,
}

impl Memory {
    pub fn new(mode: Mode) -> Self {
        let mem = GuestMemory::new(true).expect("memory for the guest");
        let table = PageTable::new();
        // Before anything is mapped, or it does not show what the renderer takes.
        mem.register_table(&table);
        let space = mem.space(&table);
        space.map(VAddr(DATA_BASE), DATA_SIZE + PAGE_SIZE, PAddr(DATA_BASE - LINEAR_HEAP_VADDR + FCRAM_PADDR));
        match mode {
            Mode::Callbacks => mem.set_write_log(Some(Arc::new(Unread))),
            Mode::ViewFaults => {
                // Page 1 is read where it is and written through the runtime (a page the renderer has a copy of), page 2
                // is not reached at all (one that it is about to write).
                let page = |n: u32| PAddr(DATA_BASE - LINEAR_HEAP_VADDR + FCRAM_PADDR + n * PAGE_SIZE);
                mem.mark(page(1), PAGE_SIZE, PageMark::Cached, true);
                mem.mark(page(1), PAGE_SIZE, PageMark::Readable, true);
                mem.mark(page(2), PAGE_SIZE, PageMark::Cached, true);
                mem.mark(page(2), PAGE_SIZE, PageMark::Shut, true);
            }
            Mode::PageTable | Mode::View => {}
        }
        Self { mem, space, monitor: Arc::new(ExclusiveMonitor::new(1)), next: FIRST_FREE }
    }
    /// Memory of its own for more pages of the guest.
    pub fn map(&mut self, at: u32, len: u32) {
        let len = len.next_multiple_of(PAGE_SIZE);
        self.space.map(VAddr(at), len, PAddr(self.next));
        self.next += len;
    }
    pub fn write(&self, at: u32, bytes: &[u8]) {
        self.space.write_block(VAddr(at), bytes);
    }
    pub fn read(&self, at: u32, len: usize) -> Vec<u8> {
        let mut bytes = vec![0; len];
        self.space.read_block(VAddr(at), &mut bytes);
        bytes
    }
}

/// Whether main memory apart from data and code is the same. Programs reach it at the addresses of Luma's alias, and what
/// one leaves there the next ones find.
pub fn same_elsewhere(a: &Memory, b: &Memory) -> bool {
    const CHUNK: u32 = 1 << 20;
    let [mut one, mut two] = [vec![0; CHUNK as usize], vec![0; CHUNK as usize]];
    let end = a.next.max(b.next);
    let mut chunks = (FCRAM_PADDR..FCRAM_PADDR + FCRAM_N3DS_SIZE).step_by(CHUNK as usize);
    chunks.all(|at| {
        for (memory, out) in [(a, &mut one), (b, &mut two)] {
            memory.mem.phys(PAddr(at), CHUNK).expect("main memory").copy_to(0, out);
            if at == FCRAM_PADDR + DATA_BASE - LINEAR_HEAP_VADDR {
                out[..(DATA_SIZE + PAGE_SIZE) as usize].fill(0);
            }
        }
        (FIRST_FREE..end).contains(&at) || one == two
    })
}
/// Physical: half of main memory is behind the data for whatever else there is.
const FIRST_FREE: u32 = FCRAM_PADDR + 0x400_0000;

/// What the translators ask about the program.
#[derive(Clone, Copy)]
struct FuzzGuest<'a> {
    inner: &'a dyn Guest,
    space: &'a AddressSpace,
    options: &'a JitOptions,
    /// Where nothing writes.
    code: &'a [std::ops::Range<u32>],
    folded: &'a AtomicU64,
}
impl Guest for FuzzGuest<'_> {
    fn read_code(&self, addr: VAddr) -> Option<u32> {
        // Two recompilers would each have its own idea of when code that changes is looked at again.
        if DATA.contains(&addr.0) { None } else { self.inner.read_code(addr) }
    }
    fn read_only_word(&self, addr: VAddr) -> Option<u32> {
        let fold = self.options.fold && self.code.iter().any(|range| range.contains(&addr.0));
        if !fold {
            return None;
        }
        self.folded.fetch_add(1, Relaxed);
        self.space.try_read(addr)
    }
    fn is_known(&self, location: Location) -> bool {
        self.inner.is_known(location)
    }
    fn is_checked(&self, pc: VAddr) -> bool {
        self.options.checked || self.inner.is_checked(pc)
    }
}

/// By all of its entries, with the words that it was made from
type AheadRegions = HashMap<Location, Arc<(Arc<Region>, Vec<u32>)>>;

/// Code translated ahead.
#[derive(Default)]
struct Ahead {
    regions: AheadRegions,
    taken: u64,
    stale: u64,
    missed: u64,
}

/// A copy of the program, which may not be what is in memory.
struct Copy<'a> {
    read: &'a dyn Fn(u32) -> Option<u32>,
    fold: bool,
    known: &'a AheadRegions,
}
impl Guest for Copy<'_> {
    fn read_code(&self, addr: VAddr) -> Option<u32> {
        (self.read)(addr.0)
    }
    fn read_only_word(&self, addr: VAddr) -> Option<u32> {
        if self.fold { (self.read)(addr.0) } else { None }
    }
    fn is_known(&self, location: Location) -> bool {
        self.known.contains_key(&location)
    }
    fn is_checked(&self, _: VAddr) -> bool {
        false
    }
}

fn words_of(region: &Region, read: &dyn Fn(u32) -> Option<u32>) -> Option<Vec<u32>> {
    let addresses = region.guest_ranges.iter().flat_map(|(first, last)| (first.0 & !3..=last.0).step_by(4));
    addresses.map(read).collect()
}

impl Ahead {
    fn translate(&mut self, config: &Config, fold: bool, location: Location, read: &dyn Fn(u32) -> Option<u32>) {
        if self.regions.contains_key(&location) {
            return;
        }
        let copy = Copy { read, fold, known: &self.regions };
        let Some(region) = jit_direct::translate(config, &copy, location) else { return };
        let words = words_of(&region, read).unwrap_or_default();
        let entries: Vec<_> = region.entries.iter().map(|(entry, _)| *entry).collect();
        let kept = Arc::new((Arc::new(region), words));
        for entry in entries {
            self.regions.entry(entry).or_insert_with(|| kept.clone());
        }
    }
    /// What there is for a location, if it is made from what is in memory now.
    fn find(&mut self, location: Location, guest: &dyn Guest) -> Option<Arc<Region>> {
        let Some(kept) = self.regions.get(&location) else {
            self.missed += 1;
            return None;
        };
        let (region, words) = &**kept;
        let checked = |(_, origin): &(u32, Origin)| matches!(origin, Origin::Instruction(pc) if guest.is_checked(*pc));
        let same = words_of(region, &|at| guest.read_code(VAddr(at))).is_some_and(|now| now == *words);
        if !same || region.origins.iter().any(checked) {
            self.stale += 1;
            return None;
        }
        self.taken += 1;
        Some(region.clone())
    }
}

/// Any free place for each value, up to where it is used last.
fn anywhere(block: &IrBlock, rng: &mut Rng) -> Vec<Place> {
    let mut last: Vec<usize> = (0..block.insts.len()).collect();
    for (at, inst) in block.insts.iter().enumerate() {
        for arg in inst.args {
            if let Some(Operand::Value(value)) = arg {
                last[value.0 as usize] = at;
            }
        }
    }
    let mut ends: Vec<Vec<usize>> = vec![Vec::new(); last.len()];
    for (value, &at) in last.iter().enumerate() {
        ends[at].push(value);
    }
    let mut free: Vec<Place> =
        (0..6).map(Place::X).chain((3..8).map(Place::V)).chain((0..64).map(Place::Spill)).collect();
    let mut places: Vec<Place> = Vec::with_capacity(last.len());
    for ended in ends {
        places.push(free.swap_remove(rng.up_to(free.len().min(12) as u32 - 1) as usize));
        // Behind the instruction only: a result may not take the place of an argument before that was read.
        free.extend(ended.into_iter().map(|value| places[value]));
    }
    places
}

pub struct Recompiler {
    pub runtime: JitRuntime,
    pub options: JitOptions,
    mode: Mode,
    ahead: Ahead,
    rng: Rng,
    /// How often a word was said to be a constant, to show that some were made.
    folded: AtomicU64,
}

/// (Apart from [`Recompiler`], whose runtime is running.)
fn translate(
    asked: FuzzGuest<'_>,
    mode: Mode,
    ahead: &mut Ahead,
    rng: &mut Rng,
    cx: &TranslateContext<'_>,
    location: Location,
) -> Translated {
    let (guest, options) = (asked, asked.options);
    let config = options.config(cx.config);
    let fastmem = cx.fastmem && mode.has_view();
    let direct = fastmem && !options.ir;
    if direct && !(options.mixed && rng.chance(50)) {
        if options.ahead
            && let Some(region) = ahead.find(location, &guest)
        {
            return Translated::together(location, region, &guest, |target| ahead.find(target, &guest));
        }
        if let Some(region) = jit_direct::translate(&config, &guest, location) {
            return Translated::Direct(region);
        }
    }
    // Where it is told of a view, the front end leaves to the direct translator what that can do.
    let front = TranslateContext { config: &config, guest: &guest, fastmem: direct && !options.mixed, ..*cx };
    let mut block = jit_thumb::translate(&front, location);
    let back = TranslateContext { fastmem: fastmem && !options.slow, ..front };
    let made = if options.passes {
        let constants = jit_ir::optimize_for(&back, &mut block);
        Block { constants, ..jit_ops::emit(&back, &block) }
    } else {
        jit_ops::emit_placed(&back, &block, &anywhere(&block, rng))
    };
    if options.stored
        && let Some(bytes) = stored::store(location, &made, &config, &guest)
    {
        let restored = stored::restore(location, &bytes, &back).expect("it was stored a moment ago");
        assert!(restored == made, "a block changed by being stored: {made:?} against {restored:?}");
        return Translated::Ir(restored);
    }
    Translated::Ir(made)
}

pub enum Engine {
    Reference(RefInterpreter),
    Fast(FastInterpreter),
    Jit(Box<Recompiler>),
    Core(JitCore),
}

/// Any number but 0: without one nothing is kept or translated ahead.
const TITLE: u64 = 1;

/// One side: an engine and its own memory.
pub struct Machine {
    pub memory: Memory,
    pub engine: Engine,
    pub env: Env,
    pub state: CpuState,
    /// Where nothing writes, or what comes of the program is for nobody to say.
    pub code: Vec<std::ops::Range<u32>>,
    /// The bytes that were written where no memory is.
    stray: Arc<Mutex<BTreeSet<u32>>>,
    /// Some programs are run a second time from their start. By then a [`JitCore`] has code that was kept of the first
    /// time and that its thread made meanwhile. The other side does the same, as a program finds what it left in memory.
    pub twice: bool,
}

/// What a run came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub state: CpuState,
    /// Where it stopped, if it did before its time was up.
    pub stopped_at: Option<u32>,
    pub calls: u32,
    pub call_sum: u32,
    pub stray: BTreeSet<u32>,
    pub data: Vec<u8>,
    /// The program wrote into its own code. Which of the two runs then is a matter of caches.
    pub wrote_code: bool,
    /// Why the other side may come to something else: the interpreter does this as the C++ does, and not as the processor.
    pub excuse: Option<&'static str>,
    /// What the same program came to just before, if it was run twice.
    pub first: Option<Box<Outcome>>,
}

/// Which program it is, and what of it is made up differently each time.
pub struct Run<'a> {
    pub start: &'a CpuState,
    pub data: &'a [u8],
    pub time: u64,
    pub rng: Rng,
}

pub const CODE_BYTES: usize = 16 << 20;

impl Machine {
    /// `None`: the recompiler does not run on this host.
    pub fn new(kind: &EngineKind, mode: Mode) -> Option<Self> {
        let memory = Memory::new(mode);
        let engine = match kind {
            EngineKind::Reference => Engine::Reference(RefInterpreter::new()),
            EngineKind::Fast => Engine::Fast(FastInterpreter::new()),
            EngineKind::Core { folder } => Engine::Core(JitCore::new(folder.clone())?.for_title(TITLE)),
            EngineKind::Jit(options) => {
                assert!(
                    !mode.has_view() || !JIT_RUNS || memory.space.host_view().is_some(),
                    "no view of the guest's memory"
                );
                let mut runtime = JitRuntime::new(CODE_BYTES)?;
                runtime.tune(options.tuning());
                Engine::Jit(Box::new(Recompiler {
                    runtime,
                    options: options.clone(),
                    mode,
                    ahead: Ahead::default(),
                    rng: Rng(0),
                    folded: AtomicU64::new(0),
                }))
            }
        };
        let stray = Arc::new(Mutex::new(BTreeSet::new()));
        let written = stray.clone();
        memory.space.set_watch_handler(Some(Arc::new(move |at: VAddr, len, kind| {
            if kind == AccessKind::Write {
                written.lock().unwrap().extend((0..len).map(|n| at.0.wrapping_add(n)));
            }
        })));
        let env = Env { monitor: Some(memory.monitor.clone()), ..Env::default() };
        Some(Self { memory, engine, env, state: CpuState::default(), code: Vec::new(), stray, twice: false })
    }

    /// Has the memory for programs that are made up.
    pub fn for_programs(mut self) -> Self {
        self.memory.map(CODE_BASE, CODE_SIZE);
        self.code.push(CODE_BASE..CODE_BASE + CODE_SIZE);
        self
    }
    pub fn for_corpus(mut self, corpus: &Corpus) -> Self {
        for (page, words) in corpus.pages() {
            self.memory.map(page, PAGE_SIZE);
            self.memory.write(page, bytemuck::cast_slice(&words));
            match self.code.last_mut() {
                Some(before) if before.end == page => before.end += PAGE_SIZE,
                _ => self.code.push(page..page + PAGE_SIZE),
            }
        }
        for area in self.code.clone() {
            self.announce(area, true);
        }
        if let Engine::Jit(jit) = &mut self.engine
            && jit.options.ahead
        {
            // Its entries translated ahead in the order of the file, as the list of a title is worked through, before any
            // of it runs (pieces that are known then end others).
            jit.runtime.use_space(&self.memory.space);
            let config = jit.options.config(&direct_config(&self.memory.space));
            let read = |at: u32| corpus.words.get(&(at & !3)).copied();
            for &entry in &corpus.entries {
                for fpscr in [0x0300_0000, 0] {
                    let location = Location::new(VAddr(entry), USER, fpscr);
                    jit.ahead.translate(&config, jit.options.fold, location, &read);
                }
            }
        }
        self
    }

    /// The kernel says that code was loaded, whereupon the thread of a [`JitCore`] has something to do.
    pub fn announce(&mut self, area: std::ops::Range<u32>, read_only: bool) {
        if let Engine::Core(core) = &mut self.engine {
            core.code_loaded(&self.memory.space, VAddr(area.start), area.end - area.start, read_only, true);
        }
    }
    /// There are other data now, and what an engine made of those of the last program is not to be taken. The interpreters
    /// forget all: stepped through, they keep a block for each address, which with a game's code would never end.
    fn forget_data(&mut self) {
        match &mut self.engine {
            Engine::Reference(_) | Engine::Fast(_) => self.clear_code(),
            Engine::Core(core) => core.invalidate_code(VAddr(DATA.start), DATA.end - DATA.start),
            // It takes no code from data.
            Engine::Jit(_) => {}
        }
    }
    /// Whether a [`JitCore`] has run data as code since its code was cleared, which the recompilers here do not.
    pub fn has_run_data(&self) -> bool {
        let Engine::Core(core) = &self.engine else { return false };
        let mut pieces = Vec::new();
        core.dump_block_locations(0, &mut pieces).expect("a list in memory");
        let locations =
            std::str::from_utf8(&pieces).expect("numbers").lines().filter_map(|line| line.split(' ').nth(3));
        locations
            .map(|location| Location(u64::from_str_radix(location, 16).expect("a location")))
            .any(|location| DATA.contains(&location.pc().0))
    }

    pub fn clear_code(&mut self) {
        match &mut self.engine {
            Engine::Reference(core) => core.clear_code(),
            Engine::Fast(core) => core.clear_code(),
            Engine::Jit(jit) => jit.runtime.clear(),
            Engine::Core(core) => core.clear_code(),
        }
    }
    /// Another program is there.
    pub fn load(&mut self, image: &[u8]) {
        self.memory.write(CODE_BASE, image);
    }
    /// The recompiler is told of the new program, in one way or the other.
    fn forget(&mut self, rng: &mut Rng) {
        match &mut self.engine {
            Engine::Core(_) => {
                // Without the first of these the thread mostly goes on with its copy of an earlier program.
                match &mut self.engine {
                    Engine::Core(core) if rng.chance(60) => core.invalidate_code(VAddr(CODE_BASE), CODE_SIZE),
                    _ => self.clear_code(),
                }
                self.announce(CODE_BASE..CODE_BASE + CODE_SIZE, rng.chance(80));
            }
            Engine::Jit(jit) if rng.chance(60) => jit.runtime.invalidate(VAddr(CODE_BASE), CODE_SIZE),
            _ => self.clear_code(),
        }
    }

    /// Some of the program is translated ahead, now and then from a copy that is not what will be in memory, and what was
    /// translated of the program before is mostly still there: code of something else at the same addresses, which must
    /// not be taken.
    fn translate_ahead(&mut self, image: &[u8], length: u32, start: &CpuState, rng: &mut Rng) {
        let Engine::Jit(jit) = &mut self.engine else { return };
        if !jit.options.ahead {
            return;
        }
        if rng.chance(30) {
            jit.ahead.regions.clear();
        }
        let mut copy: Vec<u32> = bytemuck::pod_collect_to_vec(image);
        let last = (length / 4).max(1) - 1;
        if rng.chance(20) {
            copy[rng.up_to(last) as usize] ^= 1 << rng.up_to(27);
        }
        let config = jit.options.config(&direct_config(&self.memory.space));
        let read = |at: u32| copy.get(at.wrapping_sub(CODE_BASE) as usize / 4).copied();
        for i in 0..rng.up_to(6) {
            let pc = if i == 0 && rng.chance(70) { CODE_BASE } else { CODE_BASE + 4 * rng.up_to(last) };
            let location = Location::new(VAddr(pc), start.ctx.cpsr, start.ctx.fpscr);
            jit.ahead.translate(&config, jit.options.fold, location, &read);
        }
    }

    /// Runs a made up program from its start.
    pub fn run_program(&mut self, program: &Program, run: &Run<'_>) -> Outcome {
        self.forget_data();
        let image = program.image();
        let mut rng = run.rng.clone();
        let again = self.twice && rng.chance(50);
        let first = again.then(|| self.run_image(program, &image, run, &mut rng));
        let mut outcome = self.run_image(program, &image, run, &mut rng);
        if let Some(first) = first {
            outcome.wrote_code |= first.wrote_code;
            outcome.excuse = first.excuse.or(outcome.excuse);
            outcome.first = Some(Box::new(first));
        }
        outcome
    }
    fn run_image(&mut self, program: &Program, image: &[u8], run: &Run<'_>, rng: &mut Rng) -> Outcome {
        self.load(image);
        self.forget(rng);
        self.translate_ahead(image, program.code.len() as u32 * program.size(), run.start, rng);
        let mut outcome = self.run(run);
        outcome.wrote_code = self.memory.read(CODE_BASE, image.len()) != image;
        outcome
    }

    /// Runs what is in memory. Code that was translated before is still good.
    pub fn run_corpus(&mut self, corpus: &Corpus, run: &Run<'_>) -> Outcome {
        self.forget_data();
        let mut outcome = self.run(run);
        for (page, words) in corpus.pages() {
            let words: &[u8] = bytemuck::cast_slice(&words);
            if self.memory.read(page, words.len()) != words {
                outcome.wrote_code = true;
                self.memory.write(page, words);
            }
        }
        if outcome.wrote_code {
            self.clear_code();
        }
        outcome
    }

    fn run(&mut self, run: &Run<'_>) -> Outcome {
        self.memory.write(DATA_BASE, run.data);
        self.memory.monitor.clear_all();
        self.stray.lock().unwrap().clear();
        self.state = *run.start;
        (self.env.ticks_left, self.env.calls, self.env.call_sum) = (run.time, 0, 0);
        if let Engine::Jit(jit) = &mut self.engine {
            jit.rng = run.rng.clone();
        }
        let (stopped_at, excuse) = self.go();
        let mut state = self.state;
        state.ctx.cpsr &= CPSR_KEPT;
        state.ctx.fpscr &= FPSCR_KEPT;
        Outcome {
            state,
            stopped_at,
            calls: self.env.calls,
            call_sum: self.env.call_sum,
            stray: std::mem::take(&mut self.stray.lock().unwrap()),
            data: self.memory.read(DATA_BASE, run.data.len()),
            wrote_code: false,
            excuse,
            first: None,
        }
    }

    /// Runs from the state that is there until it stops or `ticks_left` is 0. Where it stopped, and [`Outcome::excuse`].
    pub fn go(&mut self) -> (Option<u32>, Option<&'static str>) {
        if let Engine::Reference(_) = &self.engine {
            return self.step_through();
        }
        while self.env.ticks_left > 0 {
            match self.slice() {
                // It waits for its time to be up where no code is, instead of saying so.
                Halt::SliceEnd | Halt::Reschedule if matches!(self.engine, Engine::Fast(_)) => {
                    let pc = self.state.ctx.r[15];
                    if !self.memory.space.is_mapped(VAddr(pc), 1) {
                        return (Some(pc), None);
                    }
                }
                Halt::SliceEnd | Halt::Reschedule => {}
                Halt::Fault { pc } => return (Some(pc.0), None),
                Halt::Breakpoint => return (Some(self.state.ctx.r[15]), None),
            }
        }
        (None, None)
    }

    /// One call of the engine.
    pub fn slice(&mut self) -> Halt {
        let Self { memory: Memory { space, monitor, .. }, engine, env, state, code, .. } = self;
        let mut cx = RunContext { core: 0, space, monitor, env };
        match engine {
            Engine::Reference(core) => core.run(state, &mut cx),
            Engine::Fast(core) => core.run(state, &mut cx),
            Engine::Core(core) => core.run(state, &mut cx),
            Engine::Jit(jit) => {
                let Recompiler { runtime, options, mode, ahead, rng, folded } = &mut **jit;
                runtime.run(state, &mut cx, &mut |cx, location| {
                    let guest = FuzzGuest { inner: cx.guest, space: cx.space, options, code, folded };
                    translate(guest, *mode, ahead, rng, cx, location)
                })
            }
        }
    }

    fn step_through(&mut self) -> (Option<u32>, Option<&'static str>) {
        let Self { memory: Memory { space, monitor, .. }, engine, env, state, .. } = self;
        let Engine::Reference(core) = engine else { unreachable!("asked before") };
        let mut excuse = None;
        while env.ticks_left > 0 {
            let before = *state;
            let halt = core.step(state, &mut RunContext { core: 0, space, monitor, env });
            let went_on = !matches!(halt, Halt::Fault { .. });
            excuse = excuse.or_else(|| excuse_of(&before, state, space, went_on));
            match halt {
                Halt::SliceEnd | Halt::Reschedule => {}
                Halt::Fault { pc } => return (Some(pc.0), excuse),
                Halt::Breakpoint => return (Some(state.ctx.r[15]), excuse),
            }
        }
        (None, excuse)
    }

    /// Everything the entry leads to, translated and put in place before any of it runs. How many pieces those are; what
    /// the direct translator has no code for is made when it is come to.
    pub fn place_all(&mut self, entry: Location) -> usize {
        let Self { memory: Memory { space, .. }, engine: Engine::Jit(jit), code, .. } = self else { return 0 };
        jit.runtime.use_space(space);
        let config = jit.options.config(&direct_config(space));
        let (mut next, mut placed) = (vec![entry], 0);
        while let Some(location) = next.pop() {
            if jit.runtime.contains(location) {
                continue;
            }
            let inner = &Unplaced { space, runtime: &jit.runtime };
            let guest = FuzzGuest { inner, space, options: &jit.options, code, folded: &jit.folded };
            let Some(region) = jit_direct::translate(&config, &guest, location) else { continue };
            next.extend(region.links.iter().map(|link| link.target));
            jit.runtime.insert(location, Translated::Direct(region));
            placed += 1;
        }
        placed
    }

    /// For the end of a report.
    pub fn figures(&self) -> String {
        let Engine::Jit(jit) = &self.engine else { return String::new() };
        let mut text = format!("  {:?}\n", jit.runtime.counters());
        let Ahead { taken, stale, missed, .. } = jit.ahead;
        if jit.options.ahead {
            text += &format!("  translated ahead: {taken} taken, {stale} stale, {missed} not there\n");
        }
        let folded = jit.folded.load(Relaxed);
        if folded != 0 {
            text += &format!("  {folded} loads were made constants\n");
        }
        text
    }
}

pub const USER: u32 = 0x10;
pub const JIT_RUNS: bool = cfg!(all(target_arch = "aarch64", unix));

/// Code and what there is of it in a runtime that does not run.
struct Unplaced<'a> {
    space: &'a AddressSpace,
    runtime: &'a JitRuntime,
}
impl Guest for Unplaced<'_> {
    fn read_code(&self, addr: VAddr) -> Option<u32> {
        self.space.try_read(addr)
    }
    fn read_only_word(&self, _: VAddr) -> Option<u32> {
        None
    }
    fn is_known(&self, location: Location) -> bool {
        self.runtime.contains(location)
    }
    fn is_checked(&self, _: VAddr) -> bool {
        false
    }
}

/// What the runtime sets the direct translator up with, for who translates without it.
pub fn direct_config(space: &AddressSpace) -> Config {
    use cal3ds_cpu::jit_runtime::state::State;
    Config {
        layout: State::layout(),
        thread_words: State::THREAD_WORDS,
        guard_size: space.host_view().map_or(8 << 30, |view| view.guard as u64),
        ..Config::default()
    }
}

// Where the interpreter is not the processor

/// Data, that something jumped to
const UNDEFINED: &str = "an instruction whose result nobody defines";

/// Why another engine may do something else than the interpreter with the instruction it has just done.
fn excuse_of(before: &CpuState, after: &CpuState, space: &AddressSpace, went_on: bool) -> Option<&'static str> {
    let pc = before.ctx.r[15];
    // (Not by `try_read` of an address where nothing is, which is told to those who watch.)
    if !space.is_mapped(VAddr(pc & !3), 4) {
        // The kernel's half of the addresses, where Luma has all of the memory once more
        return went_on.then_some("code that is not in the program's half of the addresses");
    }
    if DATA.contains(&pc) {
        return Some("data that is run as code, and may change itself");
    }
    if before.ctx.cpsr & 0x20 != 0 {
        let half = space.read::<u16>(VAddr(pc & !1)) as u32;
        let is_call = |at: u32| space.read::<u32>(VAddr(at)) & 0xF800_F800 == 0xF800_F000;
        let pc = pc & !1;
        // What an ARMv6 has not at all, or not as the interpreters have it (`cbz`, `it`, hints): push and pop to them.
        let is_known = encoding_of(half, true)
            .is_some_and(|row| row.kind == Kind::Console || matches!(row.name, "SVC" | "BLX_reg" | "BKPT" | "UDF"));
        let is_defined = is_known && is_defined_thumb(half);
        if went_on && !(is_defined || is_call(pc) || is_call(pc.wrapping_sub(2))) {
            return Some(UNDEFINED);
        }
        let target = match half >> 8 {
            0x47 => before.ctx.r[(half >> 3 & 15) as usize],
            0xBD => space.read(VAddr(before.ctx.r[13].wrapping_add(4 * (half & 0xFF).count_ones()))),
            _ => 0,
        };
        return (target & 3 == 2).then_some("a jump to half an instruction");
    }
    let word: u32 = space.read(VAddr(pc & !3));
    if went_on && !is_defined(word) {
        return Some(UNDEFINED);
    }
    let name = encoding_of(word, false)?.name;
    // A jump of `mov` and the like to where no instruction of ARM is: it goes to Thumb code in the recompiler, as in the
    // C++, but not on an ARMv6.
    let is_sum = word >> 26 & 3 == 0 && word >> 12 & 15 == 15 && !matches!(name, "BX" | "MSR_reg" | "MSR_imm");
    match jump_target(before, word, name, space).unwrap_or(0) & 3 {
        // `mov` and the like go to Thumb code in the recompiler, as in the C++, but not on an ARMv6.
        1 | 3 if is_sum => return Some("a jump of data processing to an odd address"),
        2 => return Some("a jump to half an instruction"),
        _ => {}
    }
    if matches!(name, "VMSR") && after.ctx.fpscr & !FPSCR_KEPT != 0 {
        return Some("bits of FPSCR that the console does not have");
    }
    let is_arithmetic = word >> 24 & 15 == 14 && word & 0x10 == 0 && word >> 9 & 7 == 5;
    if !is_arithmetic {
        return None;
    }
    let modes = Fpscr::new(before.ctx.fpscr);
    let bank = if word & 0x100 != 0 { 4 } else { 8 };
    if modes.vector_len() * modes.stride().unwrap_or(9) > if modes.vector_len() == 1 { 1 } else { bank } {
        return Some("vectors that do not fit into a bank");
    }
    if modes.vector_len() > 1 && word & 0x100 != 0 && word & (1 << 22 | 1 << 7 | 1 << 5) != 0 {
        // The interpreter has their banks among the first sixteen.
        return Some("vectors of the doubles that the console does not have");
    }
    if matches!(name, "VMOV_reg" | "VABS" | "VNEG") {
        return None;
    }
    let directed = before.ctx.fpscr >> 22 & 3 != 0;
    if directed && matches!(name, "VNMUL" | "VNMLA" | "VNMLS") {
        return Some("a product that is negated before it is rounded");
    }
    if !directed && word & 1 << 7 == 0 && matches!(name, "VCVT_to_u32" | "VCVT_to_s32") {
        return Some("a half that is rounded to a whole number");
    }
    let field = |four: u32, one: u32| (word >> four & 15, word >> one & 1);
    let [d, n, m] = [field(12, 22), field(16, 7), field(0, 5)];
    let is_double = word & 0x100 != 0;
    // (With bits 20, 21 and 23 the field of `n` is a part of the operation.) Whole numbers are neither.
    let (operands, result): (&[_], _) = match name {
        "VCVT_from_int" => (&[], Some(d)),
        "VCVT_to_u32" | "VCVT_to_s32" => (&[m], None),
        "VCVT_f_to_f" => (&[m], Some(d)),
        _ if word >> 20 & 11 == 11 => (&[d, m], Some(d)),
        _ => (&[d, n, m], Some(d)),
    };
    let result_is_double = is_double != (name == "VCVT_f_to_f");
    let special = |state: &CpuState, (four, one): (u32, u32), is_double: bool| {
        // All that a vector may go through, where there are vectors.
        let (first, last) = if modes.vector_len() > 1 { (0, 7) } else { (0, 0) };
        let single = (four << 1 | one) as usize;
        let double = (one << 4 | four) as usize;
        (first..=last).any(|n| {
            let single = if last == 0 { single } else { single & !7 | n };
            let double = if last == 0 { double } else { double & !3 | n & 3 };
            if is_double {
                let [low, high] = [state.ctx.fpr[double * 2], state.ctx.fpr[double * 2 + 1]];
                is_special(high, 11, high << 12 != 0 || low != 0)
            } else {
                is_special(state.ctx.fpr[single], 8, state.ctx.fpr[single] << 9 != 0)
            }
        })
    };
    let of_operands = operands.iter().any(|&register| special(before, register, is_double));
    if of_operands || result.is_some_and(|d| special(after, d, result_is_double)) {
        return Some("a NaN or a number that is not normal");
    }
    // Too small for a normal number: +0 on the console and in the interpreter, a zero with its sign on the host.
    const UNDERFLOW: u32 = 1 << 3;
    let is_zero = |(four, one): (u32, u32)| {
        let register = if result_is_double { (one << 4 | four) * 2 + 1 } else { four << 1 | one };
        after.ctx.fpr[register as usize] << 1 == 0
    };
    if before.ctx.fpscr & 1 << 24 != 0
        && after.ctx.fpscr & UNDERFLOW != 0
        && (before.ctx.fpscr & UNDERFLOW == 0 || result.is_some_and(is_zero))
    {
        return Some("a result that is flushed to zero");
    }
    None
}

/// The value that an instruction takes for the PC, before anything is made of its lowest bits.
fn jump_target(before: &CpuState, word: u32, name: &str, space: &AddressSpace) -> Option<u32> {
    let r = &before.ctx.r;
    let base = r[(word >> 16 & 15) as usize];
    if name == "BX" {
        return Some(r[(word & 15) as usize]);
    }
    // (With the lowest bits of the address, as all engines do it.)
    let at = |at: u32| space.is_mapped(VAddr(at), 4).then(|| space.read(VAddr(at)));
    if word >> 25 & 7 == 4 && word >> 20 & 1 != 0 && word >> 15 & 1 != 0 {
        // Of a list, the PC is at the highest address.
        let size = 4 * (word & 0xFFFF).count_ones();
        return at(match word >> 23 & 3 {
            0 => base,
            1 => base.wrapping_add(size - 4),
            2 => base.wrapping_sub(4),
            _ => base.wrapping_add(size),
        });
    }
    if word >> 27 != 0 && word >> 26 & 3 > 1 || word >> 12 & 15 != 15 || matches!(name, "MSR_reg" | "MSR_imm" | "NOP") {
        return None;
    }
    // The same instruction with another register for the result, that it does not use, on a state of its own.
    let used = [16, 8, 0].map(|field| word >> field & 15);
    let other = (0..13).find(|r| !used.contains(r))?;
    let word = word & !0xF000 | other << 12;
    if encoding_of(word, false).is_none_or(|row| row.name.replace("_lit", "_imm") != name.replace("_lit", "_imm"))
        || word >> 26 & 3 == 1 && word >> 20 & 1 == 0
    {
        return None;
    }
    let (mut state, mut env) = (*before, Env { ticks_left: 9, ..Env::default() });
    let monitor = ExclusiveMonitor::new(1);
    let mut cx = RunContext { core: 0, space, monitor: &monitor, env: &mut env };
    ref_exec::execute(&decode_arm(word), &mut state, &mut cx);
    // (Not carried out: nothing was jumped to.)
    let went = before.ctx.r[other as usize] != state.ctx.r[other as usize];
    went.then_some(state.ctx.r[other as usize])
}

/// Whether it is a NaN or denormal, by its upper word.
fn is_special(high: u32, exponent_bits: u32, has_fraction: bool) -> bool {
    let exponent = high << 1 >> (32 - exponent_bits);
    has_fraction && (exponent == 0 || exponent == (1 << exponent_bits) - 1)
}
