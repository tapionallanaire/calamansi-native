// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-glue-ahead`: JIT core glue, translation ahead of time on a worker thread, per-title persistent lists.
//!
//! Puts the parts of the JIT together. Ported from `src/core/arm/dynarmic` of azahar-rf (Copyright Citra / Azahar
//! Emulator Project contributors) and from the fork of dynarmic (0BSD) it uses.
//!
//! - [`store`]: translations that wait to be asked for.
//! - [`ahead`]: the thread that makes them, and what it goes by.
//! - [`list`]: where a title's code begins, from one session to the next.
//! - [`kept_blocks`]: blocks of `jit_ops` on disk.
//! - [`figures`], [`watch`]: what profiling builds write to the log.
//!
//! # What the backend has to do
//!
//! - All cores of a console run on one recompiler: make one [`JitCore`] and give each core a clone. What is said to one
//!   of them (code that changed, Run-Ahead) is said to all; saying it to each does no harm.
//! - [`JitCore::for_title`] before the first run, or nothing is kept or translated ahead.
//! - [`CpuCore::code_loaded`] for each area of a process that holds its code or the constants loaded with it, once it is
//!   mapped and filled: at the start of a process, after a module was loaded, and after a state was, for it makes new page
//!   tables. The same area again is passed over. Loads from an area that is `read_only` become constants, so that is for
//!   those that **the process cannot write** (`VmaState::Code` without `perm::WRITE`).
//! - After that, [`CpuCore::invalidate_code`] for whatever is patched there. A range of whole pages may also mean that the
//!   process can write there now, or that a module is gone, so nothing is made of its words any more until it is
//!   announced again: first all of `Kernel::code_changes`, then `code_loaded` for the areas there are.

mod ahead;
mod figures;
mod kept_blocks;
mod list;
mod store;
#[cfg(test)]
mod tests;
mod watch;

pub use watch::{note_watched_write, set_debug_watch};

use crate::jit_asm::Location;
use crate::jit_direct::{self, Config, Guest, Origin, Region};
use crate::jit_ir::{self, IrBlock};
use crate::jit_runtime::{Block, Counters, JitRuntime, TranslateContext, Translated, Tuning, difference, stored};
use crate::{CpuCore, RunContext, jit_ops, jit_thumb};
use ahead::AheadTranslation;
use cal3ds_api::regions::{PAGE_MASK, PAGE_SIZE};
use cal3ds_api::{CpuState, Halt, VAddr};
use cal3ds_common::files::{self, HostFile, OpenMode};
use cal3ds_common::logging::trace_markers::trace_detail;
use cal3ds_common::logging::{Experiment, PROFILING, diagnostics};
use cal3ds_mem::{AddressSpace, PageTable};
use figures::Figures;
use kept_blocks::KeptBlocks;
use parking_lot::{Mutex, MutexGuard};
use std::io::{self, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Weak};
use std::time::Instant;
use store::Kept;

/// What dynarmic takes for each core. It is only used as it is needed.
const CODE_BYTES: usize = 128 << 20;
/// Whether [`watch`] is looked at. The tests do that in any build.
const WATCHES: bool = PROFILING || cfg!(test);

/// `ARM_Dynarmic`: the runtime and translators per process, translation ahead of time on workers and the
/// code cache on disk.
///
/// A clone is another core of the same console: they run in turns and share the code.
#[derive(Clone)]
pub struct JitCore(Arc<Mutex<Glue>>);

struct Glue {
    processes: Vec<Process>,
    /// In `processes`: the one that ran last.
    current: usize,
    /// Made to see whether this host runs it, and for the first process.
    spare: Option<JitRuntime>,
    title: Title,
    run_ahead: bool,
    options: Options,
    figures: Figures,
}

