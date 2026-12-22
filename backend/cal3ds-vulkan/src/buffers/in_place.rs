// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-scheduler`: which pages of guest memory draws may read where they are (`vk_in_place_policy`).
//!
//! The GPU reads when it gets to a command, which is later than the game issued it. What the game writes anew in the
//! meantime the GPU would see as it is then, so only data that is left alone is read in place:
//!
//! - A page is first watched for [`CALM_FRAMES`] frames while it is still copied. If nothing writes it, it is read in
//!   place, and `settle` is called once.
//! - A write to a watched page ends that. It has to wait for the last draw that reads the page. The page is tried anew
//!   after [`RETRY_FRAMES`], and after twice as long each time it fails.
//! - A page that is read too often the long way (loads of a watched page take it) is given up too.

use cal3ds_api::PAddr;
use cal3ds_api::regions::{FCRAM_N3DS_SIZE, FCRAM_PADDR, PAGE_BITS, VRAM_PADDR, VRAM_SIZE};
use std::ops::RangeInclusive;
use std::time::Duration;

/// The memories that vertex and index data can be in, one after the other in the table.
const FCRAM_PAGES: u32 = FCRAM_N3DS_SIZE >> PAGE_BITS;
const VRAM_PAGES: u32 = VRAM_SIZE >> PAGE_BITS;
const PAGE_SIZE: u32 = 1 << PAGE_BITS;

/// Frames a page has to be drawn from without being written before it is read in place. Half a second: what the game
/// writes every frame, or every other, is seen at once.
const CALM_FRAMES: u16 = 30;
/// Frames a page is left alone after it was written or read too much: two seconds the first time, twice as long each
/// time after that, up to four minutes.
const RETRY_FRAMES: u32 = 120;
const MAX_FAILURES: u8 = 8;
/// Reads the long way within `READ_WINDOW` frames after which a page is given up.
const READ_LIMIT: u16 = 16;
const READ_WINDOW: u32 = 64;
/// How many frames a line in the log is about.
const REPORT_FRAMES: u32 = 600;

/// Has memory watched, or no longer.
pub type Mark = Box<dyn FnMut(PAddr, u32, bool) + Send>;
/// Called for a page that is read in place from now on.
pub type Settle = Box<dyn FnMut(PAddr, u32) + Send>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    /// Not drawn from yet.
    #[default]
    Unknown,
    /// Watched. Its data is copied until it has been left alone long enough.
    Trial,
    /// Watched. Its data is read where it is.
    InPlace,
    /// Written or read too often while it was watched: copied, and tried anew later.
    Copied,
}
#[derive(Clone, Copy, Default)]
struct Page {
    /// Tick of the last draw that reads it in place.
    last_use: u64,
    /// `Trial`: the last frame it was drawn from.
    frame: u32,
    /// `Copied`: the frame from which it is tried anew.
    retry: u32,
    /// The stretch of frames that `reads` belongs to.
    read_window: u32,
    /// `Trial`: frames it was drawn from since it is watched.
    calm: u16,
    reads: u16,
    state: State,
    /// How often a trial or the use in place ended.
    failures: u8,
}
impl Page {
    fn is_watched(&self) -> bool {
        matches!(self.state, State::Trial | State::InPlace)
    }
}

/// Since the last line in the log.
#[derive(Default)]
struct Report {
    frames: u32,
    begun: u32,
    promoted: u32,
    ended_by_write: u32,
    ended_by_read: u32,
    waits: u32,
    waited: Duration,
}

pub struct InPlaceData {
    mark: Mark,
    settle: Settle,
    log: bool,
    /// Empty until the first draw.
    pages: Vec<Page>,
    frame: u32,
    watched: u32,
    generation: u64,
    report: Report,
}
impl InPlaceData {
    pub fn new(mark: Mark, settle: Settle, log: bool) -> Self {
        let report = Report::default();
        Self { mark, settle, log, pages: Vec::new(), frame: 0, watched: 0, generation: 1, report }
    }

