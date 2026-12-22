// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-gpu`: figures of the decoder thread and what the emulation thread waited for it, for the log.

use cal3ds_api::PAddr;
use cal3ds_api::gpu::{GpuWait, GspInterrupt};
use cal3ds_common::hitch_tracker::{ListWords, note_command_lists};
use cal3ds_mem::GuestMemory;
use cal3ds_mem::gpu_guard::GuardFigures;
use cal3ds_pica::core::CalledListFigures;
use cal3ds_pica::list_repeat::{ListRepeatFigures, RepeatEnd};
use std::collections::HashMap;
use std::fmt::Write;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// VBlanks between two reports, about ten seconds.
pub(super) const VBLANKS: u32 = 600;

/// By [`GpuWait`].
const WAITS: [&str; GpuWait::COUNT] = [
    "other",
    "a command executed here",
    "a register",
    "a buffer swap",
    "the vblank",
    "a memory access",
    "a mapping",
    "nothing to run",
    "read of what a surface has newer",
    "read of what the gpu writes",
    "read of what a draw reads in place",
    "write into a surface",
    "write to what a draw reads in place",
    "write to vertex data",
    "write to index data",
    "write to a texture",
    "write to a called list",
    "write to something else it read",
    "write beside what it read",
    "write to what the gpu writes",
    "beside what the gpu writes",
];

/// Nanoseconds and how often.
#[derive(Default)]
struct Timed(AtomicU64, AtomicU32);
impl Timed {
    fn add(&self, time: Duration) {
        self.0.fetch_add(time.as_nanos() as u64, Relaxed);
        self.1.fetch_add(1, Relaxed);
    }
    /// Milliseconds and how often, since the last call.
    fn take(&self) -> (f64, u32) {
        (self.0.swap(0, Relaxed) as f64 / 1e6, self.1.swap(0, Relaxed))
    }
}

/// Counted by both threads since the last report.
#[derive(Default)]
pub(super) struct Figures {
    waited: [Timed; GpuWait::COUNT],
    /// How often each was come by, with something to wait for or not.
    touched: [AtomicU32; GpuWait::COUNT],
    commands: Timed,
    /// From a VBlank to the start of the composing of its image, and the longest.
    compose_lag: Timed,
    compose_lag_most: AtomicU64,
    /// The delays told at hand-over in ns, and by how much they were longer and shorter than what the command then
    /// raised.
    told: AtomicU64,
    told_long: AtomicU64,
    told_short: AtomicU64,
    /// Commands of which nothing was told at hand-over.
    told_late: AtomicU32,
    /// Commands that failed when they were decoded.
    errors: AtomicU32,
}
impl Figures {
    pub fn touch(&self, why: GpuWait) {
        self.touched[why as usize].fetch_add(1, Relaxed);
    }
    pub fn waited(&self, why: GpuWait, since: Instant) {
        self.waited[why as usize].add(since.elapsed());
    }
    pub fn command(&self, since: Instant) {
        self.commands.add(since.elapsed());
    }
    pub fn composes(&self, queued: Instant) {
        let lag = queued.elapsed();
        self.compose_lag.add(lag);
        self.compose_lag_most.fetch_max(lag.as_nanos() as u64, Relaxed);
    }
    /// What a command raised, and what the game was told of it.
    pub fn told(&self, raised: &[(GspInterrupt, u64)], told: &[(GspInterrupt, u64)]) {
        if told.is_empty() && !raised.is_empty() {
            self.told_late.fetch_add(1, Relaxed);
        }
        for (interrupt, delay) in raised {
            let Some(&(_, told)) = told.iter().find(|(told, _)| told == interrupt) else { continue };
            self.told.fetch_add(told, Relaxed);
            self.told_long.fetch_add(told.saturating_sub(*delay), Relaxed);
            self.told_short.fetch_add(delay.saturating_sub(told), Relaxed);
        }
    }
    /// How many there were before.
    pub fn error(&self) -> u32 {
        self.errors.fetch_add(1, Relaxed)
    }
}

