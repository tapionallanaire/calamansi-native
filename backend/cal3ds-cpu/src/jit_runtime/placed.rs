// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-runtime`: the code there is: placing, linking, looking up and throwing away.

use super::memory::{CodeMemory, EntryTable, RUNS};
use super::prelude::{self, Callees, Prelude};
use super::state::DispatchEntry;
use super::{Block, Callout};
use crate::jit_asm::{GuestCodeBuckets, Location};
use crate::jit_direct::{BlockLink, LinkTarget, Origin, Region, Relocation};
use cal3ds_api::VAddr;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Range;
use std::sync::Arc;

/// What a region may need, with room for its cold part.
const PLACING_ROOM: usize = 1 << 20;
/// Room for cold parts, which is taken from the code memory a piece at a time: what refers to them has to be within
/// reach.
const COLD_ROOM: usize = 64 << 10;

/// Locations are addresses in their low half, multiples of four and close to each other.
#[derive(Default)]
pub struct LocationHasher(u64);
impl Hasher for LocationHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(byte as u64);
        }
    }
    fn write_u32(&mut self, value: u32) {
        self.write_u64(value as u64);
    }
    fn write_u64(&mut self, value: u64) {
        // The map takes its place from the lower bits, and 7 more from the uppermost.
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(26);
    }
}
type ByLocation<V> = HashMap<Location, V, BuildHasherDefault<LocationHasher>>;

/// Accesses of IR blocks that are made the slow way, as they have faulted often: the block, and the number of the
/// access in it.
pub type SlowAccesses = HashSet<(Location, u32), BuildHasherDefault<LocationHasher>>;

enum Source {
    Direct(Arc<Region>),
    /// Without its code. The links are in the order of their targets.
    Ir(Block),
}

/// A piece of code where it is. It stays there, whatever becomes of its locations, until all code goes.
pub struct Piece {
    pub location: Location,
    start: usize,
    /// What is put apart, and where that begins in the code as it was translated (in bytes).
    cold: Range<usize>,
    cold_start: usize,
    len: usize,
    source: Source,
}

impl Piece {
    fn at(&self, offset: u32) -> usize {
        let offset = offset as usize;
        if offset >= self.cold_start { self.cold.start + offset - self.cold_start } else { self.start + offset }
    }
    fn holds(&self, at: usize) -> bool {
        (self.start..self.start + self.len).contains(&at) || self.cold.contains(&at)
    }
    fn offset_of(&self, at: usize) -> u32 {
        (if self.cold.contains(&at) { at - self.cold.start + self.cold_start } else { at - self.start }) as u32
    }
    /// The branches to other code. An IR block has a branch that is not made in the place of one to no code.
    fn links(&self) -> Links<'_> {
        match &self.source {
            Source::Direct(region) => Links::Direct(&region.links),
            Source::Ir(block) => Links::Ir(&block.links),
        }
    }
}

enum Links<'a> {
    Direct(&'a [BlockLink]),
    Ir(&'a [super::Link]),
}
impl<'a> Links<'a> {
    fn targets(&self) -> Vec<Location> {
        let mut targets: Vec<Location> = match self {
            Self::Direct(links) => links.iter().map(|link| link.target).collect(),
            Self::Ir(links) => links.iter().map(|link| link.target).collect(),
        };
        targets.dedup();
        targets
    }
    /// Offset of the branch, the word for no code (`None`: a branch to `otherwise`), and whether it is a call.
    fn to(&self, target: Location) -> impl Iterator<Item = (u32, Option<u32>, bool)> + 'a {
        let (direct, ir): (&'a [BlockLink], &'a [super::Link]) = match *self {
            Self::Direct(links) => (part(links, target, |link| link.target), &[]),
            Self::Ir(links) => (&[], part(links, target, |link| link.target)),
        };
        let direct = direct.iter().map(|link| (link.offset, Some(link.otherwise), link.is_call));
        direct.chain(ir.iter().map(|link| (link.offset, None, false)))
    }
}
/// Those of a target, in a list that is in the order of targets.
fn part<T>(links: &[T], target: Location, target_of: impl Fn(&T) -> Location) -> &[T] {
    let first = links.partition_point(|link| target_of(link) < target);
    let len = links[first..].partition_point(|link| target_of(link) == target);
    &links[first..first + len]
}

