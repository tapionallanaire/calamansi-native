//! the views recompiled code reads and writes guest memory through, see
//! recomp_abi::view: the guest's address space twice, a page of each
//! mapped from the physical page the read or write table has for it.
//!
//! a page is open in a view where the CPU's table has it, and closed where
//! the table holds it back, guarded, watched or not there, so that the
//! code's access faults and the handler here does what the bus would have
//! done for it: write back what the GPU drew, end a watch, note an access to
//! nothing. closing happens at once, opening on the next fault, so a page
//! watched and let go again and again with nothing of the CPU's in between
//! costs no system call but the first.
//!
//! a turn run on the side, see crate::spin, writes through a view of its
//! own, a Sandbox, which has a page only once the turn writes it.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use recomp_abi::view::{self, Access, Fault, Shared, View};
use zakuro_common::memory_map::{PAGE_BITS, PAGE_SIZE, PAGE_TABLE_ENTRIES};

use super::Memory;

const PAGE: usize = PAGE_SIZE as usize;

/// which view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Read,
    Write,
}

impl Kind {
    fn open(self) -> Access {
        match self {
            Kind::Read => Access::Read,
            Kind::Write => Access::ReadWrite,
        }
    }
}

/// the views of a memory.
pub(super) struct Views {
    read: View,
    write: View,
    /// whether each page is open in each view, read and write, a bit each,
    /// the page past the top too.
    open: [Vec<u64>; 2],
    /// what a page of nothing reads as, and where writes to it go.
    zeros: Shared,
    sink: Shared,
    /// the pages one of those stands in for, until they are placed again.
    stand_ins: BTreeSet<(usize, Kind)>,
    /// the accesses let through once on each page held back for the GPU
    /// this frame, see STEPS_A_FRAME.
    stepped: BTreeMap<(usize, Kind), u32>,
}

/// how many accesses beside what the GPU drew a page lets through once in
/// a frame before what the GPU drew there comes down instead, opening the
/// page. each costs a fault, and a game writing beside a buffer the GPU
/// keeps, Fire Emblem Awakening some 65 times a frame, would pay for every
/// one; a write-back costs more than a few, Pokémon Ultra Moon's battle
/// stepping some 4 a frame.
const STEPS_A_FRAME: u32 = 16;

/// pages in a view, the one past the top counted.
const VIEW_PAGES: usize = view::VIEW_SIZE / PAGE;

fn page_bits() -> Vec<u64> {
    vec![0; VIEW_PAGES.div_ceil(64)]
}

impl Views {
    fn new() -> std::io::Result<Views> {
        Ok(Views {
            read: View::new()?,
            write: View::new()?,
            open: [page_bits(), page_bits()],
            zeros: Shared::new(PAGE)?,
            sink: Shared::new(PAGE)?,
            stand_ins: BTreeSet::new(),
            stepped: BTreeMap::new(),
        })
    }

    fn view(&mut self, kind: Kind) -> &mut View {
        match kind {
            Kind::Read => &mut self.read,
            Kind::Write => &mut self.write,
        }
    }

    fn is_open(&self, kind: Kind, page: usize) -> bool {
        self.open[kind as usize][page / 64] & (1 << (page % 64)) != 0
    }

    fn set_open(&mut self, kind: Kind, page: usize, open: bool) {
        let word = &mut self.open[kind as usize][page / 64];
        if open {
            *word |= 1 << (page % 64);
        } else {
            *word &= !(1 << (page % 64));
        }
    }

    /// lets accesses through pages first..end, or not.
    fn protect(&mut self, kind: Kind, first: usize, end: usize, open: bool) {
        let access = if open { kind.open() } else { Access::None };
        if let Err(error) = self.view(kind).protect(first * PAGE, (end - first) * PAGE, access) {
            panic!("pages 0x{first:X} to 0x{end:X} of the {kind:?} view can't be made {access:?}: {error}");
        }
        for page in first..end {
            self.set_open(kind, page, open);
        }
    }

    /// zeros, or the sink, at a page of nothing.
    fn stand_in(&mut self, kind: Kind, page: usize) -> bool {
        let (backing, access) = match kind {
            Kind::Read => (&self.zeros, Access::Read),
            Kind::Write => (&self.sink, Access::ReadWrite),
        };
        let view = match kind {
            Kind::Read => &mut self.read,
            Kind::Write => &mut self.write,
        };
        if let Err(error) = view.map(page * PAGE, backing, 0, PAGE, access) {
            log::error!("no stand-in for page 0x{page:X} of the {kind:?} view: {error}");
            return false;
        }
        self.stand_ins.insert((page, kind));
        self.set_open(kind, page, true);
        true
    }
}

impl Memory {
    /// what recompiled code reading and writing memory as memory says goes
    /// through: the views, or the CPU's page tables.
    pub(crate) fn reach(&mut self, memory: recomp_abi::Memory) -> (*mut u8, *mut u8) {
        match memory {
            recomp_abi::Memory::Views => self.views(),
            recomp_abi::Memory::PageTables => {
                let (read, write) = self.page_tables();
                (read as *mut u8, write as *mut u8)
            }
        }
    }

