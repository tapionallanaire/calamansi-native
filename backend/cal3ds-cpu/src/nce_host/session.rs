// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/nce_session.cpp. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-host`: native execution for one session of the emulator: the runner, and the guest's address space laid
//! out in it as in the page table of the process that runs. Shared by the cores, which run one at a time.
//!
//! The kernel's configuration page and shared page are in the guest's memory here, so the runner shows them like any other
//! page. (In the C++ they are the kernel's own, and a copy is brought up to date before each run.)

use super::host::{Host, Options};
use super::patch::{Patch, find_patches};
use super::shared::{GUEST_TOP, feature};
use super::support::{aarch32_cores, runner_cores, tunable};
use cal3ds_api::regions::PAGE_SIZE;
use cal3ds_mem::{AddressSpace, GuestMemory, ViewMirror};
use parking_lot::Mutex;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

pub struct NceSession {
    host: Arc<Host>,
    shown: Mutex<Shown>,
    /// Counts what [`Self::prepare`] has to be asked again after.
    changes: AtomicU64,
}

#[derive(Default)]
struct Shown {
    space: Option<AddressSpace>,
    /// Code of that process that was looked through, in whole pages.
    prepared: Vec<Range<u32>>,
}

/// What was found in the program's code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Patched {
    pub replaced: u32,
    pub fpscr_writes: u32,
}