/// Code is made for one page table. Setting the one that is set already costs nothing: this happens at every switch
/// between the emulated cores, which mostly run threads of one process.
struct Process {
    table: Weak<PageTable>,
    runtime: JitRuntime,
    areas: Areas,
    /// Where else code is.
    written: Areas,
    /// Which translations of the store are of use to it, see [`store::Store::configure`].
    kind: Option<u32>,
    /// What of the runtime's counters is in the store's figures.
    counted: Counters,
}

/// What is kept for a title.
#[derive(Default)]
struct Title {
    program_id: u64,
    /// With the lists and the code of all titles.
    folder: Option<PathBuf>,
    /// Whether the two below were made, if they are to be.
    opened: bool,
    blocks: Option<KeptBlocks>,
    ahead: Option<AheadTranslation>,
}

impl Title {
    /// Once there is an address space: whether the host shows it as one makes for other code.
    fn open(&mut self, space: &AddressSpace) {
        if self.opened || self.program_id == 0 {
            return;
        }
        self.opened = true;
        if Experiment::NoJitCodeCache.on() {
            return;
        }
        let has_view = space.host_view().is_some();
        self.blocks = self.folder.as_deref().map(|folder| KeptBlocks::open(folder, self.program_id, has_view));
        if has_view && !Experiment::NoAheadTranslation.on() {
            self.ahead = Some(AheadTranslation::new(self.folder.as_deref(), self.program_id));
        }
    }
    fn flush(&mut self) {
        if let Some(blocks) = &mut self.blocks {
            blocks.flush();
        }
        if let Some(ahead) = &self.ahead {
            ahead.flush();
        }
    }
}

/// Memory of a process: first address and the one after the last. They do not overlap.
#[derive(Default)]
struct Areas(Vec<Range<u32>>);

impl Areas {
    /// `false` if it was there already.
    fn add(&mut self, area: Range<u32>) -> bool {
        if area.is_empty() || self.0.contains(&area) {
            return false;
        }
        self.cut(area.clone());
        self.0.push(area);
        true
    }
    fn cut(&mut self, gone: Range<u32>) {
        let parts = |area: &Range<u32>| {
            [area.start..area.end.min(gone.start), area.start.max(gone.end)..area.end]
                .into_iter()
                .filter(|p| !p.is_empty())
        };
        self.0 = self.0.iter().flat_map(parts).collect();
    }
    /// The one that has all of the word.
    fn of_word(&self, addr: u32) -> Option<&Range<u32>> {
        self.0.iter().find(|area| area.contains(&addr) && area.end - addr >= 4)
    }
}

/// For finding a fault: parts of translation left out, and what is taken of what was translated ahead.
#[derive(Clone, Debug, PartialEq)]
struct Options {
    /// The bits of [`Experiment::TranslationWithout`].
    without: u32,
    /// Only pieces whose entry lies there are taken,
    take: std::ops::RangeInclusive<u32>,
    /// none along with the one that was asked for,
    alone: bool,
    /// and each is translated again to compare.
    verify: bool,
    /// [`Experiment::CountGuestInstructions`]: every instruction takes one tick.
    count: bool,
    /// [`Experiment::PreciseMemoryHalts`]: every block goes back to the dispatcher.
    unlinked: bool,
}