    /// where guest address 0 is in the views recompiled code reads and
    /// writes through, made the first time it runs, with every page as the
    /// tables have it.
    pub fn views(&mut self) -> (*mut u8, *mut u8) {
        if self.views.is_none() {
            let views = Views::new().unwrap_or_else(|error| panic!("no views of the guest's memory for recompiled code: {error}"));
            self.views = Some(Box::new(views));
            self.place(0, PAGE_TABLE_ENTRIES);
        }
        let views = self.views.as_ref().expect("views just made");
        (views.read.base(), views.write.base())
    }

    /// maps pages first..end of both views as the tables have them now, in
    /// place of whatever was there, a stand-in too.
    pub(super) fn place(&mut self, first: usize, end: usize) {
        let Memory { views, read_table, write_table, cpu_read_table, cpu_write_table, phys, .. } = self;
        let Some(views) = views else { return };
        for (kind, table, cpu) in [(Kind::Read, &*read_table, &*cpu_read_table), (Kind::Write, &*write_table, &*cpu_write_table)] {
            let mut page = first;
            while page < end {
                let start = page;
                let at = table[page];
                if at.is_null() {
                    while page < end && table[page].is_null() {
                        page += 1;
                    }
                    if let Err(error) = views.view(kind).unmap(start * PAGE, (page - start) * PAGE) {
                        panic!("pages 0x{start:X} to 0x{page:X} of the {kind:?} view can't be unmapped: {error}");
                    }
                    for page in start..page {
                        views.set_open(kind, page, false);
                    }
                    continue;
                }
                let Some((shared, offset)) = phys.shared_of(at) else {
                    panic!("page 0x{page:X} of the {kind:?} table points at no memory of the console's");
                };
                let open = !cpu[page].is_null();
                // a run of pages one after another in the same memory, all
                // open or all closed, goes in as one mapping
                page += 1;
                while page < end
                    && table[page] == at.wrapping_add((page - start) * PAGE)
                    && offset + (page - start + 1) * PAGE <= shared.len()
                    && !cpu[page].is_null() == open
                {
                    page += 1;
                }
                let access = if open { kind.open() } else { Access::None };
                if let Err(error) = views.view(kind).map(start * PAGE, shared, offset, (page - start) * PAGE, access) {
                    panic!("pages 0x{start:X} to 0x{page:X} of the {kind:?} view can't be mapped: {error}");
                }
                for page in start..page {
                    views.set_open(kind, page, open);
                }
            }
            views.stand_ins.retain(|&(page, which)| which != kind || page < first || page >= end);
        }
    }

    /// has the CPU's table hold back pages first..end from now on, or let
    /// them through again, where something is mapped there. a page held
    /// back closes in the view at once, one let through opens at the next
    /// fault there.
    pub(super) fn set_cpu_pages(&mut self, kind: Kind, first: usize, end: usize, through: bool) {
        let (table, cpu) = match kind {
            Kind::Read => (&self.read_table, &mut self.cpu_read_table),
            Kind::Write => (&self.write_table, &mut self.cpu_write_table),
        };
        for page in first..end {
            cpu[page] = if through { table[page] } else { std::ptr::null_mut() };
        }
        if through {
            return;
        }
        let Some(views) = &mut self.views else { return };
        // the open pages with something mapped, in runs, so a page of
        // nothing doesn't take an access it hasn't got
        let mut page = first;
        while page < end {
            if table[page].is_null() || !views.is_open(kind, page) || views.stand_ins.contains(&(page, kind)) {
                page += 1;
                continue;
            }
            let start = page;
            while page < end && !table[page].is_null() && views.is_open(kind, page) && !views.stand_ins.contains(&(page, kind)) {
                page += 1;
            }
            views.protect(kind, start, page, false);
        }
    }

    /// a frame ended: each page held back for the GPU lets accesses
    /// through once again, see STEPS_A_FRAME.
    pub(crate) fn frame_ended(&mut self) {
        if let Some(views) = &mut self.views {
            views.stepped.clear();
        }
    }

    /// takes back every stand-in, so the next access to nothing faults
    /// again and counts.
    pub(crate) fn take_back_stand_ins(&mut self) {
        let Some(views) = &mut self.views else { return };
        for (page, kind) in std::mem::take(&mut views.stand_ins) {
            if page < PAGE_TABLE_ENTRIES {
                // the table's own mapping, closed, where something is there
                self.place(page, page + 1);
                continue;
            }
            let views = self.views.as_mut().expect("views with stand-ins");
            if let Err(error) = views.view(kind).unmap(page * PAGE, PAGE) {
                panic!("the page past the top of the {kind:?} view can't be unmapped: {error}");
            }
            views.set_open(kind, page, false);
        }
    }

    /// a fault of recompiled code at a host address: what the bus does for
    /// the access, which then goes again, or goes through once where once
    /// says the system can. Not when the address is in neither view, or
    /// nothing the access needs can be done, which ends the process with the
    /// fault. side is the turn running on the side, if one is.
    fn fault(&mut self, address: usize, mut side: Option<&mut Sandbox>, once: bool) -> Fault {
        let Some(views) = &self.views else { return Fault::Not };
        let (kind, at) = match (views.read.offset(address), views.write.offset(address)) {
            (Some(at), _) => (Kind::Read, at),
            (_, Some(at)) => (Kind::Write, at),
            _ => return Fault::Not,
        };
        // an access across pages may fault at its start on the open first
        // page: the next one is what it needs then
        let page = at / PAGE;
        match self.page_fault(kind, page, at as u32, side.as_deref_mut(), once) {
            Fault::Not if page + 1 < VIEW_PAGES => self.page_fault(kind, page + 1, ((page + 1) * PAGE) as u32, side, once),
            handled => handled,
        }
    }