    /// Whether a draw whose commands go to the GPU in `tick` may read the range in place.
    pub fn may_use(&mut self, addr: PAddr, len: u32, tick: u64) -> bool {
        // All of it has to be memory that is kept track of.
        let end = u64::from(addr.0) + u64::from(len);
        let inside =
            |(start, size, _): &(u32, u32, u32)| addr.0 >= *start && end <= u64::from(*start) + u64::from(*size);
        let Some(range) = pages_of(addr, len).filter(|_| MEMORIES.iter().any(inside)) else { return false };
        if self.pages.is_empty() {
            self.pages.resize((FCRAM_PAGES + VRAM_PAGES) as usize, Page::default());
        }

        let mut in_place = true;
        // Pages next to each other are handed over to be watched in one piece.
        let mut run = Run::default();
        for index in range.clone() {
            let page = &mut self.pages[index as usize];
            if page.state == State::Unknown || page.state == State::Copied && self.frame >= page.retry {
                run.add(index);
                self.watched += 1;
                self.report.begun += 1;
                *page = Page { state: State::Trial, frame: self.frame, calm: 0, reads: 0, ..*page };
                in_place = false;
                continue;
            }
            run.end(|addr, len| (self.mark)(addr, len, true));
            if page.state == State::Trial && page.frame != self.frame {
                page.frame = self.frame;
                page.calm += 1;
                if page.calm >= CALM_FRAMES {
                    page.state = State::InPlace;
                    self.report.promoted += 1;
                    (self.settle)(address_of(index), PAGE_SIZE);
                }
            }
            in_place &= page.state == State::InPlace;
        }
        run.end(|addr, len| (self.mark)(addr, len, true));

        if in_place {
            range.for_each(|index| self.pages[index as usize].last_use = tick);
        }
        in_place
    }

    /// The emulation is about to write the range. Returns the tick that the GPU has to be done with first, 0 if there is
    /// nothing to wait for. `known` is how far the GPU is known to have come.
    pub fn on_write(&mut self, addr: PAddr, len: u32, known: u64) -> u64 {
        let mut wait_for = 0;
        for index in self.watched_pages(addr, len) {
            let page = self.pages[index as usize];
            if !page.is_watched() {
                continue;
            }
            if page.state == State::InPlace && page.last_use > known {
                wait_for = wait_for.max(page.last_use);
            }
            self.give_up(index);
            self.report.ended_by_write += 1;
        }
        wait_for
    }
    /// The emulation reads the range the long way.
    pub fn on_read(&mut self, addr: PAddr, len: u32) {
        let window = self.frame / READ_WINDOW;
        for index in self.watched_pages(addr, len) {
            let page = &mut self.pages[index as usize];
            if !page.is_watched() {
                continue;
            }
            if page.read_window != window {
                page.read_window = window;
                page.reads = 0;
            }
            page.reads += 1;
            if page.reads > READ_LIMIT {
                self.give_up(index);
                self.report.ended_by_read += 1;
            }
        }
    }
    fn watched_pages(&self, addr: PAddr, len: u32) -> RangeInclusive<u32> {
        #[expect(clippy::reversed_empty_ranges)]
        const NONE: RangeInclusive<u32> = 1..=0;
        if self.watched == 0 { NONE } else { pages_of(addr, len).unwrap_or(NONE) }
    }
    fn give_up(&mut self, index: u32) {
        (self.mark)(address_of(index), PAGE_SIZE, false);
        self.watched -= 1;
        self.generation += 1;
        let page = &mut self.pages[index as usize];
        page.state = State::Copied;
        page.failures = (page.failures + 1).min(MAX_FAILURES);
        page.retry = self.frame + (RETRY_FRAMES << (page.failures - 1));
    }

