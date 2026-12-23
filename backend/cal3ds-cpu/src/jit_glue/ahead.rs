// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-glue-ahead`: has a title's code translated before it runs, on a thread of its own.
//!
//! What ran in earlier sessions comes first, which a small file per title says, and then what that leads to.
//!
//! The thread works on a copy of the title's code, so it needs nothing of the emulated system, and whatever it makes is
//! compared with what is in memory where it is used. Nothing that goes wrong here, an old file, a file of something else,
//! code that has changed, can do more harm than having been done in vain.

use super::list::{CodeList, Entry, read_stored_code};
use super::store::Store;
use crate::jit_asm::Location;
use crate::jit_direct::Config;
use cal3ds_api::VAddr;
use cal3ds_common::host::{ThreadRole, set_low_priority, set_thread_role};
use cal3ds_mem::AddressSpace;
use parking_lot::{Condvar, Mutex};
use std::collections::{HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How far what is translated runs ahead of what ran,
const MOST_LEADS: u32 = 3;
/// and how much code that may come to.
const MOST_LED_TO_BYTES: usize = 4 << 20;
const WRITE_INTERVAL: Duration = Duration::from_secs(10);
const LOG_INTERVAL: Duration = Duration::from_secs(5);
/// A stretch of memory that has changed is not copied again before this long.
const COPY_INTERVAL: Duration = Duration::from_secs(2);
/// How long the thread works before it looks at what else is wanted of it.
const BURST: Duration = Duration::from_millis(5);

/// A stretch of the title's memory, as it was.
pub struct CodeCopy {
    base: u32,
    end: u32,
    words: Vec<u32>,
    /// The title cannot write there, so a word is a constant.
    read_only: bool,
    taken: Instant,
}

impl CodeCopy {
    pub fn new(base: u32, words: Vec<u32>, read_only: bool) -> Self {
        Self { base, end: base + words.len() as u32 * 4, words, read_only, taken: Instant::now() }
    }
    /// The area is that of whole words.
    fn take(space: &AddressSpace, area: Range<u32>, read_only: bool) -> Self {
        let mut words = vec![0u32; area.len() / 4];
        space.read_block(VAddr(area.start), bytemuck::cast_slice_mut(&mut words));
        Self::new(area.start, words, read_only)
    }
    fn overlaps(&self, other: &Self) -> bool {
        self.base < other.end && other.base < self.end
    }
    fn index(&self, addr: u32) -> Option<usize> {
        (self.base..self.end).contains(&addr).then(|| (addr - self.base) as usize / 4)
    }
}

/// What the thread has of the title's memory, and which of the words have been translated.
#[derive(Default)]
pub struct Copies(Vec<(Arc<CodeCopy>, Vec<bool>)>);

impl Copies {
    pub fn add(&mut self, copy: Arc<CodeCopy>) {
        self.0.retain(|(other, _)| !other.overlaps(&copy));
        let covered = vec![false; copy.words.len()];
        self.0.push((copy, covered));
    }
    pub fn read(&self, addr: u32) -> Option<u32> {
        self.0.iter().find_map(|(copy, _)| Some(copy.words[copy.index(addr)?]))
    }
    pub fn read_constant(&self, addr: u32) -> Option<u32> {
        self.0.iter().filter(|(copy, _)| copy.read_only).find_map(|(copy, _)| Some(copy.words[copy.index(addr)?]))
    }
    fn is_covered(&self, addr: u32) -> bool {
        self.0.iter().find_map(|(copy, covered)| Some(covered[copy.index(addr)?])).unwrap_or(false)
    }
    fn cover(&mut self, code: Range<u32>) {
        for (copy, covered) in &mut self.0 {
            if let Some(first) = copy.index(code.start)
                && code.end <= copy.end
            {
                covered[first..first + code.len() / 4].fill(true);
            }
        }
    }
}

enum Request {
    /// There is a new copy,
    Copy(Arc<CodeCopy>),
    /// or code was asked for there.
    OnDemand(Entry),
}

#[derive(Default)]
struct Wanted {
    requests: VecDeque<Request>,
    flush: bool,
    /// Translating is possible now.
    configured: bool,
    stop: bool,
}

#[derive(Default)]
struct Shared {
    wanted: Mutex<Wanted>,
    wake: Condvar,
}

impl Shared {
    fn want(&self, change: impl FnOnce(&mut Wanted)) {
        change(&mut self.wanted.lock());
        self.wake.notify_one();
    }
}

/// The side of the thread that runs the emulated system.
pub struct AheadTranslation {
    pub store: Arc<Store>,
    shared: Arc<Shared>,
    /// What was copied last of each place.
    copied: Vec<Arc<CodeCopy>>,
    thread: Option<JoinHandle<()>>,
}

impl AheadTranslation {
    /// Without a folder nothing is known of earlier sessions, and nothing is left for later ones.
    pub fn new(folder: Option<&Path>, program_id: u64) -> Self {
        let (store, shared) = (Arc::new(Store::default()), Arc::new(Shared::default()));
        let folder = folder.map(Path::to_owned);
        let thread = std::thread::Builder::new().name("TranslateAhead".into()).spawn({
            let (store, shared) = (store.clone(), shared.clone());
            move || Worker::new(store, folder, program_id).work(&shared)
        });
        let thread = thread.inspect_err(|error| log::error!("nothing is translated ahead: {error}")).ok();
        Self { store, shared, copied: Vec::new(), thread }
    }

    /// Before the first translation is looked for. See [`Store::configure`].
    pub fn configure(&self, config: &Config) -> u32 {
        let kind = self.store.configure(config);
        self.shared.want(|wanted| wanted.configured = true);
        kind
    }

    /// Code was loaded and is about to run.
    pub fn begin(&mut self, space: &AddressSpace, area: Range<u32>, read_only: bool) {
        let copy = self.copy(space, area, read_only);
        self.shared.want(|wanted| wanted.requests.push_back(Request::Copy(copy)));
    }
    fn copy(&mut self, space: &AddressSpace, area: Range<u32>, read_only: bool) -> Arc<CodeCopy> {
        let copy = Arc::new(CodeCopy::take(space, area, read_only));
        self.copied.retain(|other| !other.overlaps(&copy));
        self.copied.push(copy.clone());
        copy
    }

    /// Code was translated there because it was asked for. `area` is what it is in, and
    /// whether that is read-only.
    pub fn note_on_demand(&mut self, space: &AddressSpace, area: Option<(Range<u32>, bool)>, location: Location) {
        let pc = location.pc();
        let (Some((area, read_only)), Some(first_word)) = (area, space.try_read(pc)) else { return };
        // Is it part of what was copied, and as it was then?
        let known = self.copied.iter().find_map(|copy| Some((copy, copy.words[copy.index(pc.0)?])));
        let copy_it = known.is_none_or(|(copy, word)| word != first_word && copy.taken.elapsed() >= COPY_INTERVAL);
        let copy = copy_it.then(|| self.copy(space, area, read_only));
        self.shared.want(|wanted| {
            wanted.requests.extend(copy.map(Request::Copy));
            wanted.requests.push_back(Request::OnDemand(Entry { location, first_word }));
        });
    }

    #[cfg(test)]
    pub fn copies(&self) -> usize {
        self.copied.len()
    }

    /// Puts what is new into the file, soon.
    pub fn flush(&self) {
        self.shared.want(|wanted| wanted.flush = true);
    }
}

impl Drop for AheadTranslation {
    /// Ends the thread, which puts what is new into the file.
    fn drop(&mut self) {
        self.shared.want(|wanted| wanted.stop = true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join(); // A panic was already reported by the thread.
        }
    }
}

/// What comes after something that ran, and how far after it.
struct Lead {
    location: Location,
    depth: u32,
}

/// The thread's side.
struct Worker {
    store: Arc<Store>,
    copies: Copies,
    /// What the title is known to run, in the order it was run.
    list: CodeList,
    /// Where else code begins that may have run: only good for where no code was translated.
    guesses: Vec<Entry>,
    /// What of them is still to be gone through for the copy that came last.
    next_entry: usize,
    next_guess: usize,
    leads: VecDeque<Lead>,
    led_to: HashSet<Location>,
    led_to_bytes: usize,
    last_write: Instant,
    activity: Activity,
}

impl Worker {
    fn new(store: Arc<Store>, folder: Option<PathBuf>, program_id: u64) -> Self {
        let list = CodeList::load(folder.as_deref(), program_id);
        let guesses = folder.filter(|_| list.entries().is_empty());
        Self {
            store,
            copies: Copies::default(),
            guesses: guesses.map_or(Vec::new(), |folder| read_stored_code(&folder, program_id)),
            list,
            next_entry: 0,
            next_guess: 0,
            leads: VecDeque::new(),
            led_to: HashSet::new(),
            led_to_bytes: 0,
            last_write: Instant::now(),
            activity: Activity::default(),
        }
    }

    fn work(mut self, shared: &Shared) {
        set_thread_role("TranslateAhead", ThreadRole::Emulation);
        let mut urgent = true;
        loop {
            let wanted = std::mem::take(&mut *shared.wanted.lock());
            if wanted.stop {
                for request in wanted.requests {
                    if let Request::OnDemand(entry) = request {
                        self.list.add(entry);
                    }
                }
                return self.write_out(true);
            }
            for request in wanted.requests {
                self.take_request(request);
            }
            self.write_out(wanted.flush);
            self.activity.log(&self.store, self.list.entries().len());

            // What the title is known to run is wanted soon, mostly while it starts. What may come after something new is
            // not: everything else comes first.
            let known_left = self.next_entry < self.list.entries().len() || self.next_guess < self.guesses.len();
            if std::mem::replace(&mut urgent, known_left) != known_left {
                set_low_priority(!urgent);
            }

            let start = Instant::now();
            let mut did_something = false;
            while start.elapsed() < BURST && self.do_one() {
                did_something = true;
            }
            self.activity.worked += start.elapsed();
            if !did_something {
                let mut wanted = shared.wanted.lock();
                let nothing = |w: &mut Wanted| w.requests.is_empty() && !(w.flush || w.configured || w.stop);
                shared.wake.wait_while_for(&mut wanted, nothing, Duration::from_secs(2));
            }
        }
    }

    fn take_request(&mut self, request: Request) {
        match request {
            Request::Copy(copy) => {
                self.copies.add(copy);
                // Everything that is known is gone through again: it may be in what is new.
                (self.next_entry, self.next_guess) = (0, 0);
            }
            Request::OnDemand(entry) => {
                self.list.add(entry);
                // It is translated by now, and something new: what it leads to may be next.
                self.follow_up(entry.location, 0);
            }
        }
    }

    /// Does one thing. `false` if there is nothing to do.
    fn do_one(&mut self) -> bool {
        // Nothing can be translated before there is somebody to say how.
        if self.copies.0.is_empty() || !self.store.is_ready() {
            return false;
        }
        let is_there = |copies: &Copies, entry: &Entry| copies.read(entry.location.pc().0) == Some(entry.first_word);
        while let Some(&entry) = self.list.entries().get(self.next_entry) {
            self.next_entry += 1;
            if is_there(&self.copies, &entry) {
                self.translate(entry.location);
                return true;
            }
        }
        while let Some(&entry) = self.guesses.get(self.next_guess) {
            self.next_guess += 1;
            if is_there(&self.copies, &entry) && !self.copies.is_covered(entry.location.pc().0) {
                if self.translate(entry.location).is_some() {
                    self.list.add(entry);
                }
                return true;
            }
        }
        if self.led_to_bytes >= MOST_LED_TO_BYTES {
            self.leads.clear();
        }
        let Some(Lead { location, depth }) = self.leads.pop_front() else { return false };
        self.led_to_bytes += self.translate(location).unwrap_or(0);
        if depth < MOST_LEADS {
            self.follow_up(location, depth);
        }
        true
    }

    fn follow_up(&mut self, location: Location, depth: u32) {
        for target in self.store.leads_to(location) {
            let to = location.with_pc(target);
            if target.0 & 3 == 0 && self.copies.read(target.0).is_some() && self.led_to.insert(to) {
                self.leads.push_back(Lead { location: to, depth: depth + 1 });
            }
        }
    }

    /// How many bytes of code that made, if any.
    fn translate(&mut self, location: Location) -> Option<usize> {
        let made = self.store.translate(location, &self.copies)?;
        self.activity.made += 1;
        self.activity.instructions += made.instructions;
        made.code.into_iter().for_each(|code| self.copies.cover(code));
        Some(made.host_bytes)
    }

    fn write_out(&mut self, now: bool) {
        if self.list.has_news() && (now || self.last_write.elapsed() >= WRITE_INTERVAL) {
            self.last_write = Instant::now();
            self.list.write();
        }
    }
}

/// What happened since the last line in the log.
struct Activity {
    since: Instant,
    made: usize,
    instructions: usize,
    worked: Duration,
    /// The figures of the store then.
    before: [u64; 8],
}

impl Default for Activity {
    fn default() -> Self {
        Self { since: Instant::now(), made: 0, instructions: 0, worked: Duration::ZERO, before: [0; 8] }
    }
}

impl Activity {
    fn log(&mut self, store: &Store, places_known: usize) {
        if self.since.elapsed() < LOG_INTERVAL {
            return;
        }
        let f = &store.figures;
        let all: [&AtomicU64; 8] =
            [&f.taken, &f.along, &f.missed, &f.stale, &f.faults, &f.not_open, &f.translating_ns, &f.finding_ns];
        let now = all.map(|figure| figure.load(Relaxed));
        let new: [u64; 8] = std::array::from_fn(|n| now[n] - self.before[n]);
        let [taken, along, missed, stale, faults, not_open, translating, finding] = new;
        if self.made != 0 || taken + missed + faults != 0 {
            let (ms, size) = (|ns: u64| ns as f64 / 1e6, store.size());
            log::info!(
                "Code in the last 5 s: {} pieces ({} instructions) translated ahead in {} ms, {taken} taken from there and \
                 {along} along with them, {missed} translated when they were needed ({stale} of them had changed): {:.1} ms \
                 to translate, {:.1} ms to look for what goes with them; {faults} accesses faulted, {} look first, {not_open} \
                 found their page shut. Ahead: {} pieces, {} places, {} KB; {places_known} places known",
                self.made,
                self.instructions,
                self.worked.as_millis(),
                ms(translating),
                ms(finding),
                f.checked.load(Relaxed),
                size.regions,
                size.locations,
                size.host_bytes / 1024,
            );
        }
        *self = Self { before: now, ..Self::default() };
    }
}

#[cfg(test)]
mod tests;