    /// the access of a fault needing page, at address in the guest: done
    /// whatever it needs, or Not where the page is fine already.
    fn page_fault(&mut self, kind: Kind, page: usize, address: u32, side: Option<&mut Sandbox>, once: bool) -> Fault {
        let views = self.views.as_mut().expect("views that faulted");
        if views.is_open(kind, page) {
            return Fault::Not;
        }
        let index = page % PAGE_TABLE_ENTRIES;
        let mapped = page < PAGE_TABLE_ENTRIES && !self.table(kind)[index].is_null();
        if !mapped {
            self.note_fault(address);
            return again(self.views.as_mut().expect("views that faulted").stand_in(kind, page));
        }
        if self.cpu_table(kind)[index].is_null() {
            let base = (index as u32) << PAGE_BITS;
            let on_the_side = side.is_some();
            match (self.gpu_sync.is_some(), side) {
                // what the GPU drew comes down before the code reads or
                // writes over it: where the access can go through once,
                // only what it can reach, the widest access from address to
                // the page's end, and the page stays held back for the rest
                // of it, so a write beside a buffer the GPU drew doesn't
                // wait for the whole page's; otherwise the whole page's, all
                // being one fault
                (true, _) => {
                    let (from, len) = match once {
                        true => (address, (view::WIDEST_ACCESS as u32).min(PAGE_SIZE - (address & (PAGE_SIZE - 1)))),
                        false => (base, PAGE_SIZE),
                    };
                    match kind {
                        Kind::Read => self.unguard(from, len),
                        Kind::Write => {
                            self.wrote_page(base);
                            self.unguard_writes(from, len);
                        }
                    }
                    if once && self.cpu_table(kind)[index].is_null() {
                        let views = self.views.as_mut().expect("views that faulted");
                        let steps = views.stepped.entry((page, kind)).or_insert(0);
                        *steps += 1;
                        // a turn on the side doesn't write back what the
                        // GPU drew, see below
                        if *steps <= STEPS_A_FRAME || on_the_side {
                            let page = views.view(kind).base() as usize + page * PAGE;
                            return Fault::Once { page, alias: self.table(kind)[index] };
                        }
                        match kind {
                            Kind::Read => self.unguard(base, PAGE_SIZE),
                            Kind::Write => self.unguard_writes(base, PAGE_SIZE),
                        }
                    }
                }
                // a write of a turn on the side ending a watch only
                (false, _) if kind == Kind::Write && !super::guarded_page(&self.write_guards, index) => self.wrote_page(base),
                // a turn on the side, which runs inside an svc, where
                // nothing comes down: it reads what isn't there yet, so it
                // fails, and the rest of it reads zeros
                (false, Some(side)) => {
                    side.failed = true;
                    return again(self.views.as_mut().expect("views that faulted").stand_in(kind, page));
                }
                (false, None) => {
                    log::error!("recompiled code {kind:?} 0x{address:08X}, held back for the GPU, with no GPU to sync");
                    return Fault::Not;
                }
            }
            if self.cpu_table(kind)[index].is_null() {
                log::error!("recompiled code {kind:?} 0x{address:08X}, still held back after the GPU synced");
                return Fault::Not;
            }
        }
        self.views.as_mut().expect("views that faulted").protect(kind, page, page + 1, true);
        Fault::Again
    }

    fn table(&self, kind: Kind) -> &[*mut u8] {
        match kind {
            Kind::Read => &self.read_table,
            Kind::Write => &self.write_table,
        }
    }

    fn cpu_table(&self, kind: Kind) -> &[*mut u8] {
        match kind {
            Kind::Read => &self.cpu_read_table,
            Kind::Write => &self.cpu_write_table,
        }
    }
}

// -- turns run on the side -------------------------------------------------

/// where a turn run on the side writes: the guest's own pages, each with
/// what it held before the turn's first write, to be put back after. code
/// reaching memory through views writes through a view of its own with a
/// page only where the turn wrote, code compiled with page tables through a
/// write table with no page, which has it write every byte through write.
/// a page the CPU doesn't write plainly, held back or not there, is no
/// polling loop's: writing it fails the turn, and the write goes to a sink,
/// or nowhere.
pub(crate) struct Sandbox {
    /// the view and its sink, made the first time code reaching memory
    /// through views runs on the side.
    view: Option<(View, Shared)>,
    /// the empty write table, made the first time code compiled with page
    /// tables runs on the side.
    table: Vec<*mut u8>,
    /// the pages written since put_back, the first used of them, the rest
    /// kept for their room.
    touched: Vec<Touched>,
    used: usize,
    /// pages the sink stands in at.
    sunk: Vec<usize>,
    /// whether the turn did what no polling loop does.
    pub(crate) failed: bool,
}

/// a page a turn on the side wrote, where the host has it and what it held.
struct Touched {
    page: usize,
    at: *mut u8,
    before: Box<[u8; PAGE]>,
}

/// bytes of a page, a bit each.
pub(crate) type Bytes = [u64; PAGE / 64];