/// Of the lists jumped to that were taken along at hand-over. Emulation thread.
#[derive(Default)]
pub(super) struct TakenLists {
    pub lists: u64,
    pub bytes: u64,
    /// Hand-overs where not all of them could be taken.
    pub not_all: u64,
    pub time: Duration,
}

/// What the core counted.
pub(super) struct ListRepeats {
    pub called: CalledListFigures,
    pub repeats: ListRepeatFigures,
    /// `WorkRules::take_statistics`.
    pub left_out: String,
}

/// Lines for the log.
pub(super) fn report(figures: &Figures, taken: TakenLists, guard: &GuardFigures, core: &ListRepeats) -> Vec<String> {
    let per_vblank = |count: f64| count / f64::from(VBLANKS);
    let mut waits = String::new();
    let mut waited_ms = 0.0;
    // For each: how often it was come by, and of those how often and how long it waited.
    for ((waited, touched), name) in figures.waited.iter().zip(&figures.touched).zip(WAITS) {
        let (touched, (ms, times)) = (touched.swap(0, Relaxed), waited.take());
        if times == 0 && touched < VBLANKS / 10 {
            continue;
        }
        waited_ms += per_vblank(ms);
        let _ = write!(
            waits,
            "{}{name} {:.1} ({:.1} waited, {:.2} ms)",
            if waits.is_empty() { "" } else { "; " },
            per_vblank(touched.into()),
            per_vblank(times.into()),
            per_vblank(ms)
        );
    }
    let kib = |bytes: u64| per_vblank(bytes as f64 / 1024.0);
    let _ = write!(
        waits,
        "; {} pages copied at hand-over, {:.0} KiB a vblank",
        guard.volatile_pages,
        kib(guard.copied_bytes)
    );
    // Here and not at the end: the line is longer than the system's log takes.
    if guard.narrow_passes != 0 || guard.snapshot_misses != 0 {
        let _ = write!(
            waits,
            ", {:.0} a vblank left uncopied for lists whose draws do not read them, {} read without a copy",
            per_vblank(guard.narrow_passes.into()),
            guard.snapshot_misses
        );
    }
    if guard.first_reads_as.iter().any(|&pages| pages != 0) {
        let [other, vertex, index, texture, list] = guard.first_reads_as;
        let _ = write!(
            waits,
            "; pages read for the first time, held for no command until then: {vertex} of vertex data, {index} of index \
             data, {texture} of textures, {list} of called lists, {other} other"
        );
    }
    let ages = &guard.volatile;
    if guard.volatile_pages != 0 || ages.forgotten != 0 || ages.armed_again != 0 {
        let [recent, older, old, never] = ages.read;
        let [other, vertex, index, texture, list] = std::array::from_fn(|i| (ages.read_as[i], ages.read_as_lately[i]));
        let _ = write!(
            waits,
            "; {} left alone by the game and armed again, {} of those written again (from {:08X} to {:08X} in {} runs; a \
             copy of them was last read within 256 commands: {recent}, within 2048: {older}, longer ago: {old}, never: \
             {never}; {} forgotten for not being read; read as vertex data {} ({} lately), index data {} ({}), texture \
             {} ({}), called list {} ({}), other {} ({}))",
            ages.armed_again,
            ages.written_again,
            ages.first.0,
            ages.last.0,
            ages.runs,
            ages.forgotten,
            vertex.0,
            vertex.1,
            index.0,
            index.1,
            texture.0,
            texture.1,
            list.0,
            list.1,
            other.0,
            other.1
        );
    }
    let written = &guard.gpu_written;
    if written.waited != [0; 3] {
        let [recent, older, old] = written.waited;
        let _ = write!(
            waits,
            "; of the writes to what the gpu writes that waited it had written there within 2 VBlanks {recent}, within \
             240 {older}, longer ago {old}, {} of them touched nothing a surface covers; {} pages are the game's again; \
             most:",
            written.beside_surfaces, written.given_back
        );
        for page in written.most.iter().filter(|page| page.times != 0) {
            let _ = write!(waits, " {:08X} {} times (written {} VBlanks ago)", page.addr.0, page.times, page.age);
        }
    }
    let called = &core.called;
    let _ = write!(
        waits,
        "; following the lists' jumps at hand-over {:.3} ms a vblank",
        per_vblank(taken.time.as_secs_f64() * 1e3)
    );
    if taken.lists != 0 || called.past_the_copies != 0 || called.another_list != 0 {
        let _ = write!(
            waits,
            ", {:.1} lists jumped to taken along ({:.0} KiB, {} times not all of them), {} of {} had been written to by \
             the game before they were decoded, read from memory for want of a copy {} after the last copy and {} where \
             another list was due",
            per_vblank(taken.lists as f64),
            kib(taken.bytes),
            taken.not_all,
            called.rewritten,
            called.from_copy,
            called.past_the_copies,
            called.another_list
        );
    }
    waits += &core.left_out;
    if guard.snapshot_given != 0 {
        let share = 100.0 * f64::from(guard.snapshot_reads) / f64::from(guard.snapshot_given);
        let _ = write!(waits, ", {share:.1}% of the copies read");
    }
    let (lag, composed) = figures.compose_lag.take();
    let _ = write!(
        waits,
        "; an image is composed {:.2} ms after its vblank, {:.1} at the most",
        if composed != 0 { lag / f64::from(composed) } else { 0.0 },
        figures.compose_lag_most.swap(0, Relaxed) as f64 / 1e6
    );
    let ms = |ns: &AtomicU64| per_vblank(ns.swap(0, Relaxed) as f64 / 1e6);
    let _ = write!(
        waits,
        "; delays told at hand-over {:.2} ms a vblank, {:.2} too long and {:.2} too short, {:.2} commands a vblank told \
         late",
        ms(&figures.told),
        ms(&figures.told_long),
        ms(&figures.told_short),
        per_vblank(figures.told_late.swap(0, Relaxed).into())
    );
    let (work, commands) = figures.commands.take();
    let mut lines = vec![format!(
        "Decoder thread, a vblank: {:.2} ms of work in {:.1} commands; the emulation thread waited {waited_ms:.2} ms for \
         it: {waits}",
        per_vblank(work),
        per_vblank(commands.into())
    )];
    lines.extend(repeats(&core.repeats));
    lines
}