/// What a fault or a profiler finds at an address of the host.
pub enum Found<'a> {
    Direct { location: Location, origin: Option<Origin> },
    Ir { location: Location, access: Option<&'a super::FastmemAccess>, slow_path: usize },
}

/// Code by guest address for each floating point mode of the guest, see [`EntryTable`].
pub struct Tables {
    by_mode: Vec<(u32, Arc<EntryTable>)>,
    /// Made when the runtime is, to know that there is room.
    first: Option<Arc<EntryTable>>,
    shared: Option<Arc<EntryTable>>,
    missing: u32,
    /// All of them, for the watchdog's thread.
    pub all: Arc<Mutex<Vec<Arc<EntryTable>>>>,
}

impl Tables {
    /// A program has one or two modes, and perhaps one for a loop with vectors of the old kind. Those it has besides
    /// share a table that nothing is put into: a jump goes by way of the runtime then. (A table that is the one's and
    /// then the other's had to be emptied every time, which is tens of megabytes, and a program that went from one to
    /// the other and back a few times a frame did little else.)
    const MOST: usize = 3;

    fn new() -> Option<Self> {
        let first = Some(Arc::new(EntryTable::new()?));
        Some(Self { by_mode: Vec::new(), first, shared: None, missing: 0, all: Arc::default() })
    }
    fn get(&self, mode: u32) -> Option<&Arc<EntryTable>> {
        self.by_mode.iter().find(|(its, _)| *its == mode).map(|(_, table)| table)
    }
    /// And whether something may be put there.
    fn get_or_make(&mut self, mode: u32) -> (Arc<EntryTable>, bool) {
        if let Some(table) = self.get(mode) {
            return (table.clone(), true);
        }
        let own = self.first.take().or_else(|| {
            let room = self.by_mode.len() < Self::MOST;
            room.then(EntryTable::new).flatten().map(Arc::new)
        });
        let is_own = own.is_some();
        let table = match own.or_else(|| self.shared.clone()) {
            Some(table) => table,
            None => Arc::new(EntryTable::new().expect("no room for a table of code by guest address")),
        };
        if is_own {
            self.by_mode.push((mode, table.clone()));
        } else if self.shared.is_some() {
            return (table, false);
        } else {
            self.shared = Some(table.clone());
        }
        table.set_missing(self.missing);
        self.all.lock().push(table.clone());
        (table, is_own)
    }
    pub fn by_base(&self, base: u64) -> Option<&Arc<EntryTable>> {
        let tables = self.by_mode.iter().map(|(_, table)| table);
        tables.chain(&self.shared).find(|table| table.base() as u64 == base)
    }
}

pub struct PlacedCode {
    memory: CodeMemory,
    /// Where the next code goes. In front of `first` is the prelude.
    next: usize,
    first: usize,
    pub prelude: Prelude,
    /// The upper half of a host address of the guest's address space.
    pub address_half: u32,

    /// The code of each location. There can be more of a location's: code that was thrown away before.
    entries: ByLocation<usize>,
    /// In the order of where they are, which is the order they were made in,
    pieces: Vec<Piece>,
    /// and those that have a part put apart, in the order of these.
    with_cold: Vec<u32>,
    cold_room: Range<usize>,
    /// The code that goes to a location, by its number in `pieces`.
    references: ByLocation<Vec<u32>>,
    pub dispatch: Box<[DispatchEntry]>,
    pub tables: Option<Tables>,
    jumps_to_thumb: ByLocation<usize>,

    /// Which IR blocks were made from which memory.
    buckets: GuestCodeBuckets,
    /// The pages that direct code was made from, a bit for each.
    direct_pages: Box<[u64]>,

    /// While pieces are placed: where the new code begins, and what has changed in code that was there before, of which
    /// the processor is told once for all of them.
    placing_from: Option<usize>,
    placed_apart: Vec<Range<usize>>,
    changed: Vec<usize>,
}

/// A branch, or a call.
fn branch(from: usize, to: usize, call: bool) -> u32 {
    let distance = (to as i64 - from as i64) / 4;
    assert!((-(1 << 25)..1 << 25).contains(&distance), "code reaches all code");
    (if call { 0x9400_0000 } else { 0x1400_0000 }) | distance as u32 & 0x03FF_FFFF
}
const NOP: u32 = 0xD503_201F;