impl Sandbox {
    pub(crate) fn new() -> Sandbox {
        Sandbox {
            view: None,
            table: Vec::new(),
            touched: Vec::new(),
            used: 0,
            sunk: Vec::new(),
            failed: false,
        }
    }

    /// what the turn's code writes through, as it reaches memory.
    pub(crate) fn reach(&mut self, memory: recomp_abi::Memory) -> *mut u8 {
        match memory {
            recomp_abi::Memory::Views => {
                let (view, _) = self.view.get_or_insert_with(|| {
                    let view = View::new().unwrap_or_else(|error| panic!("no view for turns on the side: {error}"));
                    let sink = Shared::new(PAGE).unwrap_or_else(|error| panic!("no sink for turns on the side: {error}"));
                    (view, sink)
                });
                view.base()
            }
            recomp_abi::Memory::PageTables => {
                if self.table.is_empty() {
                    self.table = vec![std::ptr::null_mut(); PAGE_TABLE_ENTRIES];
                }
                self.table.as_mut_ptr().cast()
            }
        }
    }

    fn has(&self, page: usize) -> bool {
        self.touched[..self.used].iter().any(|touched| touched.page == page) || self.sunk.contains(&page)
    }

    /// a write of the turn faulting at a host address, in this view or not.
    fn fault(&mut self, memory: &mut Memory, address: usize) -> bool {
        let Some(at) = self.view.as_ref().and_then(|(view, _)| view.offset(address)) else { return false };
        let page = at / PAGE;
        if !self.has(page) {
            return self.open(memory, page);
        }
        page + 1 < VIEW_PAGES && !self.has(page + 1) && self.open(memory, page + 1)
    }

    /// has the turn write page for real from now on, or the sink.
    fn open(&mut self, memory: &mut Memory, page: usize) -> bool {
        let at = if page < PAGE_TABLE_ENTRIES { memory.cpu_write_table[page] } else { std::ptr::null_mut() };
        let backing = (!at.is_null()).then(|| memory.phys.shared_of(at)).flatten();
        let (view, sink) = self.view.as_mut().expect("a view the turn faulted in");
        let Some((shared, offset)) = backing else {
            self.failed = true;
            if let Err(error) = view.map(page * PAGE, sink, 0, PAGE, Access::ReadWrite) {
                log::error!("no sink at page 0x{page:X} for a turn on the side: {error}");
                return false;
            }
            self.sunk.push(page);
            return true;
        };
        if let Err(error) = view.map(page * PAGE, shared, offset, PAGE, Access::ReadWrite) {
            log::error!("page 0x{page:X} can't be written on the side: {error}");
            return false;
        }
        self.note(memory, page, at);
        true
    }

    /// a write of the turn's code compiled with page tables: len bytes of
    /// value at address, made for real, each page noted first.
    pub(crate) fn write(&mut self, memory: &Memory, address: u32, value: u32, len: usize) {
        for (i, &byte) in value.to_le_bytes()[..len].iter().enumerate() {
            let address = address.wrapping_add(i as u32);
            let page = (address >> PAGE_BITS) as usize;
            let at = match self.touched[..self.used].iter().rev().find(|touched| touched.page == page) {
                Some(touched) => touched.at,
                None => {
                    let at = memory.cpu_write_table[page];
                    if at.is_null() {
                        self.failed = true;
                        return;
                    }
                    self.note(memory, page, at);
                    at
                }
            };
            // SAFETY: a byte of a whole page of the console's memory
            unsafe { *at.add(address as usize & (PAGE - 1)) = byte };
        }
    }

    /// notes page, at at in the console's memory, as written from now on,
    /// with what it holds.
    fn note(&mut self, memory: &Memory, page: usize, at: *mut u8) {
        if self.used == self.touched.len() {
            self.touched.push(Touched { page, at, before: Box::new([0; PAGE]) });
        }
        let touched = &mut self.touched[self.used];
        self.used += 1;
        (touched.page, touched.at) = (page, at);
        // SAFETY: a whole page of the console's memory
        touched.before.copy_from_slice(unsafe { std::slice::from_raw_parts(at, PAGE) });
        // what the interpreter wrote there for the turn already is not what
        // the page held
        if memory.logged_any() {
            let base = (page as u32) << PAGE_BITS;
            for (address, old) in memory.logged_old() {
                if address & !(PAGE_SIZE - 1) == base {
                    touched.before[(address & (PAGE_SIZE - 1)) as usize] = old;
                }
            }
        }
    }