/// Queued commands that failed since the last report.
pub(super) fn take_errors(figures: &Figures) -> u32 {
    figures.errors.swap(0, Relaxed)
}

/// Lists sent again unchanged that were not drawn again (`cal3ds_pica::list_repeat`).
fn repeats(figures: &ListRepeatFigures) -> Vec<String> {
    let per_vblank = |count: u32| f64::from(count) / f64::from(VBLANKS);
    let [ends, bottom_ends] = figures.ends.each_ref().map(|ends| {
        let mut text = String::new();
        for (count, name) in ends.iter().zip(RepeatEnd::NAMES).filter(|(count, _)| **count != 0) {
            let _ = write!(text, "{name} {count}, ");
        }
        text
    });
    let mut lines = Vec::new();
    let [all, bottom] = [0, 1].map(|i| (per_vblank(figures.repeated[i]), per_vblank(figures.draws_left_out[i])));
    if figures.repeated[0] != 0
        || figures.different != 0
        || figures.kept != 0
        || figures.not_put_back != 0
        || !ends.is_empty()
    {
        lines.push(format!(
            "Lists sent again unchanged, a vblank: {:.2} not drawn again ({:.1} draws left out); {:.2} checked and \
             different; {} results kept ({} of colour alone), {} that could not be put back, {} lists found by where they \
             draw; recorded runs ended: {ends}; drawn again to compare {}, different {}",
            all.0, all.1, per_vblank(figures.different), figures.kept, figures.kept_colour_only, figures.not_put_back,
            figures.found_by_role, figures.verified, figures.verified_different
        ));
    }
    if figures.repeated[1] != 0 || !bottom_ends.is_empty() {
        let [colour, depth] = figures.prior;
        lines.push(format!(
            "Bottom-screen lists (viewport 240x320), a vblank: {:.2} not drawn again ({:.1} draws left out); recorded \
             runs ended: {bottom_ends}; what was there before known, colour by first draw {} / fill {} / list {}, depth \
             by first draw {} / fill {} / list {}",
            bottom.0, bottom.1, colour[0], colour[1], colour[2], depth[0], depth[1], depth[2]
        ));
    }
    lines
}

