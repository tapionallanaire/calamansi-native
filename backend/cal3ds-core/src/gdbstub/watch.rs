// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/gdbstub/gdbstub.cpp. Copyright Citra / Azahar Emulator Project contributors, and
// Dolphin Emulator Project. Originally written by Sven Peter for anergistic.
//! Unit `applets-misc-gdbstub`: watchpoints, and accesses to memory that is not there. The page table of the process
//! tells of both while a core runs, and the core stops before its next instruction.

use cal3ds_mem::{AccessKind, AddressSpace};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use super::{SIGSEGV, SIGTRAP};

/// An access that stops the process.
pub(super) struct Hit {
    pub signal: i32,
    /// Kind of the watchpoint in the words of GDB, and the first address in its range that was accessed, by which GDB
    /// finds it.
    pub watch: Option<(&'static str, u32)>,
}

struct Point {
    len: u32,
    /// Half of a watchpoint for reads and writes.
    access: bool,
}

#[derive(Default)]
pub(super) struct Watches {
    /// For reads and for writes, by address.
    points: Mutex<[BTreeMap<u32, Point>; 2]>,
    hit: Mutex<Option<Hit>>,
    has_hit: AtomicBool,
}

impl Watches {
    /// Hears of what `space` is asked for from now on.
    pub fn attach(self: &Arc<Self>, space: &AddressSpace) {
        let watches = self.clone();
        // The table keeps the handler, so the handler must not keep the table.
        let (mem, table) = (Arc::downgrade(&space.mem), Arc::downgrade(&space.table));
        space.set_watch_handler(Some(Arc::new(move |addr, len, kind| {
            let space = mem.upgrade().zip(table.upgrade()).map(|(mem, table)| AddressSpace { mem, table });
            let is_mapped = space.is_some_and(|space| space.is_mapped(addr, 1));
            watches.on_access(addr.0, len, kind, is_mapped);
        })));
    }
    /// Takes all of it back.
    pub fn detach(&self, space: &AddressSpace) {
        space.set_watch_handler(None);
        for (addr, point) in std::mem::take(&mut *self.points.lock()).into_iter().flatten() {
            space.set_watchpoint(cal3ds_api::VAddr(addr), point.len, false);
        }
        self.take_hit();
    }
    pub fn add(&self, space: &AddressSpace, kind: AccessKind, addr: u32, len: u32, access: bool) {
        // GDB may say it twice.
        self.points.lock()[kind as usize].entry(addr).or_insert_with(|| {
            space.set_watchpoint(cal3ds_api::VAddr(addr), len, true);
            Point { len, access }
        });
    }
    pub fn remove(&self, space: &AddressSpace, kind: AccessKind, addr: u32) {
        if let Some(point) = self.points.lock()[kind as usize].remove(&addr) {
            space.set_watchpoint(cal3ds_api::VAddr(addr), point.len, false);
        }
    }

    pub fn has_hit(&self) -> bool {
        self.has_hit.load(Relaxed)
    }
    pub fn take_hit(&self) -> Option<Hit> {
        let mut hit = self.hit.lock();
        self.has_hit.store(false, Relaxed);
        hit.take()
    }

    /// `addr` lies in a page that is watched or in one that is not mapped.
    fn on_access(&self, addr: u32, len: u32, kind: AccessKind, is_mapped: bool) {
        let overlaps =
            |start: u64, end: u64, at: u32, len: u32| start < u64::from(at) + u64::from(len) && u64::from(at) < end;
        let points = self.points.lock();
        let (start, end) = (u64::from(addr), u64::from(addr) + u64::from(len));
        let found = points[kind as usize].iter().find(|(at, point)| overlaps(start, end, **at, point.len));
        // A watchpoint on memory that is not there does not hide that it is not.
        let found = found.filter(|_| is_mapped);
        let hit = match found {
            Some((at, point)) => {
                let name = match kind {
                    _ if point.access => "awatch",
                    AccessKind::Read => "rwatch",
                    AccessKind::Write => "watch",
                };
                Hit { signal: SIGTRAP, watch: Some((name, addr.max(*at))) }
            }
            None if is_mapped => return, // Beside what is watched.
            None => Hit { signal: SIGSEGV, watch: None },
        };
        // The first one counts.
        let mut first = self.hit.lock();
        first.get_or_insert(hit);
        self.has_hit.store(true, Relaxed);
    }
}