    /// the bytes of each page the turns since put_back left other than they
    /// were, a bit each.
    fn differing(&self) -> impl Iterator<Item = (u32, Bytes)> + '_ {
        self.touched[..self.used].iter().map(|touched| {
            // SAFETY: a whole page of the console's memory, there while the
            // turns ran and since
            let now = unsafe { std::slice::from_raw_parts(touched.at, PAGE) };
            let mut bytes = [0u64; PAGE / 64];
            for (offset, (&now, &before)) in now.iter().zip(touched.before.iter()).enumerate() {
                if now != before {
                    bytes[offset / 64] |= 1 << (offset % 64);
                }
            }
            (touched.page as u32, bytes)
        })
    }

    /// each byte the turns run since put_back changed, with what it holds
    /// now, by address, what the interpreter wrote for their code too.
    pub(crate) fn changed(&self, memory: &mut Memory) -> Vec<(u32, u8)> {
        let mut changed = Vec::new();
        for (touched, (page, bytes)) in self.touched[..self.used].iter().zip(self.differing()) {
            for (word, &bits) in bytes.iter().enumerate() {
                let mut bits = bits;
                while bits != 0 {
                    let offset = word * 64 + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    // SAFETY: as in differing
                    changed.push(((page << PAGE_BITS) | offset as u32, unsafe { *touched.at.add(offset) }));
                }
            }
        }
        if memory.logged_any() {
            for (address, old) in memory.logged_old() {
                let mut now = [0u8];
                memory.read_bytes(address, &mut now);
                if now[0] != old {
                    changed.push((address, now[0]));
                }
            }
        }
        changed.sort_unstable();
        changed.dedup();
        changed
    }

    /// the bytes the turns run since put_back changed, the interpreter's
    /// writes for their code too, by page. a byte written with what it
    /// held already counts as unwritten, in every turn alike.
    pub(crate) fn written(&self, memory: &Memory) -> Vec<(u32, Bytes)> {
        let mut written: Vec<(u32, Bytes)> = self.differing().filter(|(_, bytes)| bytes.iter().any(|&bits| bits != 0)).collect();
        written.sort_unstable_by_key(|&(page, _)| page);
        if memory.logged_any() {
            for (address, _) in memory.logged_old() {
                let page = address >> PAGE_BITS;
                let index = match written.binary_search_by_key(&page, |&(page, _)| page) {
                    Ok(index) => index,
                    Err(index) => {
                        written.insert(index, (page, [0; PAGE / 64]));
                        index
                    }
                };
                let offset = (address & (PAGE_SIZE - 1)) as usize;
                written[index].1[offset / 64] |= 1 << (offset % 64);
            }
        }
        written
    }

    /// puts back what the turns run since wrote, what the interpreter wrote
    /// for their code first, and forgets them.
    pub(crate) fn put_back(&mut self, memory: &mut Memory) {
        memory.undo_writes();
        // last touched first: a page touched again through another address
        // of the same memory took its copy after the first one's writes,
        // which the first one's copy, put back last, undoes
        for touched in self.touched[..self.used].iter().rev() {
            // SAFETY: as in differing
            unsafe { std::ptr::copy_nonoverlapping(touched.before.as_ptr(), touched.at, PAGE) };
        }
        self.close();
    }

    /// leaves no page in the view.
    fn close(&mut self) {
        let pages = self.touched[..self.used].iter().map(|touched| touched.page).chain(self.sunk.drain(..)).collect::<Vec<_>>();
        if let Some((view, _)) = &mut self.view {
            for page in pages {
                if let Err(error) = view.unmap(page * PAGE, PAGE) {
                    panic!("page 0x{page:X} of the view for turns on the side can't be unmapped: {error}");
                }
            }
        }
        self.used = 0;
    }
}

// -- the fault handler -----------------------------------------------------

thread_local! {
    /// the memory recompiled code runs on in this thread, and the turn it
    /// runs on the side, if it does.
    static RUNNING: Cell<(*mut Memory, *mut Sandbox)> = const { Cell::new((std::ptr::null_mut(), std::ptr::null_mut())) };
}

/// recompiled code running on a memory in this thread, until dropped, when
/// what ran before goes on.
pub(crate) struct Running {
    before: (*mut Memory, *mut Sandbox),
}

/// has faults in memory's views, and side's, go to them while the code
/// runs in this thread.
///
/// # Safety
///
/// memory and side have to stay where they are until the Running drops,
/// touched only by the code running and what it calls.
pub(crate) unsafe fn running(memory: *mut Memory, side: *mut Sandbox) -> Running {
    if let Err(error) = view::on_fault(on_fault) {
        panic!("faults of recompiled code can't be handled: {error}");
    }
    Running { before: RUNNING.replace((memory, side)) }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.set(self.before);
    }
}

/// a fault in a view, in the thread that made it.
fn on_fault(address: usize, once: bool) -> Fault {
    let (memory, side) = RUNNING.get();
    if memory.is_null() {
        return Fault::Not;
    }
    // SAFETY: running made them the code's, which is what faulted, in
    // the middle of an access, holding no borrow of either
    let (memory, side) = unsafe { (&mut *memory, side.as_mut()) };
    match side {
        Some(side) if side.view.as_ref().is_some_and(|(view, _)| view.offset(address).is_some()) => again(side.fault(memory, address)),
        side => memory.fault(address, side, once),
    }
}

/// the access goes again when what it needed was done.
fn again(done: bool) -> Fault {
    if done { Fault::Again } else { Fault::Not }
}

#[cfg(test)]
mod tests {
    use super::super::{GpuSync, MemoryRegion, MemoryState, Permission};
    use super::*;
    use std::sync::atomic::{compiler_fence, Ordering};
    use zakuro_cpu::Bus;

    /// a GPU that writes back 0xAB over what it is asked for, counting.
    struct Drawn {
        asked: u32,
    }

    unsafe fn write_back(gpu: *mut (), _linear_base: u32, memory: &mut Memory, addr: u32, len: u32) {
        let drawn = unsafe { &mut *(gpu as *mut Drawn) };
        drawn.asked += 1;
        memory.write_bytes(addr, &vec![0xAB; len as usize]);
    }