impl Options {
    fn read() -> Self {
        let take = diagnostics::property("debug.azahar.ahead_take").filter(|take| PROFILING && !take.is_empty());
        let mut options = Self::parse(Experiment::TranslationWithout.bits() / 256, take.as_deref().unwrap_or(""));
        options.count = Experiment::CountGuestInstructions.on();
        options.unlinked = Experiment::PreciseMemoryHalts.on();
        if take.is_some() {
            log::info!("Code translated ahead: {options:X?}");
        }
        options
    }
    /// `take` is "FIRST-LAST" (hexadecimal), "alone", "verify" or several of them.
    fn parse(without: u32, take: &str) -> Self {
        let number = |text: &str| {
            let text = text.trim_start();
            let text = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
            let end = text.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(text.len());
            u32::from_str_radix(&text[..end], 16).unwrap_or(0)
        };
        let range = take.split_once('-').map_or(0..=u32::MAX, |(first, last)| number(first)..=number(last));
        let (alone, verify) = (take.contains("alone"), take.contains("verify"));
        Self { without, take: range, alone, verify, count: false, unlinked: false }
    }
    /// Whether code is of use only to who asked for this: it is all made by the IR, as the time a region takes and
    /// how its blocks go to each other are for the direct translator to say. None of it is kept, or taken from there.
    fn special_code(&self) -> bool {
        self.count || self.unlinked
    }
    /// Of what the runtime says.
    fn config(&self, runtime: &Config) -> Config {
        let with = |bit: u32| self.without & bit == 0;
        Config {
            literal_constants: with(2),
            literal_addresses: with(4),
            merge_time: with(8),
            cold_apart: with(16),
            ..runtime.clone()
        }
    }
}

impl JitCore {
    /// `cache` is the folder of the translated code on disk (`jit` in the cache folder of the C++). `None` where the JIT
    /// does not run.
    pub fn new(cache: Option<PathBuf>) -> Option<Self> {
        let options = Options::read();
        let spare = new_runtime(&options)?;
        Some(Self(Arc::new(Mutex::new(Glue {
            processes: Vec::new(),
            current: 0,
            spare: Some(spare),
            title: Title { folder: cache, ..Title::default() },
            run_ahead: false,
            options,
            figures: Figures::default(),
        }))))
    }
    /// Code is kept, and translated ahead, for this title. Not for 0, which programs without a number have.
    pub fn for_title(self, program_id: u64) -> Self {
        let mut glue = self.glue();
        if glue.title.program_id != program_id {
            let folder = glue.title.folder.take();
            // The old one is in its files before the new one reads any.
            glue.title = Title::default();
            glue.title = Title { program_id, folder, ..Title::default() };
            glue.processes.iter_mut().for_each(|process| process.kind = None);
        }
        drop(glue);
        self
    }

    fn glue(&self) -> MutexGuard<'_, Glue> {
        // Nobody waits for it: the cores run in turns, on one thread.
        self.0.try_lock().expect("the recompiler is asked for something while it runs")
    }
}

fn new_runtime(options: &Options) -> Option<JitRuntime> {
    let mut runtime = JitRuntime::new(CODE_BYTES)?;
    runtime.tune(Tuning { host_returns: options.without & 1 == 0, ..Tuning::default() });
    Some(runtime)
}

impl Glue {
    /// Makes the process of the address space the current one.
    fn select(&mut self, space: &AddressSpace) -> &mut Process {
        // Not only for a new process: the title may have been named after this one was made.
        self.title.open(space);
        let is_its = |process: &Process| process.table.as_ptr() == Arc::as_ptr(&space.table);
        if !self.processes.get(self.current).is_some_and(is_its) {
            self.current = self.processes.iter().position(is_its).unwrap_or_else(|| self.add_process(space));
        }
        &mut self.processes[self.current]
    }
    fn add_process(&mut self, space: &AddressSpace) -> usize {
        // Those that have ended.
        self.processes.retain(|process| process.table.strong_count() != 0);
        let runtime = self.spare.take().or_else(|| new_runtime(&self.options)).or_else(|| {
            log::warn!("no memory for the code of one more process: that of the others goes");
            self.processes.clear();
            new_runtime(&self.options)
        });
        self.processes.push(Process {
            table: Arc::downgrade(&space.table),
            runtime: runtime.expect("no memory for translated code"),
            areas: Areas::default(),
            written: Areas::default(),
            kind: None,
            counted: Counters::default(),
        });
        self.processes.len() - 1
    }