impl PlacedCode {
    /// `None` without memory for it.
    pub fn new(code_bytes: usize, callees: &Callees) -> Option<Self> {
        // Below the first it would do nothing but throw code away.
        let len = code_bytes.clamp(8 * PLACING_ROOM, CodeMemory::MOST).next_multiple_of(64 << 10);
        let mut memory = CodeMemory::new(len)?;
        let (words, offsets) = prelude::emit(callees);
        let start = memory.start();
        memory.write(start, &words);
        memory.sync(start, words.len() * 4);
        let prelude = offsets.at(start);
        let mut tables = if RUNS && memory.is_low() { Tables::new() } else { None };
        if let Some(tables) = &mut tables {
            tables.missing = prelude.miss as u32;
        }
        let first = (start + words.len() * 4).next_multiple_of(16);
        Some(Self {
            memory,
            next: first,
            first,
            prelude,
            address_half: 0,
            entries: HashMap::default(),
            pieces: Vec::new(),
            with_cold: Vec::new(),
            cold_room: 0..0,
            references: HashMap::default(),
            dispatch: vec![DispatchEntry::EMPTY; DispatchEntry::COUNT].into_boxed_slice(),
            tables,
            jumps_to_thumb: HashMap::default(),
            buckets: GuestCodeBuckets::default(),
            direct_pages: vec![0; (1 << 20) / 64].into_boxed_slice(),
            placing_from: None,
            placed_apart: Vec::new(),
            changed: Vec::new(),
        })
    }

    pub fn range(&self) -> Range<usize> {
        self.memory.start()..self.memory.end()
    }
    pub fn read(&self, at: usize) -> u32 {
        self.memory.read(at)
    }
    pub fn get(&self, location: Location) -> Option<usize> {
        self.entries.get(&location).copied()
    }
    fn remaining(&self) -> usize {
        self.memory.end() - self.next
    }

    /// The table for the mode in the upper half of a location. Null without tables.
    pub fn entry_table(&mut self, upper: u32) -> *const u32 {
        self.tables
            .as_mut()
            .map_or(std::ptr::null(), |tables| tables.get_or_make(upper & Location::FPSCR_MODES).0.base())
    }
    /// The next jump by the table of this mode to `target` finds the code. (Not where the table is shared.)
    pub fn set_entry(&mut self, upper: u32, target: u32, code: usize) {
        if let Some(tables) = &mut self.tables
            && let (table, true) = tables.get_or_make(upper & Location::FPSCR_MODES)
        {
            table.set(target, code as u32);
        }
    }
    pub fn note_for_dispatch(&mut self, location: Location, code: usize) {
        if location.0 != DispatchEntry::EMPTY.location {
            self.dispatch[DispatchEntry::slot(location)] = DispatchEntry { location: location.0, code: code as u64 };
        }
    }

    pub fn clear(&mut self) {
        self.dispatch.fill(DispatchEntry::EMPTY);
        self.jumps_to_thumb.clear();
        if let Some(tables) = &self.tables {
            tables.by_mode.iter().for_each(|(_, table)| table.clear());
        }
        self.entries.clear();
        self.pieces.clear();
        self.with_cold.clear();
        self.cold_room = 0..0;
        self.references.clear();
        self.buckets.clear();
        self.direct_pages.fill(0);
        self.next = self.first;
    }

    // Placing

    pub fn place_ir(&mut self, location: Location, mut block: Block) {
        if self.entries.contains_key(&location) {
            return;
        }
        let code = std::mem::take(&mut block.code);
        assert!(code.len() * 4 < PLACING_ROOM, "a block of {} words", code.len());
        if self.remaining() < PLACING_ROOM {
            self.clear();
        }
        self.placing_from = Some(self.next);
        let start = self.next;
        self.memory.write(start, &code);
        self.next += code.len() * 4;
        for &(offset, callout) in &block.calls {
            let at = start + offset as usize;
            self.memory.write(at, &[branch(at, self.prelude.callouts[callout.index()], callout.is_call())]);
        }
        for &(addr, len) in block.guest.iter().filter(|(_, len)| *len != 0) {
            self.buckets.add(addr, VAddr(addr.0.saturating_add(len - 1)), location);
        }
        // A change of a word the block holds as a constant throws the block away like a change of its code.
        for &addr in &block.constants {
            self.buckets.add(addr, VAddr(addr.0.saturating_add(3)), location);
        }
        block.links.sort_by_key(|link| link.target);
        block.fastmem.sort_by_key(|access| access.offset);
        let len = code.len() * 4;
        self.note_piece(Piece { location, start, cold: 0..0, cold_start: usize::MAX, len, source: Source::Ir(block) });
        self.entries.insert(location, start);
        self.relink(location, Some(start));
        self.link_piece();
        self.end_placing();
    }