    /// memory with three pages at 0x1F00_0000, RW.
    fn memory() -> Box<Memory> {
        let mut memory = Box::new(Memory::new(false, 0x0400_0000));
        let block = memory.phys.allocate(MemoryRegion::Application, 0x3000).unwrap();
        memory.map(0x1F00_0000, block.addr, 0x3000, Permission::RW, MemoryState::Private);
        memory
    }

    /// an access of the code's while it runs. the compiler sees no tie
    /// between it and RUNNING, so unfenced it may move the access out of
    /// the run, where its fault is no one's; the code itself is called
    /// through C, which it can't move anything across.
    fn in_the_run<T>(access: impl FnOnce() -> T) -> T {
        compiler_fence(Ordering::SeqCst);
        let value = access();
        compiler_fence(Ordering::SeqCst);
        value
    }

    /// a read of recompiled code, through the read view, the way the code
    /// makes it: one access.
    fn code_read32(memory: &mut Memory, address: u32) -> u32 {
        let (read, _) = memory.views();
        let memory: *mut Memory = memory;
        // SAFETY: the memory outlives the access, which nothing else holds
        // it for, and the view covers every address
        unsafe {
            let _running = running(memory, std::ptr::null_mut());
            in_the_run(|| read.add(address as usize).cast::<u32>().read_unaligned())
        }
    }

    /// a write of recompiled code, through the write view, or the
    /// sandbox's when there is one.
    fn code_write32(memory: &mut Memory, sandbox: Option<&mut Sandbox>, address: u32, value: u32) {
        let (_, write) = memory.views();
        let (write, sandbox) = match sandbox {
            Some(sandbox) => (sandbox.reach(recomp_abi::Memory::Views), sandbox as *mut Sandbox),
            None => (write, std::ptr::null_mut()),
        };
        let memory: *mut Memory = memory;
        // SAFETY: as in code_read32
        unsafe {
            let _running = running(memory, sandbox);
            in_the_run(|| write.add(address as usize).cast::<u32>().write_unaligned(value));
        }
    }

    /// the code reads and writes the guest's memory where it is, and an
    /// access to nothing reads zeros or goes nowhere, counted once until
    /// the stand-ins are taken back.
    #[test]
    fn the_code_reaches_memory_through_the_views() {
        let mut memory = memory();
        code_write32(&mut memory, None, 0x1F00_1FFE, 0x1234_5678);
        assert_eq!(memory.read32(0x1F00_1FFE), 0x1234_5678);
        memory.write32(0x1F00_0010, 7);
        assert_eq!(code_read32(&mut memory, 0x1F00_0010), 7);

        assert_eq!(code_read32(&mut memory, 0x0130_7080), 0);
        assert_eq!(code_read32(&mut memory, 0x0130_7084), 0);
        assert_eq!(memory.faulted(), 1);
        code_write32(&mut memory, None, 0x0130_7080, 5);
        assert_eq!(memory.faulted(), 2);
        assert_eq!(code_read32(&mut memory, 0x0130_7080), 0, "a write to nothing goes nowhere");
        memory.take_back_stand_ins();
        assert_eq!(code_read32(&mut memory, 0x0130_7080), 0);
        assert_eq!(memory.faulted(), 3);
        // a page mapped where a stand-in was is the page
        let block = memory.phys.allocate(MemoryRegion::Application, 0x1000).unwrap();
        memory.map(0x0130_7000, block.addr, 0x1000, Permission::RW, MemoryState::Private);
        code_write32(&mut memory, None, 0x0130_7080, 9);
        assert_eq!(memory.read32(0x0130_7080), 9);
        // read only
        memory.map(0x0130_8000, block.addr, 0x1000, Permission::READ, MemoryState::Private);
        code_write32(&mut memory, None, 0x0130_8080, 1);
        assert_eq!(code_read32(&mut memory, 0x0130_8080), 9);
        assert_eq!(memory.faulted(), 4);
    }

