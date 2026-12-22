// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-glue-ahead`: a program's code, translated before it is run.
//!
//! A translation is made from a copy of the program's memory and depends on nothing else: not on which core will run it
//! and not on where its code will be put. Who needs code looks here first, and takes what it finds if the program's memory
//! holds what the translation was made from, so a translation of something else, or of what was there once, does no harm.

use super::ahead::Copies;
use crate::jit_asm::Location;
use crate::jit_direct::{self, Config, Guest, Layout, Region};
use cal3ds_api::VAddr;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

/// Not more code than this.
const MOST_HOST_BYTES: usize = 24 << 20;

/// A region as it is kept: nothing of it changes any more, and whoever uses it may go on doing so when it is no longer
/// kept.
pub struct Kept {
    pub region: Arc<Region>,
    /// What was in the guest's memory, range by range. `None` if some of it could not be read: then it is of no use to
    /// anybody else.
    words: Option<Vec<u32>>,
}

impl Kept {
    pub fn new(mut region: Region, mut read: impl FnMut(u32) -> Option<u32>) -> Self {
        merge(&mut region.guest_ranges);
        region.code.shrink_to_fit();
        region.relocations.shrink_to_fit();
        region.links.shrink_to_fit();
        region.entries.shrink_to_fit();
        region.read_only_words.shrink_to_fit();
        region.origins.shrink_to_fit();
        region.across.shrink_to_fit();
        let words = region.guest_ranges.iter().flat_map(|&range| words_of(range));
        let words = words.map(&mut read).collect();
        Self { region: Arc::new(region), words }
    }
    /// `holds` says whether these words are at an address.
    pub fn matches(&self, holds: impl Fn(u32, &[u32]) -> bool) -> bool {
        let Some(words) = &self.words else { return false };
        let mut words = &words[..];
        self.region.guest_ranges.iter().all(|&range| {
            let (here, rest) = words.split_at(words_of(range).count());
            words = rest;
            holds(range.0.0 & !3, here)
        })
    }
    fn host_bytes(&self) -> usize {
        self.region.code.len() * 4
    }
}

fn words_of((first, last): (VAddr, VAddr)) -> impl Iterator<Item = u32> {
    (first.0 & !3..=last.0 & !3).step_by(4)
}

/// The same memory once.
fn merge(ranges: &mut Vec<(VAddr, VAddr)>) {
    ranges.sort_unstable();
    ranges.dedup_by(|next, kept| {
        let joins = next.0.0 <= kept.1.0.saturating_add(1);
        if joins {
            kept.1 = kept.1.max(next.1);
        }
        joins
    });
    ranges.shrink_to_fit();
}

/// For the log.
#[derive(Default)]
pub struct Figures {
    /// What was asked for: found, found but not what is in memory, not found,
    pub taken: AtomicU64,
    pub stale: AtomicU64,
    pub missed: AtomicU64,
    /// not found, and nothing that is translated directly.
    pub refused: AtomicU64,
    /// Not asked for but taken along, as what was asked for leads to it.
    pub along: AtomicU64,
    /// See [`Counters`](crate::jit_runtime::Counters).
    pub faults: AtomicU64,
    pub checked: AtomicU64,
    pub not_open: AtomicU64,
    /// The time it took to put together what is placed at once, and to translate what was not here.
    pub finding_ns: AtomicU64,
    pub translating_ns: AtomicU64,
}

/// `TranslatedAhead` of the C++.
#[derive(Default)]
pub struct Store {
    kept: Mutex<Regions>,
    pub figures: Figures,
}

#[derive(Default)]
struct Regions {
    /// `None` until somebody says what code is to look like. Nothing can be translated before.
    config: Option<Config>,
    kind: u32,
    /// By every entry.
    by_entry: HashMap<Location, Arc<Kept>>,
    count: usize,
    host_bytes: usize,
}

/// What was made.
pub struct Made {
    pub instructions: usize,
    pub host_bytes: usize,
    pub code: Vec<Range<u32>>,
}

/// How much there is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub regions: usize,
    pub locations: usize,
    pub host_bytes: usize,
}