    /// Places regions with their entries, links them, and makes them the code of all of these there is no code for yet.
    /// The first is always placed, the others as long as there is room and no code for what they are for. None of them
    /// may be run before all are placed: what the processor has to be told of new code it is told once.
    pub fn place_direct(&mut self, regions: impl IntoIterator<Item = (Location, Arc<Region>)>) {
        let has_room = |this: &Self| this.remaining() >= 2 * PLACING_ROOM;
        for (location, region) in regions {
            if self.placing_from.is_none() {
                if self.entries.contains_key(&location) {
                    continue;
                }
                if !has_room(self) {
                    self.clear();
                }
                self.placing_from = Some(self.next);
            } else if !has_room(self) {
                break;
            }
            if !self.entries.contains_key(&location) {
                self.place_region(location, region);
            }
        }
        if self.placing_from.is_some() {
            self.end_placing();
        }
    }

    /// Room for `size` bytes that are put apart from what is put next at the end of the code, of which there are
    /// `beside`.
    fn take_cold_room(&mut self, size: usize, beside: usize) -> usize {
        const REACH: usize = (1 << 20) - (64 << 10);
        let room = &self.cold_room;
        if room.len() < size || self.next + beside - room.start > REACH {
            let end = self.next + COLD_ROOM.max(size.next_multiple_of(16));
            self.cold_room = self.next..end;
            self.next = end;
        }
        let start = self.cold_room.start;
        self.cold_room.start += size;
        start
    }

    fn place_region(&mut self, location: Location, region: Arc<Region>) {
        let bytes = region.code.len() * 4;
        assert!(bytes + COLD_ROOM < PLACING_ROOM, "a region of {bytes} bytes");
        let len = region.cold_start.map_or(bytes, |start| bytes.min(start as usize));
        let (hot, apart) = region.code.split_at(len / 4);
        let mut cold = 0..0;
        if !apart.is_empty() {
            let at = self.take_cold_room(apart.len() * 4, len);
            cold = at..at + apart.len() * 4;
            self.memory.write(at, apart);
            self.placed_apart.push(cold.clone());
        }
        let start = self.next;
        self.memory.write(start, hot);
        self.next += len;
        let cold_start = if cold.is_empty() { usize::MAX } else { len };
        let source = Source::Direct(region.clone());
        let piece = Piece { location, start, cold, cold_start, len, source };

        // What refers from one part to the other does so by the distance they had: behind each other.
        if cold_start != usize::MAX {
            let farther = ((piece.cold.start as i64 - start as i64) - len as i64) / 4;
            for &index in &region.across {
                let at = piece.at(index * 4);
                let farther = if index as usize * 4 >= len { -farther } else { farther };
                self.memory.write(at, &[moved(self.memory.read(at), farther)]);
            }
        }
        for &Relocation { offset, target } in &region.relocations {
            let at = piece.at(offset);
            let to = |to: usize| branch(at, to, false);
            let word = match target {
                LinkTarget::ReturnToDispatcher => to(self.prelude.dispatcher()),
                LinkTarget::SlowAccess => to(self.prelude.soft_access),
                LinkTarget::Exit => to(self.prelude.exit),
                LinkTarget::ExitFlagsAside => to(self.prelude.exit_flags_aside),
                LinkTarget::ExitToTarget => to(self.prelude.exit_to_target),
                LinkTarget::AddressHalf => self.address_half,
                LinkTarget::RefreshEntryTable => {
                    branch(at, self.prelude.callouts[Callout::RefreshEntryTable.index()], true)
                }
            };
            self.memory.write(at, &[word]);
        }
        let entries: Vec<_> = region.entries.iter().map(|&(entry, offset)| (entry, piece.at(offset))).collect();
        self.note_piece(piece);
        for (entry, at) in entries {
            if let std::collections::hash_map::Entry::Vacant(place) = self.entries.entry(entry) {
                place.insert(at);
                self.relink(entry, Some(at));
            }
        }
        self.link_piece();
        for &(first, last) in &region.guest_ranges {
            for page in first.0 >> 12..=last.0 >> 12 {
                self.direct_pages[page as usize / 64] |= 1 << (page % 64);
            }
        }
        assert!(self.entries.contains_key(&location), "a region has the entry it was made for");
    }