    /// a read of the code where the GPU drew has the drawing written back
    /// first, and a write the same before it lands, until the GPU draws
    /// there again, an access running onto a guarded page too. where the
    /// system can let an access through once, only the drawing the access
    /// can reach comes down, one beside it going through with the page
    /// still held back; elsewhere the whole page's.
    #[test]
    fn the_code_syncs_with_what_the_gpu_drew() {
        let mut memory = memory();
        let mut drawn = Drawn { asked: 0 };
        let gpu = &mut drawn as *mut Drawn as *mut ();
        // SAFETY: drawn outlives the accesses below, which are all that use it
        unsafe { memory.set_gpu_sync(GpuSync { gpu, linear_base: 0, sync: write_back, sync_write: write_back }) };
        let beside = if view::ONCE { 0 } else { 1 };
        let held_back = |memory: &Memory, kind: Kind, address: u32| !memory.views.as_ref().unwrap().is_open(kind, (address >> PAGE_BITS) as usize);

        memory.guard_cpu_reads(0x1F00_1100, 0x10);
        assert_eq!(code_read32(&mut memory, 0x1F00_0000), 0);
        assert_eq!(drawn.asked, 0);
        assert_eq!(code_read32(&mut memory, 0x1F00_1800), 0, "the rest of the page");
        assert_eq!(code_read32(&mut memory, 0x1F00_10F0), 0, "just short of the drawing");
        assert_eq!(drawn.asked, beside);
        assert_eq!(held_back(&memory, Kind::Read, 0x1F00_1000), view::ONCE);
        assert_eq!(code_read32(&mut memory, 0x1F00_10FE), 0xABAB_0000, "a read reaching into the drawing");
        assert_eq!(drawn.asked, 1);
        assert_eq!(code_read32(&mut memory, 0x1F00_1100), 0xABAB_ABAB);
        assert_eq!(drawn.asked, 1);
        assert!(!held_back(&memory, Kind::Read, 0x1F00_1000), "nothing guarded is left on the page");
        // across onto a guarded page
        memory.guard_cpu_reads(0x1F00_2000, 4);
        assert_eq!(code_read32(&mut memory, 0x1F00_1FFE), 0xABAB_0000);
        assert_eq!(drawn.asked, 2);

        memory.guard_cpu_writes(0x1F00_0100, 8);
        code_write32(&mut memory, None, 0x1F00_0800, 5);
        code_write32(&mut memory, None, 0x1F00_0804, 6);
        assert_eq!(drawn.asked, 2 + beside, "writes beside the drawing");
        assert_eq!((memory.read32(0x1F00_0800), memory.read32(0x1F00_0804)), (5, 6));
        assert_eq!(held_back(&memory, Kind::Write, 0x1F00_0000), view::ONCE);
        code_write32(&mut memory, None, 0x1F00_00FE, 0x1234_5678);
        assert_eq!(drawn.asked, 3, "a write reaching into the drawing");
        assert_eq!(memory.read32(0x1F00_0100), 0xABAB_1234, "lands over what came down");
        code_write32(&mut memory, None, 0x1F00_0104, 0x1234_5678);
        assert_eq!(drawn.asked, 3);
        assert_eq!(memory.read32(0x1F00_0104), 0x1234_5678);
        memory.clear_gpu_sync();
    }

    /// writes beside what the GPU drew go through once STEPS_A_FRAME times
    /// a frame, the next has the drawing come down and opens the page, and
    /// the count starts again with the next frame.
    #[test]
    fn many_writes_beside_the_drawing_have_it_come_down() {
        if !view::ONCE {
            return;
        }
        let mut memory = memory();
        let mut drawn = Drawn { asked: 0 };
        let gpu = &mut drawn as *mut Drawn as *mut ();
        // SAFETY: as in the_code_syncs_with_what_the_gpu_drew
        unsafe { memory.set_gpu_sync(GpuSync { gpu, linear_base: 0, sync: write_back, sync_write: write_back }) };
        let held_back = |memory: &Memory| !memory.views.as_ref().unwrap().is_open(Kind::Write, 0x1F000);
        for frame in 0..2 {
            memory.guard_cpu_writes(0x1F00_0100, 8);
            for value in 0..STEPS_A_FRAME {
                code_write32(&mut memory, None, 0x1F00_0800, value);
            }
            assert_eq!(drawn.asked, frame, "beside, let through once");
            assert!(held_back(&memory));
            code_write32(&mut memory, None, 0x1F00_0804, 7);
            assert_eq!(drawn.asked, frame + 1, "one more comes down first");
            assert!(!held_back(&memory));
            assert_eq!((memory.read32(0x1F00_0800), memory.read32(0x1F00_0804)), (STEPS_A_FRAME - 1, 7));
            assert_eq!(memory.read32(0x1F00_0100), 0xABAB_ABAB);
            memory.frame_ended();
        }
        memory.clear_gpu_sync();
    }

    /// a write beside what the GPU drew, let through once, still ends a
    /// watch over the page, each time.
    #[test]
    fn a_write_let_through_once_ends_a_watch() {
        let mut memory = memory();
        let mut drawn = Drawn { asked: 0 };
        let gpu = &mut drawn as *mut Drawn as *mut ();
        // SAFETY: as in the_code_syncs_with_what_the_gpu_drew
        unsafe { memory.set_gpu_sync(GpuSync { gpu, linear_base: 0, sync: write_back, sync_write: write_back }) };
        let paddr = memory.mapping_at(0x1F00_0000).unwrap().paddr;
        memory.guard_cpu_writes(0x1F00_0100, 8);
        for value in 1..3 {
            let watch = memory.watch_physical(paddr, 0x1000);
            code_write32(&mut memory, None, 0x1F00_0800, value);
            assert!(!memory.unchanged_physical(paddr, 0x1000, watch));
            assert_eq!(memory.read32(0x1F00_0800), value);
        }
        memory.clear_gpu_sync();
    }

    /// a write of the code ends a watch over the page, which it then
    /// writes fast until watched again.
    #[test]
    fn a_write_of_the_code_ends_a_watch() {
        let mut memory = memory();
        let paddr = memory.mapping_at(0x1F00_0000).unwrap().paddr;
        for _ in 0..2 {
            let watch = memory.watch_physical(paddr + 0x1000, 0x1000);
            code_write32(&mut memory, None, 0x1F00_0FFC, 1);
            assert!(memory.unchanged_physical(paddr + 0x1000, 0x1000, watch));
            code_write32(&mut memory, None, 0x1F00_1010, 2);
            assert!(!memory.unchanged_physical(paddr + 0x1000, 0x1000, watch));
            assert_eq!(memory.read32(0x1F00_1010), 2);
        }
    }