/// What code looks like depends on these. A new field of [`Config`] has to be looked at here.
fn shape(config: &Config) -> impl PartialEq + use<> {
    let Config {
        layout: Layout { pc, fp_registers, fpscr_nzcv, thread_words: words_at, dispatch_table, page_access },
        thread_words,
        alu_interworks,
        always_little_endian,
        hook_hint_instructions,
        count_cycles,
        link_blocks,
        guard_size,
        pinned_fp_registers,
        most_instructions,
        entry_table,
        host_returns,
        literal_constants,
        literal_addresses,
        merge_time,
        cold_apart,
    } = *config;
    (
        [pc, fp_registers, fpscr_nzcv, words_at, dispatch_table, page_access],
        (thread_words, guard_size, pinned_fp_registers, most_instructions),
        [alu_interworks, always_little_endian, hook_hint_instructions, count_cycles, link_blocks, entry_table],
        [host_returns, literal_constants, literal_addresses, merge_time, cold_apart],
    )
}

impl Store {
    /// Somebody will take code that is made like this. What was made for another kind of code goes. Returns a number for
    /// this kind, which says in what follows which is meant: who came before and takes another gets nothing any more.
    pub fn configure(&self, wanted: &Config) -> u32 {
        let kept = &mut *self.kept.lock();
        if !kept.config.as_ref().is_some_and(|config| shape(config) == shape(wanted)) {
            *kept = Regions { config: Some(wanted.clone()), kind: kept.kind + 1, ..Regions::default() };
        }
        kept.kind
    }
    pub fn is_ready(&self) -> bool {
        self.kept.lock().config.is_some()
    }

    pub fn find(&self, location: Location, kind: u32) -> Option<Arc<Kept>> {
        let kept = self.kept.lock();
        kept.by_entry.get(&location).filter(|_| kind == kept.kind).cloned()
    }
    /// The guest's memory holds something else by now.
    pub fn drop_region(&self, region: &Arc<Kept>) {
        let kept = &mut *self.kept.lock();
        let mut any = false;
        for (entry, _) in &region.region.entries {
            if kept.by_entry.get(entry).is_some_and(|found| Arc::ptr_eq(found, region)) {
                kept.by_entry.remove(entry);
                any = true;
            }
        }
        if any {
            kept.count -= 1;
            kept.host_bytes -= region.host_bytes();
        }
    }
    /// Nothing is kept if there is code for its first entry.
    pub fn keep(&self, region: Arc<Kept>, kind: u32) {
        let kept = &mut *self.kept.lock();
        let Some((first, _)) = region.region.entries.first() else { return };
        if kind != kept.kind
            || region.words.is_none()
            || kept.host_bytes >= MOST_HOST_BYTES
            || kept.by_entry.contains_key(first)
        {
            return;
        }
        for (entry, _) in &region.region.entries {
            kept.by_entry.entry(*entry).or_insert_with(|| region.clone());
        }
        kept.count += 1;
        kept.host_bytes += region.host_bytes();
    }

    /// Translates from a location on, if that was not done yet.
    pub fn translate(&self, location: Location, copies: &Copies) -> Option<Made> {
        let (config, kind) = {
            let kept = self.kept.lock();
            if kept.host_bytes >= MOST_HOST_BYTES || kept.by_entry.contains_key(&location) {
                return None;
            }
            (kept.config.clone()?, kept.kind)
        };
        let region = jit_direct::translate(&config, &Copied { copies, store: self }, location)?;
        let made = Made {
            instructions: region.num_instructions,
            host_bytes: region.code.len() * 4,
            code: region.guest_code.iter().map(|(first, end)| first.0..end.0).collect(),
        };
        let region = Arc::new(Kept::new(region, |at| copies.read(at)));
        let complete = region.words.is_some();
        self.keep(region, kind);
        complete.then_some(made)
    }

    /// Where the code that begins there (or that this is part of) goes that is not part of it.
    pub fn leads_to(&self, location: Location) -> Vec<VAddr> {
        let kept = self.kept.lock();
        let links = kept.by_entry.get(&location).map_or(&[][..], |found| &found.region.links);
        links.chunk_by(|a, b| a.target == b.target).map(|same| same[0].target.pc()).collect()
    }

    pub fn size(&self) -> Size {
        let kept = self.kept.lock();
        Size { regions: kept.count, locations: kept.by_entry.len(), host_bytes: kept.host_bytes }
    }
}

/// The copy of the guest's memory as the translator looks at it.
struct Copied<'a> {
    copies: &'a Copies,
    store: &'a Store,
}

impl Guest for Copied<'_> {
    fn read_code(&self, addr: VAddr) -> Option<u32> {
        self.copies.read(addr.0)
    }
    /// Only memory that nothing writes is copied.
    fn read_only_word(&self, addr: VAddr) -> Option<u32> {
        self.copies.read(addr.0)
    }
    fn is_known(&self, location: Location) -> bool {
        self.store.kept.lock().by_entry.contains_key(&location)
    }
    fn is_checked(&self, _: VAddr) -> bool {
        false
    }
}