    fn note_piece(&mut self, piece: Piece) {
        if !piece.cold.is_empty() {
            self.with_cold.push(self.pieces.len() as u32);
        }
        self.pieces.push(piece);
    }

    fn end_placing(&mut self) {
        let from = self.placing_from.take().expect("placing");
        self.memory.sync(from, self.next - from);
        for apart in self.placed_apart.drain(..).filter(|apart| apart.start < from) {
            self.memory.sync(apart.start, apart.len());
        }
        self.memory.sync_words(&self.changed);
        self.changed.clear();
    }

    /// A piece of code of its own that says in the state where the Thumb code is.
    pub fn jump_to_thumb(&mut self, location: Location) -> usize {
        if let Some(&code) = self.jumps_to_thumb.get(&location) {
            return code;
        }
        if self.remaining() < PLACING_ROOM {
            self.clear();
        }
        let words = prelude::jump_to_thumb(location.pc().0, (location.0 >> 32) as u32);
        let (start, last) = (self.next, self.next + words.len() * 4);
        self.memory.write(start, &words);
        self.memory.write(last, &[branch(last, self.prelude.dispatcher(), false)]);
        self.next = last + 4;
        self.memory.sync(start, self.next - start);
        self.jumps_to_thumb.insert(location, start);
        start
    }

    // Linking

    /// The last piece goes to the code there is.
    fn link_piece(&mut self) {
        let index = self.pieces.len() - 1;
        for target in self.pieces[index].links().targets() {
            self.references.entry(target).or_default().push(index as u32);
            let to = self.get(target);
            write_links(&mut self.memory, &self.pieces[index], target, to, |_| {});
        }
    }
    /// All code that goes to a location goes to its new code, or to none.
    fn relink(&mut self, target: Location, to: Option<usize>) {
        let Some(references) = self.references.get(&target) else { return };
        for &index in references {
            let piece = &self.pieces[index as usize];
            // The processor is told of new code as a whole.
            let is_new = self.placing_from.is_some_and(|from| piece.start >= from);
            write_links(&mut self.memory, piece, target, to, |at| {
                if !is_new {
                    self.changed.push(at);
                }
            });
        }
        if self.placing_from.is_none() {
            self.memory.sync_words(&self.changed);
            self.changed.clear();
        }
    }

    // Looking up