    /// a turn on the side writes for real, noting what it changed, until
    /// put back, and a page held back or not there fails it without a
    /// change.
    #[test]
    fn a_turn_on_the_side_writes_until_put_back() {
        let mut memory = memory();
        memory.write32(0x1F00_0010, 7);
        let mut sandbox = Sandbox::new();
        code_write32(&mut memory, Some(&mut sandbox), 0x1F00_0010, 8);
        code_write32(&mut memory, Some(&mut sandbox), 0x1F00_0FFE, 0x0102_0304);
        code_write32(&mut memory, Some(&mut sandbox), 0x1F00_0020, 0);
        assert!(!sandbox.failed);
        assert_eq!(memory.read32(0x1F00_0010), 8);
        assert_eq!(memory.read16(0x1F00_1000), 0x0102);
        let changed = sandbox.changed(&mut memory);
        assert_eq!(changed, [(0x1F00_0010, 8), (0x1F00_0FFE, 4), (0x1F00_0FFF, 3), (0x1F00_1000, 2), (0x1F00_1001, 1)]);
        let written = sandbox.written(&memory);
        assert_eq!(written.iter().map(|&(page, _)| page).collect::<Vec<_>>(), [0x1F000, 0x1F001]);
        assert_eq!(written[0].1[0], 1 << 0x10, "a zero written over a zero counts as unwritten");
        sandbox.put_back(&mut memory);
        assert_eq!(memory.read32(0x1F00_0010), 7);
        assert_eq!(memory.read32(0x1F00_0FFC), 0);
        assert!(sandbox.changed(&mut memory).is_empty());

        // one page written through two addresses of it
        let paddr = memory.mapping_at(0x1F00_0000).unwrap().paddr;
        memory.map(0x1E00_0000, paddr, 0x1000, Permission::RW, MemoryState::Private);
        code_write32(&mut memory, Some(&mut sandbox), 0x1F00_0010, 8);
        code_write32(&mut memory, Some(&mut sandbox), 0x1E00_0020, 9);
        assert_eq!((memory.read32(0x1F00_0010), memory.read32(0x1F00_0020)), (8, 9));
        sandbox.put_back(&mut memory);
        assert_eq!((memory.read32(0x1F00_0010), memory.read32(0x1F00_0020)), (7, 0), "both writes put back");

        memory.watch_physical(paddr + 0x2000, 4);
        code_write32(&mut memory, Some(&mut sandbox), 0x1F00_2000, 1);
        code_write32(&mut memory, Some(&mut sandbox), 0x0130_7000, 1);
        assert!(sandbox.failed);
        assert_eq!(memory.read32(0x1F00_2000), 0);
        sandbox.put_back(&mut memory);
    }

    /// the same for a turn of code compiled with page tables, which writes
    /// every byte through Sandbox::write.
    #[test]
    fn a_turn_on_the_side_with_page_tables_writes_until_put_back() {
        let mut memory = memory();
        memory.write32(0x1F00_0010, 7);
        let mut sandbox = Sandbox::new();
        let table = sandbox.reach(recomp_abi::Memory::PageTables).cast::<*mut u8>();
        // SAFETY: the sandbox's write table, an entry for every page
        assert!((0..PAGE_TABLE_ENTRIES).all(|page| unsafe { *table.add(page) }.is_null()), "a write table with no page");
        sandbox.write(&memory, 0x1F00_0010, 8, 4);
        sandbox.write(&memory, 0x1F00_0FFE, 0x0102_0304, 4);
        sandbox.write(&memory, 0x1F00_0020, 0, 4);
        assert!(!sandbox.failed);
        assert_eq!(memory.read32(0x1F00_0010), 8);
        assert_eq!(memory.read16(0x1F00_1000), 0x0102);
        let changed = sandbox.changed(&mut memory);
        assert_eq!(changed, [(0x1F00_0010, 8), (0x1F00_0FFE, 4), (0x1F00_0FFF, 3), (0x1F00_1000, 2), (0x1F00_1001, 1)]);
        let written = sandbox.written(&memory);
        assert_eq!(written.iter().map(|&(page, _)| page).collect::<Vec<_>>(), [0x1F000, 0x1F001]);
        sandbox.put_back(&mut memory);
        assert_eq!(memory.read32(0x1F00_0010), 7);
        assert_eq!(memory.read32(0x1F00_0FFC), 0);
        assert!(sandbox.changed(&mut memory).is_empty());

        // one page written through two addresses of it
        let paddr = memory.mapping_at(0x1F00_0000).unwrap().paddr;
        memory.map(0x1E00_0000, paddr, 0x1000, Permission::RW, MemoryState::Private);
        sandbox.write(&memory, 0x1F00_0010, 8, 4);
        sandbox.write(&memory, 0x1E00_0020, 9, 4);
        assert_eq!((memory.read32(0x1F00_0010), memory.read32(0x1F00_0020)), (8, 9));
        sandbox.put_back(&mut memory);
        assert_eq!((memory.read32(0x1F00_0010), memory.read32(0x1F00_0020)), (7, 0), "both writes put back");

        memory.watch_physical(paddr + 0x2000, 4);
        sandbox.write(&memory, 0x1F00_2000, 1, 4);
        assert!(sandbox.failed);
        assert_eq!(memory.read32(0x1F00_2000), 0);
        sandbox.put_back(&mut memory);
        assert!(memory.views.is_none(), "no views made for code compiled with page tables");
    }
}