    /// A write waited this long for the GPU.
    pub fn note_wait(&mut self, time: Duration) {
        self.report.waits += 1;
        self.report.waited += time;
    }
    pub fn end_frame(&mut self) {
        self.frame += 1;
        self.report.frames += 1;
        if !self.log || self.report.frames < REPORT_FRAMES {
            return;
        }
        let count = |state| self.pages.iter().filter(|page| page.state == state).count();
        let Report { frames, begun, promoted, ended_by_write, ended_by_read, waits, waited } =
            std::mem::take(&mut self.report);
        log::info!(
            target: "Render.Vulkan",
            "Data in place, {frames} frames: pages read in place {}, on trial {}, copied {}. Since the last line: \
             {begun} trials begun, {promoted} pages taken to in place; ended by a write {ended_by_write}, by reads \
             {ended_by_read}; {waits} writes waited for the GPU, {:.1} ms in all",
            count(State::InPlace), count(State::Trial), count(State::Copied), waited.as_secs_f64() * 1000.0
        );
    }
    /// Gives up every page and starts over, when the caches are dropped.
    pub fn reset(&mut self) {
        let mut run = Run::default();
        for (index, _) in (0..).zip(&self.pages).filter(|(_, page)| page.is_watched()) {
            if !run.continues_with(index) {
                run.end(|addr, len| (self.mark)(addr, len, false));
            }
            run.add(index);
        }
        run.end(|addr, len| (self.mark)(addr, len, false));
        self.pages.clear();
        self.watched = 0;
        self.generation += 1;
    }
    /// Counts up whenever a page stops being read in place. While it stands still, nothing that was read in place has
    /// been written: what was worked out from such data (the range of a draw's indices) still holds.
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

/// Start, size, first page.
const MEMORIES: [(u32, u32, u32); 2] = [(FCRAM_PADDR, FCRAM_N3DS_SIZE, 0), (VRAM_PADDR, VRAM_SIZE, FCRAM_PAGES)];

/// Those of the range that are in the first of the memories it touches.
fn pages_of(addr: PAddr, len: u32) -> Option<RangeInclusive<u32>> {
    let range = u64::from(addr.0)..u64::from(addr.0) + u64::from(len);
    MEMORIES.into_iter().find_map(|(start, size, first_page)| {
        let start = u64::from(start);
        let (from, to) = (range.start.max(start), range.end.min(start + u64::from(size)));
        let page = |at: u64| first_page + ((at - start) >> PAGE_BITS) as u32;
        (from < to).then(|| page(from)..=page(to - 1))
    })
}
fn address_of(page: u32) -> PAddr {
    match page.checked_sub(FCRAM_PAGES) {
        None => PAddr(FCRAM_PADDR + (page << PAGE_BITS)),
        Some(page) => PAddr(VRAM_PADDR + (page << PAGE_BITS)),
    }
}

/// Pages next to each other, also in guest memory.
#[derive(Default)]
struct Run {
    start: u32,
    len: u32,
}
impl Run {
    fn continues_with(&self, index: u32) -> bool {
        self.start + self.len == index && index != FCRAM_PAGES
    }
    fn add(&mut self, index: u32) {
        if self.len == 0 {
            self.start = index;
        }
        self.len += 1;
    }
    fn end(&mut self, call: impl FnOnce(PAddr, u32)) {
        if self.len != 0 {
            call(address_of(self.start), self.len << PAGE_BITS);
            self.len = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::sync::Arc;

    #[derive(Default)]
    struct Calls {
        marks: Vec<(u32, u32, bool)>,
        settled: Vec<u32>,
    }
    impl Calls {
        fn take_marks(calls: &Mutex<Self>) -> Vec<(u32, u32, bool)> {
            std::mem::take(&mut calls.lock().marks)
        }
    }
    fn policy() -> (InPlaceData, Arc<Mutex<Calls>>) {
        let calls = Arc::new(Mutex::new(Calls::default()));
        let (marks, settled) = (calls.clone(), calls.clone());
        let mark = Box::new(move |addr: PAddr, len, on| marks.lock().marks.push((addr.0, len, on)));
        let settle = Box::new(move |addr: PAddr, len| {
            assert_eq!(len, 0x1000);
            settled.lock().settled.push(addr.0);
        });
        (InPlaceData::new(mark, settle, false), calls)
    }
    /// Until the page is read in place. Returns the frames that took.
    fn settle(policy: &mut InPlaceData, addr: PAddr, tick: u64) -> u32 {
        (0..).find(|_| policy.may_use(addr, 64, tick) || (policy.end_frame(), false).1).unwrap()
    }

    /// From the C++ (`renderer_policies.cpp`).
    #[test]
    fn calm_trial_write_and_wait() {
        let (mut policy, calls) = policy();
        let (addr, size) = (PAddr(0x2000_4000), 256);
        assert!(!policy.may_use(addr, size, 1));
        assert_eq!(calls.lock().marks, [(0x2000_4000, 0x1000, true)]);
        for frame in 1..30 {
            policy.end_frame();
            assert!(!policy.may_use(addr, size, 1 + frame));
        }
        policy.end_frame();
        assert!(policy.may_use(addr, size, 50));
        assert_eq!(calls.lock().settled, [0x2000_4000]);
        let before = policy.generation();

        assert_eq!(policy.on_write(addr, size, 40), 50);
        assert_eq!(calls.lock().marks[1..], [(0x2000_4000, 0x1000, false)]);
        assert_eq!(policy.generation(), before + 1);
        assert!(!policy.may_use(addr, size, 51));
    }

    #[test]
    fn a_write_waits_only_for_draws_that_read_there() {
        let (mut policy, _) = policy();
        let addr = PAddr(FCRAM_PADDR);
        assert_eq!(policy.on_write(addr, 4, 0), 0, "nothing is watched");
        policy.may_use(addr, 4, 3);
        assert_eq!(policy.on_write(addr, 4, 0), 0, "on trial it was copied");
        let (a, b) = (PAddr(FCRAM_PADDR + 0x5000), PAddr(FCRAM_PADDR + 0x6000));
        settle(&mut policy, a, 70);
        settle(&mut policy, b, 60);
        assert_eq!(policy.on_write(PAddr(a.0 + 0xFFF), 2, 10), 70, "the later one of both");
        settle(&mut policy, PAddr(FCRAM_PADDR + 0x8000), 80);
        assert_eq!(policy.on_write(PAddr(FCRAM_PADDR + 0x8000), 1, 80), 0, "the GPU is done");
    }

    #[test]
    fn frames_that_do_not_draw_from_it_do_not_count() {
        let (mut policy, _) = policy();
        let addr = PAddr(VRAM_PADDR);
        for _ in 0..30 {
            assert!(!policy.may_use(addr, 8, 1) && !policy.may_use(addr, 8, 1));
            policy.end_frame();
            policy.end_frame();
        }
        assert!(policy.may_use(addr, 8, 1));
    }

    #[test]
    fn waits_longer_after_each_failure() {
        let (mut policy, calls) = policy();
        let addr = PAddr(FCRAM_PADDR + 0x1000);
        policy.may_use(addr, 4, 1);
        for failure in 0..10_u32 {
            policy.on_write(addr, 4, 0);
            Calls::take_marks(&calls);
            let pause = 120 << failure.min(7);
            (1..pause).for_each(|_| policy.end_frame());
            policy.may_use(addr, 4, 1);
            assert_eq!(calls.lock().marks, [], "failure {failure}");
            policy.end_frame();
            policy.may_use(addr, 4, 1);
            assert_eq!(calls.lock().marks, [(addr.0, 0x1000, true)], "failure {failure}");
        }
    }

    #[test]
    fn reads_the_long_way_end_it() {
        let (mut policy, _) = policy();
        let addr = PAddr(FCRAM_PADDR + 0x3000);
        settle(&mut policy, addr, 1);
        let before = policy.generation();
        // In two stretches of frames, neither of which has too many.
        while !policy.frame.is_multiple_of(64) {
            policy.end_frame();
        }
        (0..16).for_each(|_| policy.on_read(addr, 4));
        (0..64).for_each(|_| policy.end_frame());
        (0..16).for_each(|_| policy.on_read(addr, 4));
        assert!(policy.may_use(addr, 4, 2));
        assert_eq!(policy.generation(), before);
        policy.on_read(addr, 4);
        assert!(!policy.may_use(addr, 4, 2));
        assert_eq!(policy.generation(), before + 1);
    }

    #[test]
    fn only_memory_that_is_tracked() {
        let (mut policy, calls) = policy();
        let fcram_end = FCRAM_PADDR + FCRAM_N3DS_SIZE;
        let refused = [
            (0x1FF0_0000, 16),
            (FCRAM_PADDR - 4, 8),
            (fcram_end - 4, 8),
            (VRAM_PADDR + VRAM_SIZE - 4, 8),
            (FCRAM_PADDR, 0),
            (FCRAM_PADDR + 16, FCRAM_N3DS_SIZE),
            (u32::MAX - 3, u32::MAX),
        ];
        for (addr, len) in refused {
            assert!(!policy.may_use(PAddr(addr), len, 1));
        }
        assert_eq!(calls.lock().marks, []);
        policy.may_use(PAddr(fcram_end - 4), 4, 1);
        policy.may_use(PAddr(VRAM_PADDR + VRAM_SIZE - 4), 4, 1);
        let last = VRAM_PADDR + VRAM_SIZE - 0x1000;
        assert_eq!(calls.lock().marks, [(fcram_end - 0x1000, 0x1000, true), (last, 0x1000, true)]);
        // A write may reach out of the memory.
        policy.on_write(PAddr(fcram_end - 4), 64, 0);
        assert_eq!(calls.lock().marks[2..], [(fcram_end - 0x1000, 0x1000, false)]);
    }

    /// The last page of FCRAM and the first of VRAM are neighbours in the table only.
    #[test]
    fn marks_in_runs() {
        let (mut policy, calls) = policy();
        let end = FCRAM_PADDR + FCRAM_N3DS_SIZE;
        policy.may_use(PAddr(end - 0x4000), 4, 1);
        policy.may_use(PAddr(end - 0x5800), 0x5800, 1);
        policy.may_use(PAddr(VRAM_PADDR + 8), 0x1000, 1);
        let on = [(end - 0x4000, 0x1000), (end - 0x6000, 0x2000), (end - 0x3000, 0x3000), (VRAM_PADDR, 0x2000)];
        assert_eq!(Calls::take_marks(&calls), on.map(|(addr, len)| (addr, len, true)));
        policy.may_use(PAddr(FCRAM_PADDR), 4, 1);
        Calls::take_marks(&calls);
        let before = policy.generation();
        policy.reset();
        let off = [(FCRAM_PADDR, 0x1000), (end - 0x6000, 0x6000), (VRAM_PADDR, 0x2000)];
        assert_eq!(Calls::take_marks(&calls), off.map(|(addr, len)| (addr, len, false)));
        assert_eq!(policy.generation(), before + 1);
        assert_eq!(policy.on_write(PAddr(FCRAM_PADDR), 4, 0), 0);
        assert_eq!(calls.lock().marks, []);
    }
}