    fn piece_at(&self, at: usize) -> Option<&Piece> {
        let piece_of = |&index: &u32| &self.pieces[index as usize];
        let after = self.with_cold.partition_point(|index| piece_of(index).cold.start <= at);
        let cold = self.with_cold[..after].last().map(piece_of).filter(|piece| piece.cold.contains(&at));
        cold.or_else(|| {
            let after = self.pieces.partition_point(|piece| piece.start <= at);
            self.pieces[..after].last().filter(|piece| piece.holds(at))
        })
    }
    /// Whether the piece with `at` in it is still the code of the location.
    pub fn is_current(&self, location: Location, at: usize) -> bool {
        let code = self.get(location);
        code.is_some_and(|code| self.piece_at(at).is_some_and(|piece| piece.holds(code)))
    }
    pub fn find(&self, at: usize) -> Option<Found<'_>> {
        let piece = self.piece_at(at)?;
        let (location, offset) = (piece.location, piece.offset_of(at));
        Some(match &piece.source {
            Source::Direct(region) => {
                let after = region.origins.partition_point(|(start, _)| *start <= offset);
                Found::Direct { location, origin: region.origins[..after].last().map(|(_, origin)| *origin) }
            }
            Source::Ir(block) => {
                let access = block.fastmem.binary_search_by_key(&offset, |access| access.offset);
                let access = access.ok().map(|index| &block.fastmem[index]);
                Found::Ir { location, access, slow_path: access.map_or(0, |access| piece.at(access.slow_path)) }
            }
        })
    }
    /// Each piece: its location, address, code, and where the code for each thing begins in it if that is known. The
    /// parts put apart are left out.
    pub fn pieces(&self) -> impl Iterator<Item = (Location, usize, &[u32], &[(u32, Origin)])> {
        self.pieces.iter().map(|piece| {
            let origins: &[_] = match &piece.source {
                Source::Direct(region) => &region.origins,
                Source::Ir(_) => &[],
            };
            (piece.location, piece.start, self.memory.words(piece.start, piece.len / 4), origins)
        })
    }

    // Throwing away

    pub fn invalidate(&mut self, addr: VAddr, len: u32) {
        if len == 0 {
            return;
        }
        let (first, last) = (addr, VAddr(addr.0.saturating_add(len - 1)));
        let gone = self.buckets.take([first..=last]);
        self.throw_away(&gone);

        // What is made directly is in much larger pieces, and there are far fewer of them: all of them are looked at, if
        // anything of theirs is in pages that have changed.
        let mut pages = first.0 >> 12..=last.0 >> 12;
        if !pages.any(|page| self.direct_pages[page as usize / 64] >> (page % 64) & 1 != 0) {
            return;
        }
        let changed = |region: &Region| region.guest_ranges.iter().any(|&(from, to)| from <= last && to >= first);
        let gone: Vec<Location> = self
            .pieces
            .iter()
            .filter(|piece| matches!(&piece.source, Source::Direct(region) if changed(region)))
            .filter(|piece| self.get(piece.location).is_some_and(|code| piece.holds(code)))
            .map(|piece| piece.location)
            .collect();
        self.throw_away(&gone);
    }

    /// The code of these locations is no longer theirs. When one of the entries of a region goes, all go. What runs at
    /// the moment may be among it: it stays where it is, but leads to nothing that is gone.
    pub fn throw_away(&mut self, locations: &[Location]) {
        for &location in locations {
            let Some(code) = self.get(location) else { continue };
            let piece = self.piece_at(code).expect("all code is of a piece");
            let entries: Vec<Location> = match &piece.source {
                Source::Ir(_) => vec![location],
                Source::Direct(region) => {
                    let current = |&&(entry, offset): &&(Location, u32)| self.get(entry) == Some(piece.at(offset));
                    region.entries.iter().filter(current).map(|(entry, _)| *entry).collect()
                }
            };
            for entry in entries {
                self.relink(entry, None);
                self.forget(entry);
                self.entries.remove(&entry);
            }
        }
    }
    /// Only what goes is forgotten: the tables are large, and a game that changes a little code now and then would
    /// otherwise look every block up anew each time.
    fn forget(&mut self, location: Location) {
        let slot = &mut self.dispatch[DispatchEntry::slot(location)];
        if slot.location == location.0 {
            *slot = DispatchEntry::EMPTY;
        }
        // The table leads to Thumb code by way of the dispatcher.
        let mode = (location.0 >> 32) as u32 & Location::FPSCR_MODES;
        if !location.thumb()
            && let Some(table) = self.tables.as_ref().and_then(|tables| tables.get(mode))
        {
            table.reset(location.pc().0);
        }
    }
}

fn write_links(
    memory: &mut CodeMemory,
    piece: &Piece,
    target: Location,
    to: Option<usize>,
    mut written: impl FnMut(usize),
) {
    for (offset, otherwise, is_call) in piece.links().to(target) {
        let at = piece.at(offset);
        let word = match (to, otherwise) {
            (Some(to), _) => branch(at, to, is_call),
            (None, Some(otherwise)) => branch(at, piece.at(otherwise), is_call),
            (None, None) => NOP,
        };
        memory.write(at, &[word]);
        written(at);
    }
}

/// A branch or the load of a literal to what is so many words farther away than it was.
fn moved(word: u32, farther: i64) -> u32 {
    let (shift, bits) = if word & 0x7C00_0000 == 0x1400_0000 { (0, 26) } else { (5, 19) };
    let mask = (1u32 << bits) - 1;
    let distance = ((word >> shift << (32 - bits)) as i32 >> (32 - bits)) as i64 + farther;
    assert!((-(1i64 << (bits - 1))..1 << (bits - 1)).contains(&distance), "the cold part is within reach");
    word & !(mask << shift) | (distance as u32 & mask) << shift
}