    fn enter(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>, step: bool) -> Halt {
        self.select(cx.space);
        let Self { processes, current, title, run_ahead, options, figures, .. } = self;
        let Process { runtime, areas, written, kind, counted, .. } = &mut processes[*current];
        let mut translate = |cx: &TranslateContext<'_>, location: Location| {
            Translation { title, areas, written, kind, options, run_ahead: *run_ahead }.make(cx, location)
        };
        let mut enter = |cx: &mut RunContext<'_>| match step {
            true => {
                let halt = runtime.step(state, cx, &mut translate);
                if WATCHES && watch::is_on(cx.space) {
                    watch::report(state, cx.space, [areas, written]);
                }
                halt
            }
            false if WATCHES && watch::is_on(cx.space) => {
                watch::run(state, cx, [areas, written], |state, cx| runtime.run(state, cx, &mut translate))
            }
            false => runtime.run(state, cx, &mut translate),
        };
        let halt = if PROFILING { figures.measure(cx, enter) } else { enter(cx) };
        let counters = runtime.counters();
        if counters != *counted {
            if let Some(ahead) = &title.ahead {
                let figures = &ahead.store.figures;
                figures.faults.fetch_add(counters.faults - counted.faults, Relaxed);
                figures.checked.fetch_add(counters.checked - counted.checked, Relaxed);
                figures.not_open.fetch_add(counters.not_open - counted.not_open, Relaxed);
            }
            *counted = counters;
        }
        halt
    }
}

impl CpuCore for JitCore {
    fn run(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        let _trace = trace_detail("ARM::Run");
        let mut glue = self.glue();
        if !cx.env.debugging() {
            return glue.enter(state, cx, false);
        }
        // Translated code does not look for breakpoints: instruction by instruction, then.
        loop {
            if cx.env.breakpoint(VAddr(state.ctx.r[15])) {
                return Halt::Breakpoint;
            }
            if cx.env.ticks_left() == 0 {
                return Halt::SliceEnd;
            }
            match glue.enter(state, cx, true) {
                Halt::SliceEnd => {}
                halt => return halt,
            }
        }
    }
    fn step(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        self.glue().enter(state, cx, true)
    }
    /// In all processes, as nobody says whose code it is.
    fn invalidate_code(&mut self, addr: VAddr, len: u32) {
        let everything = (addr.0, len) == (0, u32::MAX);
        let whole_pages = len != 0 && (addr.0 | len) & PAGE_MASK == 0;
        for process in &mut self.glue().processes {
            process.runtime.invalidate(addr, len);
            if whole_pages && !everything {
                process.areas.cut(addr.0..addr.0.saturating_add(len));
                process.written.cut(addr.0..addr.0.saturating_add(len));
            }
        }
    }
    fn clear_code(&mut self) {
        let mut glue = self.glue();
        glue.processes.iter_mut().for_each(|process| process.runtime.clear());
        glue.title.flush();
    }
    fn switch_process(&mut self, _process_id: u32, space: &AddressSpace) {
        self.glue().select(space);
    }
    fn code_loaded(&mut self, space: &AddressSpace, addr: VAddr, len: u32, read_only: bool, _executable: bool) {
        let glue = &mut *self.glue();
        let area = addr.0..addr.0.saturating_add(len & !3);
        let process = glue.select(space);
        let (areas, others) = if read_only {
            (&mut process.areas, &mut process.written)
        } else {
            (&mut process.written, &mut process.areas)
        };
        others.cut(area.clone());
        if areas.add(area.clone())
            && let Some(ahead) = &mut glue.title.ahead
        {
            ahead.begin(space, area, read_only);
        }
    }
    /// While it is on nothing is taken from what is kept or was translated ahead, and nothing is added.
    fn set_run_ahead(&mut self, on: bool) -> bool {
        let mut glue = self.glue();
        if std::mem::replace(&mut glue.run_ahead, on) == on {
            return false;
        }
        glue.processes.iter_mut().for_each(|process| process.runtime.clear());
        !glue.processes.is_empty()
    }
    fn dump_block_locations(&self, core: usize, out: &mut dyn io::Write) -> io::Result<()> {
        for process in &self.glue().processes {
            for (location, address, code, _) in process.runtime.pieces() {
                writeln!(out, "{core:x} {address:x} {:x} {:x}", code.len() * 4, location.0)?;
            }
        }
        Ok(())
    }
    /// For each block "RBLK", the core, the address, the location, the bytes of code and the number of origins, then the
    /// origins (offset and guest address) and the code. Bit 0 of an address: what a block does at its end, after that
    /// instruction. Bit 1: code of no instruction.
    fn dump_translated_code(&self, core: usize, out: &mut dyn io::Write) -> io::Result<()> {
        for process in &self.glue().processes {
            for (location, address, code, origins) in process.runtime.pieces() {
                out.write_all(b"RBLK")?;
                out.write_all(&(core as u32).to_le_bytes())?;
                out.write_all(&(address as u64).to_le_bytes())?;
                out.write_all(&location.0.to_le_bytes())?;
                let mut words = vec![code.len() as u32 * 4, origins.len() as u32];
                for &(offset, origin) in origins {
                    let pc = match origin {
                        Origin::Instruction(pc) => pc.0,
                        Origin::BlockEnd(pc) => pc.0 | 1,
                        Origin::Cold => 2,
                    };
                    words.extend([offset, pc]);
                }
                words.extend(code);
                out.write_all(&words.into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>())?;
            }
        }
        Ok(())
    }
}