impl NceSession {
    /// Starts the runner with the descriptor of the guest's memory. `None` if it cannot start (said in the log); the cores
    /// then use the JIT.
    ///
    /// `memory` was made with [`GuestMemory::with_descriptor`], because
    /// [`native_execution_wanted`](super::native_execution_wanted). The runner has the memory afterwards, whatever this
    /// returns: close the descriptor ([`GuestMemory::close_backing_descriptor`]) before a GPU driver starts.
    pub fn start(memory: &GuestMemory, runner: &Path, cores: usize) -> Option<Arc<Self>> {
        let Some((backing_fd, backing_size)) = memory.backing_descriptor() else {
            log::warn!("Native code execution: the guest's memory has no descriptor to share, the JIT runs the game");
            return None;
        };
        let cpu_mask = tunable("cores", runner_cores().into()) as u32;
        let options = Options {
            runner: runner.into(),
            backing_fd,
            backing_size,
            num_cores: cores as u32,
            // The runner's thread for the programs is on the fast processors that run 32-bit code, like the emulation
            // thread. (Both on the three of a Snapdragon 865 that share one clock, so that one's work keeps the clock up for
            // the other, left the threads that draw one processor less: the emulation thread's waits for them went from 0.7
            // to 3.5 ms a frame in Monster Hunter 4 Ultimate.)
            cpu_mask,
            spin: Duration::from_micros(400),
            // How the runner's thread waits between runs. Watching for the next for a few microseconds, in which most come
            // (the emulator has only a supervisor call to answer, most of the time). Then at rest, its processor idle
            // between events, from which it begins a run within a microsecond too (the emulator sends an event with the
            // command): for what an emulated frame leaves between two runs (the frame limiter's sleep, a wait for the GPU)
            // and a while more. Then asleep in the kernel, from where it takes 50 to 150 us and more to begin a run, on a
            // processor that has been slowed down meanwhile.
            watch_us: tunable("watch_us", 10) as u32,
            rest_rounds: tunable("rest_rounds", 20_000) as u32,
            thread_nice: tunable("nice", -10) as i32,
            // Profiling builds can leave it out, to set the two side by side.
            guard: memory.write_guard().filter(|_| tunable("stores", 1) != 0),
        };
        let host = match Host::start(&options) {
            Ok(host) => host,
            Err(error) => {
                log::warn!("Native code execution not available, the JIT runs the game: {error}");
                return None;
            }
        };
        log::info!(
            "Native code execution: the game's code runs on the host's processor ({cores} cores, on host processors \
             {cpu_mask:x} of those that run 32-bit code, {:x}; short-vector length {} by the host; a read of the timer costs \
             the runner {} ns)",
            aarch32_cores(),
            if host.features() & feature::FPSCR_LEN_IGNORED != 0 { "ignored" } else { "kept" },
            host.runner_timer_read_ns(),
        );
        Some(Arc::new(Self { host: Arc::new(host), shown: Mutex::default(), changes: AtomicU64::new(0) }))
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    /// The emulation thread is about to wait for the next frame. The runner's thread, which would rest for a run meanwhile,
    /// then sleeps for about as long. Only where a test of a profiling build asks for it.
    pub fn before_wait(&self, wait: Duration) {
        if tunable("nap", 0) != 0 {
            self.host.nap(wait);
        }
    }

    /// The runner's address space follows this one from now on. Cheap if it already does. `false` if the host cannot show
    /// it.
    pub(super) fn attach(&self, space: &AddressSpace) -> bool {
        let mut shown = self.shown.lock();
        if shown.space.as_ref().is_some_and(|shown| Arc::ptr_eq(&shown.table, &space.table)) {
            return true;
        }
        // The runner copies what the view does.
        if space.host_view().is_none() {
            return false;
        }
        shown.detach();
        // Laid out anew from the table: this begins with `reset`.
        space.set_view_mirror(Some(Box::new(Mirror(self.host.clone()))));
        shown.space = Some(space.clone());
        self.changes.fetch_add(1, Relaxed);
        true
    }

    pub(super) fn changes(&self) -> u64 {
        self.changes.load(Relaxed)
    }
    /// The code there may have changed: what the runner's processor holds of it is dropped. Each core says so.
    pub(super) fn invalidate(&self, address: u32, length: u32) {
        let range = whole_pages(address..address.saturating_add(length));
        self.host.invalidate(address, length);
        let mut shown = self.shown.lock();
        shown.prepared = without(std::mem::take(&mut shown.prepared), &range);
        self.changes.fetch_add(1, Relaxed);
    }
    /// All code may have changed.
    pub(super) fn invalidate_all(&self) {
        self.shown.lock().prepared.clear();
        self.changes.fetch_add(1, Relaxed);
    }
    /// The process that is shown has code there. Unless that was done before, what the runner's processor holds of it is
    /// dropped, and the runner is told of the instructions that must not run as they are.
    pub(super) fn prepare(&self, area: Range<u32>) -> Patched {
        let mut patched = Patched::default();
        let shown = &mut *self.shown.lock();
        let Some(space) = &shown.space else { return patched };
        let area = whole_pages(area.start..area.end.min(GUEST_TOP));
        let new = shown.prepared.iter().fold(vec![area], without);
        for part in &new {
            self.host.invalidate(part.start, part.end - part.start);
            find_patches(space, part.clone(), |address, word, patch| match patch {
                Patch::Replace(like) => {
                    self.host.replace(address, word, like);
                    patched.replaced += 1;
                }
                Patch::CatchFpscrWrite => {
                    self.host.catch_fpscr_write(address, word);
                    patched.fpscr_writes += 1;
                }
            });
        }
        shown.prepared.extend(new);
        patched
    }
}

impl Drop for NceSession {
    fn drop(&mut self) {
        self.shown.lock().detach();
    }
}

impl Shown {
    fn detach(&mut self) {
        self.prepared.clear();
        if let Some(space) = self.space.take() {
            space.set_view_mirror(None);
        }
    }
}

fn whole_pages(range: Range<u32>) -> Range<u32> {
    let mask = PAGE_SIZE - 1;
    range.start & !mask..range.end.saturating_add(mask) & !mask
}
/// What is left of the ranges.
fn without(ranges: Vec<Range<u32>>, hole: &Range<u32>) -> Vec<Range<u32>> {
    let parts = ranges
        .into_iter()
        .flat_map(|range| [range.start..range.end.min(hole.start), range.start.max(hole.end)..range.end]);
    parts.filter(|part| !part.is_empty()).collect()
}

/// Passes on what the host's view of the process does. The decoder thread does so too.
struct Mirror(Arc<Host>);

impl Mirror {
    /// The part of it that the runner has room for.
    fn clip(offset: usize, len: usize) -> Option<(u32, u32)> {
        let (offset, room) = (offset as u32, (GUEST_TOP as usize).checked_sub(offset)?);
        Some((offset, len.min(room) as u32)).filter(|(_, len)| *len != 0)
    }
}

impl ViewMirror for Mirror {
    fn map(&mut self, offset: usize, backing_offset: usize, len: usize, writable: bool) {
        if let Some((address, len)) = Self::clip(offset, len) {
            self.0.map(address, backing_offset as u32, len, writable);
        }
    }
    fn unmap(&mut self, offset: usize, len: usize) {
        if let Some((address, len)) = Self::clip(offset, len) {
            self.0.unmap(address, len);
        }
    }
    fn reset(&mut self) {
        self.0.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_with_holes() {
        let ranges = || vec![0x1000..0x5000, 0x8000..0x9000];
        assert_eq!(without(ranges(), &(0x2000..0x3000)), [0x1000..0x2000, 0x3000..0x5000, 0x8000..0x9000]);
        assert_eq!(without(ranges(), &(0..0x1000)), ranges());
        assert_eq!(without(ranges(), &(0x5000..0x8000)), ranges());
        assert_eq!(without(ranges(), &(0x4000..0x8800)), [0x1000..0x4000, 0x8800..0x9000]);
        assert_eq!(without(ranges(), &(0..u32::MAX)), []);
        assert_eq!(whole_pages(0x1234..0x1238), 0x1000..0x2000);
        assert_eq!(whole_pages(0x1000..0x3000), 0x1000..0x3000);
    }

    #[test]
    fn what_the_runner_has_room_for() {
        let top = GUEST_TOP as usize;
        assert_eq!(Mirror::clip(0x10_0000, 0x3000), Some((0x10_0000, 0x3000)));
        assert_eq!(Mirror::clip(top - 0x1000, 0x3000), Some((GUEST_TOP - 0x1000, 0x1000)));
        assert_eq!(Mirror::clip(top, 0x1000), None);
        assert_eq!(Mirror::clip(0x8000_0000, 0x1000), None);
        assert_eq!(Mirror::clip(0, 1 << 32), Some((0, GUEST_TOP)));
    }
}