#[cfg(test)]
mod tests {
    use super::super::{CALLEES, FastmemAccess, Link, difference};
    use super::*;

    fn at(pc: u32) -> Location {
        Location(pc as u64)
    }
    fn placed() -> PlacedCode {
        PlacedCode::new(0, &CALLEES).unwrap()
    }
    fn target_of(code: &PlacedCode, from: usize) -> usize {
        let word = code.read(from);
        assert_eq!(word & 0x7C00_0000, 0x1400_0000, "{word:08x} is no branch");
        (from as i64 + ((word << 6) as i32 >> 6) as i64 * 4) as usize
    }
    fn block(pc: u32, words: usize, links: &[(u32, u32)]) -> Block {
        Block {
            code: vec![NOP; words],
            links: links.iter().map(|&(offset, target)| Link { offset, target: at(target) }).collect(),
            guest: vec![(VAddr(pc), 8)],
            ..Block::default()
        }
    }
    /// Two entries, 4 bytes of hot code each, and one of cold code that the first goes to.
    fn region(pc: u32, target: u32) -> Region {
        Region {
            code: vec![0x5400_0040 | 1, NOP, NOP],
            links: vec![BlockLink { target: at(target), offset: 4, is_call: false, otherwise: 8 }],
            entries: vec![(at(pc), 0), (at(pc + 4), 4)],
            guest_ranges: vec![(VAddr(pc), VAddr(pc + 7))],
            origins: vec![(0, Origin::Instruction(VAddr(pc))), (4, Origin::BlockEnd(VAddr(pc + 4))), (8, Origin::Cold)],
            cold_start: Some(8),
            across: vec![0],
            relocations: vec![Relocation { offset: 8, target: LinkTarget::Exit }],
            ..Region::default()
        }
    }

    #[test]
    fn blocks_are_linked_and_unlinked() {
        let mut code = placed();
        code.place_ir(at(0x1000), block(0x1000, 4, &[(8, 0x2000), (4, 0x1000), (0, 0x2000)]));
        let first = code.get(at(0x1000)).unwrap();
        assert_eq!([code.read(first), code.read(first + 8)], [NOP; 2]);
        assert_eq!(target_of(&code, first + 4), first, "to itself");

        code.place_ir(at(0x2000), block(0x2000, 2, &[(0, 0x1000)]));
        let second = code.get(at(0x2000)).unwrap();
        assert_eq!([target_of(&code, first), target_of(&code, first + 8)], [second; 2]);
        assert_eq!(target_of(&code, second), first);
        code.note_for_dispatch(at(0x2000), second);

        code.invalidate(VAddr(0x2004), 4);
        assert_eq!(code.get(at(0x2000)), None);
        assert_eq!([code.read(first), code.read(first + 8)], [NOP; 2]);
        assert!(code.dispatch.iter().all(|entry| entry.location == u64::MAX));
        assert_eq!(code.get(at(0x1000)), Some(first));

        code.place_ir(at(0x2000), block(0x2000, 2, &[]));
        let again = code.get(at(0x2000)).unwrap();
        assert_ne!(again, second);
        assert_eq!([target_of(&code, first), target_of(&code, first + 8)], [again; 2]);
    }