/// What the translators are told of the program, with the memory of it that nothing writes.
struct GlueGuest<'a> {
    inner: &'a dyn Guest,
    areas: &'a Areas,
}

impl Guest for GlueGuest<'_> {
    fn read_code(&self, addr: VAddr) -> Option<u32> {
        self.inner.read_code(addr)
    }
    /// The word is of the process's code or of the constants loaded with it, in memory the process cannot write. Nothing
    /// else: memory the system writes and the process only reads (the shared page with the clock, the configuration block,
    /// a block shared with a service) is read-only to the game and changes all the same.
    fn read_only_word(&self, addr: VAddr) -> Option<u32> {
        self.areas.of_word(addr.0).and_then(|_| self.inner.read_code(addr))
    }
    fn is_known(&self, location: Location) -> bool {
        self.inner.is_known(location)
    }
    fn is_checked(&self, pc: VAddr) -> bool {
        self.inner.is_checked(pc)
    }
}

/// Whether the guest's memory holds these words.
fn holds(space: &AddressSpace, mut at: u32, mut words: &[u32]) -> bool {
    while !words.is_empty() {
        let offset = at & PAGE_MASK;
        let (here, rest) = words.split_at(words.len().min(((PAGE_SIZE - offset) / 4) as usize));
        let page = space.table.ptrs[(at / PAGE_SIZE) as usize].load(Relaxed);
        let same = if page.is_null() {
            let addresses = (at..).step_by(4);
            here.iter().zip(addresses).all(|(word, at)| space.try_read(VAddr(at)) == Some(*word))
        } else {
            // SAFETY: the pointer of a page is good for the page, and the words end with it at the latest.
            let first = unsafe { page.add(offset as usize) }.cast::<u32>();
            here.iter().enumerate().all(|(n, word)| unsafe { first.add(n).read() } == *word)
        };
        if !same {
            return false;
        }
        at = at.wrapping_add(here.len() as u32 * 4);
        words = rest;
    }
    true
}

/// Whether an access of its instructions has faulted often. The runtime notes the instruction also for what a block does
/// at its end.
fn is_checked(region: &Region, guest: &dyn Guest) -> bool {
    region.origins.iter().any(|(_, origin)| match origin {
        Origin::Instruction(pc) | Origin::BlockEnd(pc) => guest.is_checked(*pc),
        Origin::Cold => false,
    })
}

/// Of one piece of code that the runtime asks for.
struct Translation<'a> {
    title: &'a mut Title,
    areas: &'a Areas,
    written: &'a Areas,
    kind: &'a mut Option<u32>,
    options: &'a Options,
    run_ahead: bool,
}