/// For the hitch summary: how much of a command list is what the list last sent from the same address had in the same
/// place. A game builds its lists anew every frame, in the two or three buffers it takes turns with; where most of a list
/// is what it was, most of decoding it is decoding the same again.
#[derive(Default)]
pub(super) struct MeasuredLists(HashMap<PAddr, Vec<u32>>);
impl MeasuredLists {
    pub fn list(&mut self, memory: &GuestMemory, addr: PAddr, len: u32) {
        let Some(found) = self.compare(memory, addr, len) else { return };
        note_command_lists(found);
    }
    fn compare(&mut self, memory: &GuestMemory, addr: PAddr, len: u32) -> Option<ListWords> {
        let slice = memory.phys(addr, len).filter(|_| len >= 4)?;
        let mut words = vec![0u32; len as usize / 4];
        slice.copy_to(0, bytemuck::cast_slice_mut(&mut words));
        // A game that sends its lists from ever new places is not to fill the memory with them.
        if self.0.len() > 64 {
            self.0.clear();
        }
        let previous = self.0.entry(addr).or_default();
        let same_words = words.iter().zip(&*previous).filter(|(a, b)| a == b).count();
        let identical = words.len() == previous.len() && same_words == words.len();
        let found = ListWords {
            words: words.len() as u32,
            same_words: same_words as u32,
            lists: 1,
            identical_lists: identical.into(),
        };
        *previous = words;
        Some(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::regions::FCRAM_PADDR;

    #[test]
    fn a_report_starts_the_counts_over() {
        let figures = Figures::default();
        let nothing =
            || ListRepeats { called: Default::default(), repeats: Default::default(), left_out: String::new() };
        (0..1200).for_each(|_| figures.touch(GpuWait::WriteTexture));
        figures.touch(GpuWait::Register);
        figures.waited[GpuWait::VBlank as usize].add(Duration::from_millis(1200));
        figures.told(
            &[(GspInterrupt::Psc0, 5_000_000), (GspInterrupt::Ppf, 1_000_000)],
            &[(GspInterrupt::Psc0, 11_000_000), (GspInterrupt::Ppf, 400_000)],
        );
        (0..300).for_each(|_| figures.told(&[(GspInterrupt::P3d, 1)], &[]));
        let mut core = nothing();
        core.repeats.repeated = [1200, 0];
        core.repeats.ends[1][2] = 7;
        let lines = report(&figures, TakenLists { lists: 600, ..Default::default() }, &Default::default(), &core);
        assert_eq!(lines.len(), 3);
        for part in [
            "waited 2.00 ms for it: the vblank 0.0 (0.0 waited, 2.00 ms); write to a texture 2.0 (0.0 waited, 0.00 ms); 0",
            ", 1.0 lists jumped to taken along (0 KiB, 0 times",
            "told at hand-over 0.02 ms a vblank, 0.01 too long and 0.00 too short, 0.50 commands",
        ] {
            assert!(lines[0].contains(part), "{part}: {}", lines[0]);
        }
        assert!(!lines[0].contains("a register"));
        assert!(lines[1].contains("a vblank: 2.00 not drawn") && lines[2].contains("ended: first run 7, ;"));

        let lines = report(&figures, TakenLists::default(), &Default::default(), &nothing());
        assert!(lines.len() == 1 && lines[0].contains("waited 0.00 ms for it: ; 0 pages"), "{lines:?}");
    }

    #[test]
    fn lists_are_held_against_the_last_from_the_same_place() {
        let memory = GuestMemory::new(false).unwrap();
        let at = PAddr(FCRAM_PADDR + 0x100);
        let mut lists = MeasuredLists::default();
        let mut found = |len| lists.compare(&memory, at, len).map(|l| (l.words, l.same_words, l.identical_lists));
        assert_eq!((found(3), found(16)), (None, Some((4, 0, 0))));
        assert_eq!(found(16), Some((4, 4, 1)));
        assert!(memory.write_phys(at.offset(4), &[1]));
        assert_eq!((found(18), found(8)), (Some((4, 3, 0)), Some((2, 2, 0))));
    }
}