    #[test]
    fn a_region_goes_as_a_whole() {
        let mut code = placed();
        code.place_ir(at(0x1004), block(0x1004, 2, &[]));
        let known = code.get(at(0x1004)).unwrap();
        code.place_direct([
            (at(0x1000), Arc::new(region(0x1000, 0x3000))),
            (at(0x3000), Arc::new(region(0x3000, 0x1004))),
            // There is code for it by now.
            (at(0x3004), Arc::new(region(0x3004, 0))),
        ]);
        assert_eq!(code.pieces.len(), 3);
        let (first, second) = (code.get(at(0x1000)).unwrap(), code.get(at(0x3000)).unwrap());
        assert_eq!(code.get(at(0x1004)), Some(known), "the block that was there stays");
        assert_eq!(code.get(at(0x3004)), Some(second + 4));
        assert_eq!(target_of(&code, first + 4), second);
        assert_eq!(target_of(&code, second + 4), known);
        // The conditional branch still goes to the cold part, and that to the exit.
        let cold = code.pieces[1].cold.start;
        let word = code.read(first);
        assert_eq!(first as i64 + ((word << 8) as i32 >> 13) as i64 * 4, cold as i64);
        assert_eq!(target_of(&code, cold), code.prelude.exit);
        assert!(matches!(code.find(cold), Some(Found::Direct { origin: Some(Origin::Cold), .. })));
        let in_second = |found| matches!(found, Some(Found::Direct { location, .. }) if location == at(0x3000));
        assert!(in_second(code.find(second + 4)));
        assert!(code.find(code.next).is_none());

        // Another page of the same memory, then a part of the second.
        code.invalidate(VAddr(0x4000), 0x1000);
        assert!(code.get(at(0x3000)).is_some());
        code.invalidate(VAddr(0x3006), 1);
        assert_eq!((code.get(at(0x3000)), code.get(at(0x3004))), (None, None));
        assert_eq!(target_of(&code, first + 4), cold, "as long as there is no code");
        // Without its first entry, which another piece has, it is still found by the ones it has.
        code.invalidate(VAddr(0x1000), 1);
        assert_eq!(code.get(at(0x1000)), None);
    }

    #[test]
    fn regions_are_compared() {
        let kept = region(0x1000, 0x2000);
        assert_eq!(difference(&kept, &kept), None);
        let changed = |change: fn(&mut Region)| {
            let mut now = kept.clone();
            change(&mut now);
            difference(&kept, &now).unwrap()
        };
        assert_eq!(changed(|now| now.origins.truncate(2)), "other instructions (3 against 2)");
        assert_eq!(changed(|now| now.entries.clear()), "other entries");
        assert_eq!(changed(|now| now.relocations.clear()), "other relocations");
        let text = changed(|now| now.code[1] = 0x12);
        assert!(text.starts_with("code differs at word 1 of 3/3 (near Some(BlockEnd("), "{text}");
        assert!(text.ends_with("d503201f against 00000012"), "{text}");
    }

    #[test]
    fn it_begins_anew_when_it_is_full() {
        let mut code = placed();
        let len = code.range().len();
        let words = PLACING_ROOM / 4 - 1;
        for n in 0..(len / PLACING_ROOM) as u32 {
            code.place_ir(at(n * 0x100), block(n * 0x100, words, &[(0, 0)]));
            assert!(code.get(at(n * 0x100)).is_some());
        }
        assert_eq!(code.pieces.len(), 1);
        assert_eq!(code.get(at(0)), None);
        assert_eq!(code.references.len(), 1);
        code.clear();
        assert_eq!(code.next, code.first);
        // Regions leave room for those that come along.
        for n in 0..4000 {
            code.place_direct([(at(n * 16), Arc::new(region(n * 16, n * 16 + 16)))]);
        }
        assert_eq!(code.with_cold.len(), 4000);
        assert!(code.pieces.windows(2).all(|two| two[0].start < two[1].start));
        for piece in &code.pieces {
            assert!(
                code.find(piece.cold.start)
                    .is_some_and(|found| matches!(found, Found::Direct { location, .. } if location == piece.location))
            );
        }
    }

    #[test]
    fn accesses_and_constants_of_blocks() {
        let mut code = placed();
        let mut one = block(0x1000, 8, &[]);
        one.fastmem = vec![
            FastmemAccess { offset: 12, slow_path: 24, number: 7 },
            FastmemAccess { offset: 4, slow_path: 20, number: 3 },
        ];
        one.constants = vec![VAddr(0x8000)];
        one.calls = vec![(28, Callout::Svc), (24, Callout::ReturnToDispatcher)];
        code.place_ir(at(0x1000), one);
        let start = code.get(at(0x1000)).unwrap();
        let Some(Found::Ir { access: Some(access), slow_path, .. }) = code.find(start + 12) else { panic!() };
        assert_eq!((access.number, slow_path), (7, start + 24));
        assert!(matches!(code.find(start + 8), Some(Found::Ir { access: None, .. })));
        assert_eq!(code.read(start + 28) >> 26, 0x25, "a call");
        assert_eq!(target_of(&code, start + 24), code.prelude.dispatcher());
        code.invalidate(VAddr(0x8000), 4);
        assert_eq!(code.get(at(0x1000)), None);
    }
}