impl Translation<'_> {
    /// From what can be translated directly to what is kept on disk to what goes through the IR.
    fn make(&mut self, cx: &TranslateContext<'_>, location: Location) -> Translated {
        let config = self.options.config(cx.config);
        let guest = GlueGuest { inner: cx.guest, areas: self.areas };
        let cx = TranslateContext { config: &config, guest: &guest, ..*cx };
        let special = self.options.special_code();
        if cx.fastmem
            && !special
            && let Some(translated) = self.direct(&cx, location)
        {
            return translated;
        }

        // (Blocks of a single step are a debugger's.)
        let mut kept = self.title.blocks.as_mut().filter(|_| !self.run_ahead && !special && !location.single_step());
        if let Some(blocks) = &mut kept {
            let mut index = 0;
            while let Some(bytes) = blocks.lookup(location, index) {
                let block = stored::restore(location, bytes, &cx);
                if let Some(block) =
                    block.filter(|block| block.constants.iter().all(|at| self.areas.of_word(at.0).is_some()))
                {
                    return Translated::Ir(block);
                }
                index += 1;
            }
        }

        // (Where it is told of a view, the front end leaves to the direct translator what that can do.)
        let mut block = jit_thumb::translate(&TranslateContext { fastmem: cx.fastmem && !special, ..cx }, location);
        if self.options.count {
            block.ticks = instructions_in(&block, &guest);
        }
        let constants = jit_ir::optimize_for(&cx, &mut block);
        let mut made = Block { constants, ..jit_ops::emit(&cx, &block) };
        if self.options.unlinked {
            unlink(&mut made);
        }
        if PROFILING {
            figures::note_hints(
                &guest,
                location,
                made.guest.iter().map(|&(addr, len)| addr.0..addr.0.saturating_add(len)),
            );
        }
        if let Some(blocks) = kept
            && let Some(bytes) = stored::store(location, &made, &config, &guest)
        {
            blocks.store(location, &bytes);
        }
        Translated::Ir(made)
    }

    fn direct(&mut self, cx: &TranslateContext<'_>, location: Location) -> Option<Translated> {
        let guest = cx.guest;
        let note_hints = |region: &Region| {
            if PROFILING {
                figures::note_hints(guest, location, region.guest_code.iter().map(|(first, end)| first.0..end.0));
            }
        };
        let Some(ahead) = self.title.ahead.as_mut().filter(|_| !self.run_ahead) else {
            return jit_direct::translate(cx.config, guest, location).inspect(note_hints).map(Translated::Direct);
        };
        let kind = *self.kind.get_or_insert_with(|| ahead.configure(cx.config));
        let (store, options, areas) = (ahead.store.clone(), self.options, self.areas);
        // What is kept of a location, if it is what is in memory.
        let find = |location: Location| -> Option<Arc<Region>> {
            let found = store.find(location, kind).filter(|_| options.take.contains(&location.pc().0))?;
            let is_there = found.matches(|at, words| holds(cx.space, at, words))
                && found.region.read_only_words.iter().all(|at| areas.of_word(at.0).is_some());
            if !is_there {
                store.figures.stale.fetch_add(1, Relaxed);
                store.drop_region(&found);
                return None;
            }
            if is_checked(&found.region, guest) {
                return None;
            }
            if options.verify {
                verify(cx, location, &found.region, |other| store.find(other, kind).is_some());
            }
            Some(found.region.clone())
        };

        let region = match find(location) {
            Some(region) => {
                store.figures.taken.fetch_add(1, Relaxed);
                region
            }
            None => {
                let start = Instant::now();
                let Some(region) = jit_direct::translate(cx.config, guest, location) else {
                    store.figures.refused.fetch_add(1, Relaxed);
                    return None;
                };
                note_hints(&region);
                let kept = Arc::new(Kept::new(region, |at| guest.read_code(VAddr(at))));
                store.figures.missed.fetch_add(1, Relaxed);
                store.figures.translating_ns.fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
                let region = kept.region.clone();
                if !is_checked(&region, guest) {
                    store.keep(kept, kind);
                }
                let of = |areas: &Areas, read_only| Some((areas.of_word(location.pc().0)?.clone(), read_only));
                ahead.note_on_demand(cx.space, of(self.areas, true).or_else(|| of(self.written, false)), location);
                region
            }
        };
        if self.options.alone {
            return Some(Translated::Together(vec![(location, region)]));
        }
        // And what it leads to, as far as there is code for that.
        let start = Instant::now();
        let all = Translated::together(location, region, guest, find);
        if let Translated::Together(all) = &all {
            store.figures.along.fetch_add(all.len() as u64 - 1, Relaxed);
        }
        store.figures.finding_ns.fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
        Some(all)
    }
}

/// How many of the guest's instructions a block has. (What it costs where its condition does not hold is their number
/// already.)
fn instructions_in(block: &IrBlock, guest: &dyn Guest) -> u32 {
    let bytes: u32 = block.guest.iter().map(|(_, len)| len).sum();
    if !block.location.thumb() {
        return bytes / 4;
    }
    // Only its last one can have two halfwords: they are branches, and what begins like one and is none ends it too.
    let end = block.location.pc().0.wrapping_add(bytes);
    let is_long = bytes >= 4 && {
        let at = end.wrapping_sub(4);
        guest.read_code(VAddr(at & !3)).is_some_and(|word| word >> ((at & 2) * 8) & 0xF800 == 0xF000)
    };
    bytes / 2 - u32::from(is_long)
}

/// Every way out of the block goes to the dispatcher, which looks whether the time is up.
fn unlink(block: &mut Block) {
    const NOP: u32 = 0xD503_201F;
    for link in block.links.drain(..) {
        block.code[link.offset as usize / 4] = NOP;
    }
}

/// Translates what was translated ahead again, and says in the log how the two differ. Returns that for the tests.
fn verify(
    cx: &TranslateContext<'_>,
    location: Location,
    taken: &Region,
    is_known: impl Fn(Location) -> bool,
) -> Option<String> {
    struct AsAhead<'a, F>(&'a dyn Guest, F);
    impl<F: Fn(Location) -> bool> Guest for AsAhead<'_, F> {
        fn read_code(&self, addr: VAddr) -> Option<u32> {
            self.0.read_code(addr)
        }
        fn read_only_word(&self, addr: VAddr) -> Option<u32> {
            self.0.read_only_word(addr)
        }
        fn is_known(&self, location: Location) -> bool {
            self.1(location)
        }
        fn is_checked(&self, _: VAddr) -> bool {
            false
        }
    }
    let difference = match jit_direct::translate(cx.config, &AsAhead(cx.guest, is_known), location) {
        None => Some("not translated now".into()),
        Some(now) => difference(taken, &now),
    };
    match &difference {
        None => log::info!("Translated ahead and taken at {:08X}: the same now", location.pc().0),
        Some(difference) => log::warn!("Translated ahead and taken at {:08X}: {difference}", location.pc().0),
    }
    difference
}

/// Writes a file beside the one that is there, which stays what it is until this one is complete. Each record in these
/// files has a check of its own, so nobody waits for the storage to have it: that can take many seconds on a phone.
fn write_beside(path: &Path, parts: [&[u8]; 2]) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        files::create_dir_all(folder)?;
    }
    let beside = beside(path);
    let mut file = HostFile::open(&beside, OpenMode::Write)?;
    for part in parts {
        file.write_all(part)?;
    }
    drop(file);
    files::rename(&beside, path).or_else(|_| {
        // (Not every kind of storage replaces what is there.)
        files::delete(path)?;
        files::rename(&beside, path)
    })
}
fn beside(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".new");
    name.into()
}
