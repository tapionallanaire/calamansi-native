// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/ldr_ro/cro_helper. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-c-ldr-ro`: the format of CRO modules, and the linker that works on them where they are in guest memory.
//!
//! All state is in the modules themselves: once a module is rebased, the offsets in its header and tables are
//! addresses.

use super::TOO_SMALL;
use bytemuck::{Pod, Zeroable};
use cal3ds_api::regions::{PAGE_MASK, PAGE_SIZE};
use cal3ds_api::{ErrorLevel, ErrorModule, ErrorSummary, KResult, ResultCode, VAddr};
use cal3ds_mem::AddressSpace;
use std::cell::RefCell;
use std::ops::RangeBounds;

/// The hashes and the fields after them.
pub(super) const HEADER_SIZE: u32 = 0x138;
const HASH_SIZE: u32 = 0x80;
const MAGIC_CRO0: u32 = u32::from_le_bytes(*b"CRO0");
const MAGIC_FIXD: u32 = u32::from_le_bytes(*b"FIXD");
/// A limit of the console's module for the sizes of file and BSS.
const MAX_SIZE: u32 = 0x1000_0000;
/// Code that changed is noted in units of this, the cache line of the console's processor.
const CACHE_LINE: u32 = 32;

/// Words of the header, from behind the hashes on.
#[rustfmt::skip]
pub(super) mod field {
    pub const MAGIC: u32 = 0;
    pub const NAME: u32 = 1;
    pub const NEXT: u32 = 2;
    pub const PREVIOUS: u32 = 3;
    pub const FILE_SIZE: u32 = 4;
    pub const BSS_SIZE: u32 = 5;
    pub const FIXED_SIZE: u32 = 6;
    pub const ON_UNRESOLVED: u32 = 11;
    // From here on pairs: where a table is, and how many entries (or bytes) it has.
    pub const CODE: u32 = 12;
    pub const DATA: u32 = 14;
    pub const MODULE_NAME: u32 = 16;
    pub const SEGMENTS: u32 = 18;
    pub const EXPORT_NAMED: u32 = 20;
    pub const EXPORT_INDEXED: u32 = 22;
    pub const EXPORT_STRINGS: u32 = 24;
    pub const EXPORT_TREE: u32 = 26;
    pub const IMPORT_MODULES: u32 = 28;
    pub const EXTERNAL_RELOCATIONS: u32 = 30;
    pub const IMPORT_NAMED: u32 = 32;
    pub const IMPORT_INDEXED: u32 = 34;
    pub const IMPORT_ANONYMOUS: u32 = 36;
    pub const IMPORT_STRINGS: u32 = 38;
    pub const STATIC_ANONYMOUS: u32 = 40;
    pub const INTERNAL_RELOCATIONS: u32 = 42;
    pub const STATIC_RELOCATIONS: u32 = 44;
    pub const END: u32 = 46;
}
use field::*;

/// The tables with the size of an entry, in the order of their fields.
const TABLES: [(u32, u32); 17] = [
    (CODE, 1),
    (DATA, 1),
    (MODULE_NAME, 1),
    (SEGMENTS, size_of::<Segment>() as u32),
    (EXPORT_NAMED, size_of::<ExportNamed>() as u32),
    (EXPORT_INDEXED, size_of::<ExportIndexed>() as u32),
    (EXPORT_STRINGS, 1),
    (EXPORT_TREE, size_of::<TreeNode>() as u32),
    (IMPORT_MODULES, size_of::<ImportModule>() as u32),
    (EXTERNAL_RELOCATIONS, size_of::<Relocation>() as u32),
    (IMPORT_NAMED, size_of::<ImportNamed>() as u32),
    (IMPORT_INDEXED, size_of::<ImportIndexed>() as u32),
    (IMPORT_ANONYMOUS, size_of::<ImportAnonymous>() as u32),
    (IMPORT_STRINGS, 1),
    (STATIC_ANONYMOUS, size_of::<StaticAnonymous>() as u32),
    (INTERNAL_RELOCATIONS, size_of::<InternalRelocation>() as u32),
    (STATIC_RELOCATIONS, size_of::<Relocation>() as u32),
];
/// The order in which the parts of a file have to follow each other.
const FILE_ORDER: [u32; 18] = [
    CODE,
    MODULE_NAME,
    SEGMENTS,
    EXPORT_NAMED,
    EXPORT_TREE,
    EXPORT_INDEXED,
    EXPORT_STRINGS,
    IMPORT_MODULES,
    EXTERNAL_RELOCATIONS,
    IMPORT_NAMED,
    IMPORT_INDEXED,
    IMPORT_ANONYMOUS,
    IMPORT_STRINGS,
    STATIC_ANONYMOUS,
    INTERNAL_RELOCATIONS,
    STATIC_RELOCATIONS,
    DATA,
    FILE_SIZE,
];
/// By fix level, the first table that is cut off.
const FIX_BARRIERS: [u32; 4] = [END, STATIC_ANONYMOUS, IMPORT_MODULES, EXPORT_NAMED];

const fn format_error(description: u32) -> ResultCode {
    ResultCode::new(description, ErrorModule::RO, ErrorSummary::WrongArgument, ErrorLevel::Permanent)
}

/// A place in a module: 4 bits segment, 28 bits offset. Segments are placed independently of each other.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(transparent)]
pub(super) struct SegmentTag(pub u32);
impl SegmentTag {
    fn segment(self) -> u32 {
        self.0 & 0xF
    }
    fn offset(self) -> u32 {
        self.0 >> 4
    }
}

/// An entry of the table that starts at the field `TABLE`.
trait Entry: Pod {
    const TABLE: u32;
}
/// Entries as they are in memory.
macro_rules! entries {
    ($($(#[$doc:meta])* $table:ident: $name:ident { $($(#[$field_doc:meta])* $field:ident: $ty:ty,)* })*) => {$(
        $(#[$doc])*
        #[derive(Clone, Copy, Pod, Zeroable)]
        #[repr(C)]
        pub(super) struct $name {
            $($(#[$field_doc])* pub $field: $ty,)*
        }
        impl Entry for $name {
            const TABLE: u32 = $table;
        }
    )*};
}
entries! {
    SEGMENTS: Segment {
        offset: u32,
        size: u32,
        kind: u32,
    }
    EXPORT_NAMED: ExportNamed {
        name: u32,
        position: SegmentTag,
    }
    EXPORT_INDEXED: ExportIndexed {
        position: SegmentTag,
    }
    /// Of the tree in which exported names are looked up. A child is the index of a node, with bit 15 set if the search
    /// ends there.
    EXPORT_TREE: TreeNode {
        /// Of the name, counted from the lowest bit of its first byte.
        test_bit: u16,
        left: u16,
        right: u16,
        /// Index of an [`ExportNamed`].
        export: u16,
    }
    /// A module that symbols come from, with parts of the two tables below.
    IMPORT_MODULES: ImportModule {
        name: u32,
        indexed: u32,
        indexed_num: u32,
        anonymous: u32,
        anonymous_num: u32,
    }
    /// `batch` is the first of the [`Relocation`]s that need the symbol, here and below.
    IMPORT_NAMED: ImportNamed {
        name: u32,
        batch: u32,
    }
    IMPORT_INDEXED: ImportIndexed {
        /// Of an [`ExportIndexed`] of the other module.
        index: u32,
        batch: u32,
    }
    IMPORT_ANONYMOUS: ImportAnonymous {
        /// In the other module.
        position: SegmentTag,
        batch: u32,
    }
    /// A symbol that the static module needs. No game is known to use this.
    STATIC_ANONYMOUS: StaticAnonymous {
        position: SegmentTag,
        /// In the table of static relocations. Never rebased.
        batch: u32,
    }
    /// For a symbol of another module. One of the static relocations is for the static module, and `target` is there.
    EXTERNAL_RELOCATIONS: Relocation {
        target: SegmentTag,
        kind: u8,
        is_batch_end: u8,
        /// Only counts in the first of a batch.
        is_batch_resolved: u8,
        padding: u8,
        addend: u32,
    }
    INTERNAL_RELOCATIONS: InternalRelocation {
        target: SegmentTag,
        kind: u8,
        symbol_segment: u8,
        padding: [u8; 2],
        addend: u32,
    }
}

const SEGMENT_CODE: u32 = 0;
const SEGMENT_DATA: u32 = 2;
const SEGMENT_BSS: u32 = 3;

/// What a relocation does to its word.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RelocationKind {
    Nothing,
    Absolute,
    Relative,
    /// Thumb and ARM branches and aligned relative addresses. No game is known to use them.
    Unimplemented,
}
impl RelocationKind {
    fn of(raw: u8) -> KResult<Self> {
        match raw {
            0 => Ok(Self::Nothing),
            2 | 38 => Ok(Self::Absolute),
            3 => Ok(Self::Relative),
            10 | 28 | 29 | 42 => {
                log::error!(target: "Service.LDR", "Relocation type {raw} is not implemented");
                Ok(Self::Unimplemented)
            }
            _ => Err(format_error(0x22)),
        }
    }
}

/// Where a module that is not the static one goes, besides its own place.
pub(super) struct Placement {
    pub crs: VAddr,
    pub data: u32,
    pub data_size: u32,
    pub bss: u32,
    pub bss_size: u32,
}

/// Access to the modules of a process. Remembers which code it changed.
pub(super) struct Linker {
    space: AddressSpace,
    changed: RefCell<Vec<u32>>,
}
impl Linker {
    pub fn new(space: AddressSpace) -> Self {
        Self { space, changed: RefCell::default() }
    }
    pub fn module(&self, base: VAddr) -> Module<'_> {
        Module { linker: self, base }
    }
    /// The ranges that relocations changed, without those in `but`, and forgets them.
    // The C++ tells the processor of each word at once. A module has thousands.
    pub fn take_changed(&self, but: (VAddr, u32)) -> Vec<(VAddr, u32)> {
        let mut lines = self.changed.take();
        lines.retain(|line| line.wrapping_sub(but.0.0) >= but.1);
        lines.sort_unstable();
        lines.dedup();
        lines.chunk_by(|a, b| b - a == CACHE_LINE).map(|run| (VAddr(run[0]), run.len() as u32 * CACHE_LINE)).collect()
    }
    fn write_code(&self, target: u32, value: u32) {
        self.space.write(VAddr(target), value);
        // A word that is not aligned may reach into the next line.
        for line in [target, target.wrapping_add(3)].map(|at| at & !(CACHE_LINE - 1)) {
            let mut changed = self.changed.borrow_mut();
            if changed.last() != Some(&line) {
                changed.push(line);
            }
        }
    }
    /// Without the NUL.
    fn text(&self, address: u32, max: u32) -> Vec<u8> {
        self.space.read_c_string(VAddr(address), max)
    }
    fn relocation(&self, address: u32) -> KResult<Relocation> {
        self.space.try_read(VAddr(address)).ok_or(format_error(0x12))
    }
    fn is_resolved(&self, batch: u32) -> bool {
        self.space.read::<Relocation>(VAddr(batch)).is_batch_resolved != 0
    }
    /// The modules that take part in automatic linking, the static one first.
    fn auto_linked(&self, crs: VAddr) -> impl Iterator<Item = Module<'_>> {
        std::iter::successors(self.existing(crs), |module| self.existing(module.next()))
    }
    fn existing(&self, base: VAddr) -> Option<Module<'_>> {
        (!base.is_null()).then(|| self.module(base))
    }
}

/// Logs which step failed.
fn logged<T>(step: &str, result: KResult<T>) -> KResult<T> {
    result.inspect_err(|code| log::error!(target: "Service.LDR", "Error {step}: {code:?}"))
}

/// A module in guest memory.
#[derive(Clone, Copy)]
pub(super) struct Module<'a> {
    linker: &'a Linker,
    base: VAddr,
}

impl<'a> Module<'a> {
    fn get(self, field: u32) -> u32 {
        self.linker.space.read(self.base.offset(HASH_SIZE + field * 4))
    }
    fn set(self, field: u32, value: u32) {
        self.linker.space.write(self.base.offset(HASH_SIZE + field * 4), value);
    }
    fn next(self) -> VAddr {
        VAddr(self.get(NEXT))
    }
    fn previous(self) -> VAddr {
        VAddr(self.get(PREVIOUS))
    }
    fn at(table: u32, index: u32, size: usize) -> VAddr {
        VAddr(table).offset(index.wrapping_mul(size as u32))
    }
    /// As in the C++, nobody looks whether the table is that long.
    fn entry<T: Entry>(self, index: u32) -> T {
        self.linker.space.read(Self::at(self.get(T::TABLE), index, size_of::<T>()))
    }
    fn set_entry<T: Entry>(self, index: u32, entry: T) {
        self.linker.space.write(Self::at(self.get(T::TABLE), index, size_of::<T>()), entry);
    }
    fn entries<T: Entry>(self) -> impl Iterator<Item = T> {
        (0..self.get(T::TABLE + 1)).map(move |index| self.entry(index))
    }
    /// Changes each entry of a table, up to the first that is wrong.
    fn update<T: Entry>(self, change: impl Fn(&mut T) -> KResult) -> KResult {
        for index in 0..self.get(T::TABLE + 1) {
            let mut entry = self.entry(index);
            change(&mut entry)?;
            self.set_entry(index, entry);
        }
        Ok(())
    }
    /// First and last address of a table.
    fn bounds(self, table: u32, entry_size: usize) -> (u32, u32) {
        let start = self.get(table);
        (start, Self::at(start, self.get(table + 1), entry_size).0)
    }

    pub fn name(self) -> String {
        String::from_utf8_lossy(&self.raw_name()).into_owned()
    }
    fn raw_name(self) -> Vec<u8> {
        self.linker.text(self.get(MODULE_NAME), self.get(MODULE_NAME + 1))
    }
    fn import_string(self, address: u32) -> Vec<u8> {
        self.linker.text(address, self.get(IMPORT_STRINGS + 1))
    }
    pub fn file_size(self) -> u32 {
        self.get(FILE_SIZE)
    }
    pub fn fixed_size(self) -> u32 {
        self.get(FIXED_SIZE)
    }
    pub fn is_fixed(self) -> bool {
        self.get(MAGIC) == MAGIC_FIXD
    }
    // TODO of the C++: look at the state of the memory too.
    pub fn is_loaded(self) -> bool {
        matches!(self.get(MAGIC), MAGIC_CRO0 | MAGIC_FIXD)
    }

    /// 0 if there is no such place.
    fn address_of(self, tag: SegmentTag) -> u32 {
        if tag.segment() >= self.get(SEGMENTS + 1) {
            return 0;
        }
        let segment: Segment = self.entry(tag.segment());
        if tag.offset() >= segment.size { 0 } else { segment.offset.wrapping_add(tag.offset()) }
    }
    /// What symbols without a module point at.
    fn on_unresolved(self) -> u32 {
        self.address_of(SegmentTag(self.get(ON_UNRESOLVED)))
    }
    /// The address of an exported symbol, 0 if there is none of the name.
    fn find_export(self, name: &[u8]) -> u32 {
        let nodes = self.get(EXPORT_TREE + 1);
        if nodes == 0 {
            return 0;
        }
        let mut child = self.entry::<TreeNode>(0).left;
        // Each step of a proper tree is at another node. In one with a circle the C++ would never come back.
        for _ in 0..=nodes {
            let node: TreeNode = self.entry(u32::from(child & 0x7FFF));
            if child & 0x8000 != 0 {
                return self.export_named(u32::from(node.export), name);
            }
            // A name that is too short has zeroes there.
            let byte = name.get(usize::from(node.test_bit >> 3)).copied().unwrap_or(0);
            child = if byte >> (node.test_bit & 7) & 1 != 0 { node.right } else { node.left };
        }
        log::error!(target: "Service.LDR", "The export tree of CRO \"{}\" goes in circles", self.name());
        0
    }
    /// The tree only says which one it is if it is there at all.
    fn export_named(self, index: u32, name: &[u8]) -> u32 {
        if index >= self.get(EXPORT_NAMED + 1) {
            return 0;
        }
        let symbol: ExportNamed = self.entry(index);
        let found = self.linker.text(symbol.name, self.get(EXPORT_STRINGS + 1));
        if found == name { self.address_of(symbol.position) } else { 0 }
    }

    /// `future_target` is where the word will be once the module runs. In the data segment that is not where it is now.
    fn relocate(self, target: u32, kind: u8, addend: u32, symbol: u32, future_target: u32) -> KResult {
        let value = symbol.wrapping_add(addend);
        match RelocationKind::of(kind)? {
            RelocationKind::Absolute => self.linker.write_code(target, value),
            RelocationKind::Relative => self.linker.write_code(target, value.wrapping_sub(future_target)),
            RelocationKind::Nothing | RelocationKind::Unimplemented => {}
        }
        Ok(())
    }
    fn clear_relocation(self, target: u32, kind: u8) -> KResult {
        if matches!(RelocationKind::of(kind)?, RelocationKind::Absolute | RelocationKind::Relative) {
            self.linker.write_code(target, 0);
        }
        Ok(())
    }
    /// Gives a symbol to all that need it.
    fn resolve(self, batch: u32, symbol: u32) -> KResult {
        if symbol == 0 {
            return logged("applying relocation batch", Err(format_error(0x10)));
        }
        self.relocate_batch(batch, symbol, true)
    }
    /// Takes it away again.
    fn unresolve(self, batch: u32, on_unresolved: u32) -> KResult {
        self.relocate_batch(batch, on_unresolved, false)
    }
    fn relocate_batch(self, batch: u32, symbol: u32, resolved: bool) -> KResult {
        logged("applying relocation batch", self.relocate_all(batch, symbol))?;
        let mut first = self.linker.relocation(batch)?;
        first.is_batch_resolved = u8::from(resolved);
        self.linker.space.write(VAddr(batch), first);
        Ok(())
    }
    fn relocate_all(self, batch: u32, symbol: u32) -> KResult {
        let mut at = batch;
        loop {
            let relocation = self.linker.relocation(at)?;
            let target = self.target_of(&relocation)?;
            self.relocate(target, relocation.kind, relocation.addend, symbol, target)?;
            if relocation.is_batch_end != 0 {
                return Ok(());
            }
            at = at.wrapping_add(size_of::<Relocation>() as u32);
        }
    }
    fn target_of(self, relocation: &Relocation) -> KResult<u32> {
        match self.address_of(relocation.target) {
            0 => Err(format_error(0x12)),
            target => Ok(target),
        }
    }
}

/// Loading a module: offsets become addresses, and what it needs of itself is filled in.
impl Module<'_> {
    /// Without a `placement` this is the static module, whose segments the title has placed already.
    pub fn rebase(self, size: u32, placement: Option<&Placement>) -> KResult {
        logged("rebasing header", self.rebase_header(size))?;
        logged("verifying module name", self.verify_string_table(MODULE_NAME))?;
        let old_data = match placement {
            Some(placement) => logged("rebasing segment table", self.rebase_segments(size, placement))?,
            None => 0,
        };
        logged("rebasing symbol export table", self.rebase_export_named())?;
        logged("verifying export tree", self.verify_export_tree())?;
        logged("verifying export strings", self.verify_string_table(EXPORT_STRINGS))?;
        logged("rebasing object table", self.rebase_import_modules())?;
        logged("resetting all external relocations", self.reset_external_relocations())?;
        logged("rebasing symbol import table", self.rebase_import_named())?;
        let (start, end) = self.bounds(EXTERNAL_RELOCATIONS, size_of::<Relocation>());
        let indexed = self.update(|entry: &mut ImportIndexed| self.rebase_offset(&mut entry.batch, start..=end, 0x14));
        logged("rebasing index import table", indexed)?;
        let anonymous =
            self.update(|entry: &mut ImportAnonymous| self.rebase_offset(&mut entry.batch, start..=end, 0x17));
        logged("rebasing offset import table", anonymous)?;
        logged("verifying import strings", self.verify_string_table(IMPORT_STRINGS))?;
        if let Some(placement) = placement {
            logged("applying offset export to CRS", self.apply_static_anonymous(placement.crs))?;
        }
        logged("applying internal relocations", self.apply_internal_relocations(old_data))?;
        if let Some(placement) = placement {
            logged("applying exit relocations", self.apply_exit_relocations(placement.crs))?;
        }
        Ok(())
    }
    /// An offset of 0 means that there is nothing.
    fn rebase_offset(self, offset: &mut u32, valid: impl RangeBounds<u32>, description: u32) -> KResult {
        if *offset != 0 {
            *offset = self.base.offset(*offset).0;
            if !valid.contains(offset) {
                return Err(format_error(description));
            }
        }
        Ok(())
    }
    fn unrebase_offset(self, offset: &mut u32) {
        if *offset != 0 {
            *offset = offset.wrapping_sub(self.base.0);
        }
    }
    fn rebase_header(self, size: u32) -> KResult {
        let is_new = self.get(MAGIC) == MAGIC_CRO0
            && self.next().is_null()
            && self.previous().is_null()
            && self.get(FILE_SIZE) <= MAX_SIZE
            && self.get(BSS_SIZE) <= MAX_SIZE
            && self.get(FIXED_SIZE) == 0
            && self.get(CODE) >= HEADER_SIZE;
        if !is_new || !FILE_ORDER.map(|field| self.get(field)).is_sorted() {
            return Err(format_error(0x11));
        }
        for field in std::iter::once(NAME).chain(TABLES.map(|(field, _)| field)) {
            let mut offset = self.get(field);
            self.rebase_offset(&mut offset, .., 0x11)?;
            self.set(field, offset);
        }
        let file_end = self.base.offset(size).0;
        if TABLES.iter().any(|&(field, entry_size)| self.bounds(field, entry_size as usize).1 > file_end) {
            return Err(format_error(0x11));
        }
        Ok(())
    }
    /// Returns where the data segment is in the file. The program copies it to its place later, by itself.
    fn rebase_segments(self, size: u32, to: &Placement) -> KResult<u32> {
        let old_data = std::cell::Cell::new(0);
        self.update(|segment: &mut Segment| {
            let place = |segment: &mut Segment, address, room| {
                if segment.size > room {
                    return Err(TOO_SMALL);
                }
                segment.offset = address;
                Ok(())
            };
            match segment.kind {
                SEGMENT_DATA | SEGMENT_BSS if segment.size == 0 => Ok(()),
                SEGMENT_DATA => {
                    old_data.set(segment.offset);
                    place(segment, to.data, to.data_size)
                }
                SEGMENT_BSS => place(segment, to.bss, to.bss_size),
                _ => self.rebase_offset(&mut segment.offset, ..=self.base.offset(size).0, 0x19),
            }
        })?;
        Ok(self.base.offset(old_data.get()).0)
    }
    fn rebase_export_named(self) -> KResult {
        let (start, end) = self.bounds(EXPORT_STRINGS, 1);
        self.update(|entry: &mut ExportNamed| self.rebase_offset(&mut entry.name, start..end, 0x11))
    }
    fn verify_export_tree(self) -> KResult {
        let nodes = self.get(EXPORT_TREE + 1);
        let exists = |child: u16| u32::from(child & 0x7FFF) < nodes;
        let valid = self.entries::<TreeNode>().all(|node| exists(node.left) && exists(node.right));
        if valid { Ok(()) } else { Err(format_error(0x11)) }
    }
    fn rebase_import_modules(self) -> KResult {
        let strings = self.bounds(IMPORT_STRINGS, 1);
        let indexed = self.bounds(IMPORT_INDEXED, size_of::<ImportIndexed>());
        let anonymous = self.bounds(IMPORT_ANONYMOUS, size_of::<ImportAnonymous>());
        self.update(|entry: &mut ImportModule| {
            self.rebase_offset(&mut entry.name, strings.0..strings.1, 0x18)?;
            self.rebase_offset(&mut entry.indexed, indexed.0..=indexed.1, 0x18)?;
            self.rebase_offset(&mut entry.anonymous, anonymous.0..=anonymous.1, 0x18)
        })
    }
    fn rebase_import_named(self) -> KResult {
        let strings = self.bounds(IMPORT_STRINGS, 1);
        let relocations = self.bounds(EXTERNAL_RELOCATIONS, size_of::<Relocation>());
        self.update(|entry: &mut ImportNamed| {
            self.rebase_offset(&mut entry.name, strings.0..strings.1, 0x1B)?;
            self.rebase_offset(&mut entry.batch, relocations.0..=relocations.1, 0x1B)
        })
    }
    /// A string, or a table of many, ends with a NUL if it is not empty.
    fn verify_string_table(self, table: u32) -> KResult {
        let (start, end) = self.bounds(table, 1);
        if start != end && self.linker.space.read::<u8>(VAddr(end.wrapping_sub(1))) != 0 {
            return Err(format_error(0x0B));
        }
        Ok(())
    }
    fn reset_external_relocations(self) -> KResult {
        let symbol = self.on_unresolved();
        // The last one has to end a batch. If there are none, this looks at what comes before the table, as in the C++.
        if self.entry::<Relocation>(self.get(EXTERNAL_RELOCATIONS + 1).wrapping_sub(1)).is_batch_end == 0 {
            return Err(format_error(0x12));
        }
        self.each_external_relocation(|target, relocation| {
            self.relocate(target, relocation.kind, relocation.addend, symbol, target)
        })
    }
    /// Marks all batches as not resolved, too.
    fn each_external_relocation(self, change: impl Fn(u32, &Relocation) -> KResult) -> KResult {
        let mut starts_batch = true;
        for index in 0..self.get(EXTERNAL_RELOCATIONS + 1) {
            let mut relocation: Relocation = self.entry(index);
            change(self.target_of(&relocation)?, &relocation)?;
            if starts_batch {
                relocation.is_batch_resolved = 0;
                self.set_entry(index, relocation);
            }
            starts_batch = relocation.is_batch_end != 0;
        }
        Ok(())
    }
    /// Gives the static module what it needs of this one.
    fn apply_static_anonymous(self, crs: VAddr) -> KResult {
        let (start, end) = self.bounds(STATIC_RELOCATIONS, size_of::<Relocation>());
        let count = self.get(STATIC_ANONYMOUS + 1);
        log::info!(target: "Service.LDR", "CRO \"{}\" exports {count} static anonymous symbols", self.name());
        let crs = self.linker.module(crs);
        for symbol in self.entries::<StaticAnonymous>() {
            let batch = self.base.offset(symbol.batch).0;
            if !(start..=end).contains(&batch) {
                return Err(format_error(0x16));
            }
            crs.resolve(batch, self.address_of(symbol.position))?;
        }
        Ok(())
    }
    fn apply_internal_relocations(self, old_data: u32) -> KResult {
        let segments = self.get(SEGMENTS + 1);
        for relocation in self.entries::<InternalRelocation>() {
            let future_target = self.address_of(relocation.target);
            if future_target == 0 || u32::from(relocation.symbol_segment) >= segments {
                return Err(format_error(0x15));
            }
            let is_data = self.entry::<Segment>(relocation.target.segment()).kind == SEGMENT_DATA;
            // Data is not at its place yet, so it has to be changed where it is.
            let target = if is_data { old_data.wrapping_add(relocation.target.offset()) } else { future_target };
            let symbol = self.entry::<Segment>(relocation.symbol_segment.into()).offset;
            self.relocate(target, relocation.kind, relocation.addend, symbol, future_target)?;
        }
        Ok(())
    }
    /// A module registers what is to be done when it goes away with a function of its own kind.
    fn apply_exit_relocations(self, crs: VAddr) -> KResult {
        for import in self.entries::<ImportNamed>() {
            if self.import_string(import.name) == b"__aeabi_atexit" {
                self.resolve_by_name(crs, import.batch, b"nnroAeabiAtexit_")?;
            }
        }
        Ok(())
    }
}

/// Between modules.
impl Module<'_> {
    /// Links with all modules that are linked automatically, in both directions.
    ///
    /// `data_in_file` is what `LoadCRO_New` of system version 7.2.0 does better. The data segment of a module that is
    /// just being loaded is still in the file. What `LoadCRO` puts at its later place is lost when the program copies
    /// the segment there, so the new one changes it in the file.
    pub fn link(self, crs: VAddr, data_in_file: bool) -> KResult {
        // The console takes segment 2 for the data segment, too. The C++ ends the program if it is another kind.
        let data = (data_in_file && self.get(SEGMENTS + 1) >= 2).then(|| self.entry::<Segment>(2)).filter(|segment| {
            let is_data = segment.kind == SEGMENT_DATA;
            if !is_data {
                log::error!(target: "Service.LDR", "Segment 2 of CRO \"{}\" is not its data", self.name());
            }
            is_data
        });
        if let Some(data) = data {
            self.set_entry(2, Segment { offset: self.get(DATA), ..data });
        }
        let imported = logged("applying symbol import", self.import_named(crs))
            .and_then(|()| logged("applying module import", self.import_modules(crs)));
        if let Some(data) = data {
            self.set_entry(2, data);
        }
        imported?;
        let exported = self.linker.auto_linked(crs).try_for_each(|target| {
            self.export_named_to(target)?;
            self.export_module_to(target)
        });
        logged("applying export", exported)
    }
    pub fn unlink(self, crs: VAddr) -> KResult {
        let symbol = self.on_unresolved();
        let named = self.entries::<ImportNamed>().map(|import| import.batch);
        let indexed = self.entries::<ImportIndexed>().map(|import| import.batch);
        let anonymous = self.entries::<ImportAnonymous>().map(|import| import.batch);
        let imports = named.chain(indexed).chain(anonymous).try_for_each(|batch| self.unresolve(batch, symbol));
        logged("resetting imports", imports)?;
        // As the console seems to do, only in modules that are linked automatically.
        let exports = self.linker.auto_linked(crs).try_for_each(|target| {
            self.take_named_from(target)?;
            self.take_module_from(target)
        });
        logged("resetting export", exports)
    }

    /// Takes the symbol from the first module that has it.
    fn resolve_by_name(self, crs: VAddr, batch: u32, name: &[u8]) -> KResult {
        match self.linker.auto_linked(crs).map(|source| source.find_export(name)).find(|&symbol| symbol != 0) {
            Some(symbol) => self.resolve(batch, symbol),
            None => Ok(()),
        }
    }
    fn import_named(self, crs: VAddr) -> KResult {
        for import in self.entries::<ImportNamed>() {
            if !self.linker.is_resolved(import.batch) {
                self.resolve_by_name(crs, import.batch, &self.import_string(import.name))?;
            }
        }
        Ok(())
    }
    fn import_modules(self, crs: VAddr) -> KResult {
        for import in self.entries::<ImportModule>() {
            let name = self.import_string(import.name);
            if let Some(source) = self.linker.auto_linked(crs).find(|source| source.raw_name() == name) {
                source.give_symbols(self, &import)?;
            }
        }
        Ok(())
    }
    fn export_named_to(self, target: Module) -> KResult {
        for import in target.entries::<ImportNamed>() {
            if !self.linker.is_resolved(import.batch) {
                let symbol = self.find_export(&target.import_string(import.name));
                if symbol != 0 {
                    target.resolve(import.batch, symbol)?;
                }
            }
        }
        Ok(())
    }
    fn take_named_from(self, target: Module) -> KResult {
        let on_unresolved = target.on_unresolved();
        for import in target.entries::<ImportNamed>() {
            if self.linker.is_resolved(import.batch) && self.find_export(&target.import_string(import.name)) != 0 {
                target.unresolve(import.batch, on_unresolved)?;
            }
        }
        Ok(())
    }
    fn export_module_to(self, target: Module) -> KResult {
        self.imports_from_this(target).try_for_each(|import| self.give_symbols(target, &import))
    }
    fn take_module_from(self, target: Module) -> KResult {
        let on_unresolved = target.on_unresolved();
        for import in self.imports_from_this(target) {
            let indexed = self.part(import.indexed, import.indexed_num).map(|entry: ImportIndexed| entry.batch);
            let anonymous = self.part(import.anonymous, import.anonymous_num).map(|entry: ImportAnonymous| entry.batch);
            indexed.chain(anonymous).try_for_each(|batch| target.unresolve(batch, on_unresolved))?;
        }
        Ok(())
    }
    /// What `target` says it needs of a module with this name.
    fn imports_from_this<'b>(self, target: Module<'b>) -> impl Iterator<Item = ImportModule> + use<'b> {
        let name = self.raw_name();
        target.entries::<ImportModule>().filter(move |import| target.import_string(import.name) == name)
    }
    /// The symbols without a name that `target` needs of this module.
    fn give_symbols(self, target: Module, import: &ImportModule) -> KResult {
        log::info!(
            target: "Service.LDR",
            "CRO \"{}\" imports {} indexed and {} anonymous symbols from \"{}\"",
            target.name(),
            import.indexed_num,
            import.anonymous_num,
            self.name()
        );
        for symbol in self.part::<ImportIndexed>(import.indexed, import.indexed_num) {
            let position = self.entry::<ExportIndexed>(symbol.index).position;
            target.resolve(symbol.batch, self.address_of(position))?;
        }
        for symbol in self.part::<ImportAnonymous>(import.anonymous, import.anonymous_num) {
            target.resolve(symbol.batch, self.address_of(symbol.position))?;
        }
        Ok(())
    }
    /// Entries from the middle of a table.
    fn part<T: Entry>(self, start: u32, count: u32) -> impl Iterator<Item = T> {
        (0..count).map(move |index| self.linker.space.read(Self::at(start, index, size_of::<T>())))
    }
}

/// The two lists of loaded modules: those that are linked automatically start at `NEXT` of the static module, the
/// others at `PREVIOUS`. In a list `PREVIOUS` of the first is the last one.
impl Module<'_> {
    /// For the static module.
    pub fn init_lists(self) {
        self.set(NEXT, 0);
        self.set(PREVIOUS, 0);
    }
    pub fn register(self, crs: VAddr, auto_link: bool) {
        let crs = self.linker.module(crs);
        let list = if auto_link { NEXT } else { PREVIOUS };
        if let Some(head) = self.linker.existing(VAddr(crs.get(list))) {
            let tail = self.linker.module(head.previous());
            if !tail.next().is_null() {
                log::error!(target: "Service.LDR", "The last CRO of the list has one after it");
            }
            self.set(PREVIOUS, tail.base.0);
            tail.set(NEXT, self.base.0);
            head.set(PREVIOUS, self.base.0);
        } else {
            self.set(PREVIOUS, self.base.0);
            crs.set(list, self.base.0);
        }
        self.set(NEXT, 0);
    }
    pub fn unregister(self, crs: VAddr) {
        let crs = self.linker.module(crs);
        let (next, previous) = (self.linker.existing(self.next()), self.linker.module(self.previous()));
        if let Some(list) = [PREVIOUS, NEXT].into_iter().find(|&list| crs.get(list) == self.base.0) {
            if let Some(next) = next {
                next.set(PREVIOUS, previous.base.0);
            }
            crs.set(list, next.map_or(0, |next| next.base.0));
        } else if let Some(next) = next {
            previous.set(NEXT, next.base.0);
            next.set(PREVIOUS, previous.base.0);
        } else {
            let mut heads = [crs.next(), crs.previous()].into_iter().filter_map(|head| self.linker.existing(head));
            match heads.find(|head| head.previous() == self.base) {
                Some(head) => {
                    previous.set(NEXT, 0);
                    head.set(PREVIOUS, previous.base.0);
                }
                // The C++ ends the program.
                None => log::error!(target: "Service.LDR", "CRO \"{}\" is in no list", self.name()),
            }
        }
        self.set(NEXT, 0);
        self.set(PREVIOUS, 0);
    }
}

/// Cutting off what is not needed any more, and unloading.
impl Module<'_> {
    /// Cuts off the tables that `level` (0 to 3) says, and marks the module as fixed unless that is 0. Returns the size
    /// that is left, in whole pages.
    pub fn fix(self, level: u32) -> u32 {
        let barrier = FIX_BARRIERS.get(level as usize).copied().unwrap_or_else(|| {
            // The C++ reads past its table.
            log::error!(target: "Service.LDR", "Fix level {level} is unknown");
            FIX_BARRIERS[3]
        });
        // Data is the last part of the file and always goes.
        let kept = TABLES.iter().filter(|(table, _)| *table < barrier && *table != DATA);
        let ends = kept.map(|&(table, entry_size)| self.bounds(table, entry_size as usize).1);
        let end = ends.fold(HEADER_SIZE, u32::max);
        if level != 0 {
            self.set(MAGIC, MAGIC_FIXD);
            for table in (barrier..END).step_by(2) {
                self.set(table, end);
                self.set(table + 1, 0);
            }
        }
        let size = align_up(end).wrapping_sub(self.base.0);
        self.set(FIXED_SIZE, size);
        size
    }
    /// Address and size of the pages with code.
    pub fn code_pages(self) -> Option<(VAddr, u32)> {
        let code = self.entries::<Segment>().find(|segment| segment.kind == SEGMENT_CODE && segment.size != 0)?;
        let start = code.offset & !PAGE_MASK;
        Some((VAddr(start), align_up(code.offset.wrapping_add(code.size)).wrapping_sub(start)))
    }
    /// Sets everything that was relocated to 0.
    pub fn clear_relocations(self) -> KResult {
        let external =
            self.each_external_relocation(|target, relocation| self.clear_relocation(target, relocation.kind));
        logged("clearing external relocations", external)?;
        let internal =
            self.entries::<InternalRelocation>().try_for_each(|relocation| match self.address_of(relocation.target) {
                0 => Err(format_error(0x15)),
                target => self.clear_relocation(target, relocation.kind),
            });
        logged("clearing internal relocations", internal)
    }
    /// Turns addresses into offsets again.
    pub fn unrebase(self, is_static: bool) {
        let back = |offset: &mut u32| self.unrebase_offset(offset);
        self.restore(|entry: &mut ImportAnonymous| back(&mut entry.batch));
        self.restore(|entry: &mut ImportIndexed| back(&mut entry.batch));
        self.restore(|entry: &mut ImportNamed| [&mut entry.name, &mut entry.batch].into_iter().for_each(back));
        self.restore(|entry: &mut ImportModule| {
            [&mut entry.name, &mut entry.indexed, &mut entry.anonymous].into_iter().for_each(back)
        });
        self.restore(|entry: &mut ExportNamed| back(&mut entry.name));
        if !is_static {
            self.restore(|segment: &mut Segment| match segment.kind {
                SEGMENT_BSS => segment.offset = 0,
                // The data segment as well, though it is not in the module, as in the C++.
                _ => back(&mut segment.offset),
            });
        }
        self.init_lists();
        self.set(FIXED_SIZE, 0);
        for field in std::iter::once(NAME).chain(TABLES.map(|(field, _)| field)) {
            let mut offset = self.get(field);
            back(&mut offset);
            self.set(field, offset);
        }
    }
    fn restore<T: Entry>(self, change: impl Fn(&mut T)) {
        for index in 0..self.get(T::TABLE + 1) {
            let mut entry = self.entry(index);
            change(&mut entry);
            self.set_entry(index, entry);
        }
    }
}

fn align_up(address: u32) -> u32 {
    address.wrapping_add(PAGE_SIZE - 1) & !PAGE_MASK
}

#[cfg(test)]
mod tests {
    use super::super::testing::{ABSOLUTE, Image, Random};
    use super::*;
    use crate::services::testing::Rig;
    use cal3ds_kernel::process::{VmaState, perm};

    const REGION: u32 = 0x0802_0000;
    const REGION_SIZE: u32 = 0x2_0000;
    /// Each module has two pages, then come the places for data and BSS, a page for each module.
    const MODULE_SIZE: u32 = 0x2000;
    const SEGMENT_AREA: u32 = REGION + 0x1_0000;

    fn space() -> AddressSpace {
        let mut rig = Rig::new();
        let rw = perm::READ | perm::WRITE;
        rig.m.kernel.heap_allocate(rig.process, VAddr(REGION), REGION_SIZE, rw, VmaState::Private, false).unwrap();
        rig.space()
    }

    #[test]
    fn format() {
        assert_eq!(TABLES.map(|(_, size)| size), [1, 1, 1, 12, 8, 4, 1, 8, 20, 12, 8, 8, 8, 1, 8, 12, 12]);
        assert!(TABLES.iter().zip((CODE..END).step_by(2)).all(|((field, _), want)| *field == want));
        assert_eq!(END * 4 + HASH_SIZE, HEADER_SIZE);
        assert_eq!(format_error(0x11).0, 0xD901_2C11);
        // Pokemon Alpha Sapphire has these in jump tables whose entries go straight into the PC.
        assert!(RelocationKind::of(ABSOLUTE) == Ok(RelocationKind::Absolute));
        assert!(RelocationKind::of(1) == Err(format_error(0x22)));
    }

    /// The tables of `DllLangSelect.cro` follow each other without gaps, so the size of each entry can be seen.
    #[test]
    fn entries_have_the_sizes_of_a_real_module() {
        let tables = [
            (SEGMENTS, 0x3010, 6, 0x3058),
            (EXPORT_NAMED, 0x3058, 1, 0x3060),
            (EXPORT_TREE, 0x3060, 2, 0x3070),
            (IMPORT_MODULES, 0x3084, 1, 0x3098),
            (EXTERNAL_RELOCATIONS, 0x3098, 0x5F, 0x350C),
            (IMPORT_ANONYMOUS, 0x350C, 0x5D, 0x37F4),
            (INTERNAL_RELOCATIONS, 0x3800, 0x59, 0x3C2C),
        ];
        for (table, start, count, end) in tables {
            let size = TABLES.iter().find(|(field, _)| *field == table).unwrap().1;
            assert_eq!(start + count * size, end, "table {table}");
        }
    }

    #[test]
    fn modules_go_in_and_out_of_the_lists() {
        let linker = Linker::new(space());
        let [crs, a, b, c, d] = [0, 1, 2, 3, 4].map(|index| linker.module(VAddr(REGION + index * 0x200)));
        let links = |module: Module| [module.next(), module.previous()];
        let none = VAddr(0);
        crs.init_lists();
        [a, b, c].iter().for_each(|module| module.register(crs.base, true));
        d.register(crs.base, false);
        assert_eq!(links(crs), [a.base, d.base], "the heads of both lists");
        assert_eq!(links(a), [b.base, c.base], "the head knows the tail");
        assert_eq!(links(b), [c.base, a.base]);
        assert_eq!(links(c), [none, b.base]);
        assert_eq!(links(d), [none, d.base], "alone in its list");
        let listed: Vec<VAddr> = linker.auto_linked(crs.base).map(|module| module.base).collect();
        assert_eq!(listed, [crs.base, a.base, b.base, c.base]);

        b.unregister(crs.base);
        assert_eq!([links(a), links(c), links(b)], [[c.base, c.base], [none, a.base], [none, none]], "the middle one");
        c.unregister(crs.base);
        assert_eq!(links(a), [none, a.base], "the last one");
        b.register(crs.base, true);
        a.unregister(crs.base);
        assert_eq!([links(crs), links(b)], [[b.base, d.base], [none, b.base]], "the first one");
        c.register(crs.base, false);
        c.unregister(crs.base);
        assert_eq!(links(d), [none, d.base], "the last one of the other list");
        b.unregister(crs.base);
        d.unregister(crs.base);
        assert_eq!(links(crs), [none, none]);
        // The C++ ends the program.
        a.register(crs.base, true);
        c.unregister(crs.base);
        assert_eq!([links(crs), links(a)], [[a.base, none], [none, a.base]], "one that is in no list");
    }

    #[test]
    fn finds_exports_in_the_tree() {
        let names = ["a", "ab", "abc", "b", "_ZN2nn2ro4LoadEv", "_ZN2nn2ro6UnloadEv", "q", "zzzz"];
        let exports: Vec<_> = (0..).zip(names).map(|(index, name)| (name.into(), index << 6)).collect();
        // Without any relocation the table would be refused, as in the C++.
        let named_imports = vec![("none".into(), vec![(0, ABSOLUTE, 0)])];
        let image = Image { name: "m".into(), code: vec![0; 64], exports, named_imports, ..Image::default() };
        let space = space();
        let file = image.build();
        space.write_block(VAddr(REGION), &file);
        let linker = Linker::new(space.clone());
        let module = linker.module(VAddr(REGION));
        let nowhere = Placement { crs: VAddr(0), data: 0, data_size: 0, bss: 0, bss_size: 0 };
        assert_eq!(module.rebase(file.len() as u32, Some(&nowhere)), Ok(()));
        for (index, name) in (0..).zip(names) {
            assert_eq!(module.find_export(name.as_bytes()), REGION + 0x180 + index * 4, "{name}");
        }
        for name in ["", "c", "abcd", "_ZN2nn2ro4LoadEi"] {
            assert_eq!(module.find_export(name.as_bytes()), 0, "{name}");
        }
        // A tree that leads back to its first node.
        let tree = module.get(EXPORT_TREE);
        space.write(VAddr(tree), [0u16, 0, 0, 0]);
        assert_eq!(module.find_export(b"a"), 0);
    }

    #[test]
    fn changed_code_is_told_in_ranges() {
        let linker = Linker::new(space());
        for word in [0x40, 0x44, 0x5C, 0x60, 0x100, 0x1FFE, 0x44] {
            linker.write_code(REGION + word, 1);
        }
        let at = |offset, size| (VAddr(REGION + offset), size);
        assert_eq!(linker.take_changed(at(0x100, 0x10)), [at(0x40, 0x40), at(0x1FE0, 0x40)]);
        assert_eq!(linker.take_changed(at(0, 0)), []);
    }

    /// What the C++ did with the same modules: random ones that need each other, half of them damaged. Loaded with and
    /// without automatic linking, at all fix levels, linked and unlinked, unloaded, and loaded again. The checksum is
    /// of all results and of all memory after each step, and comes from a program around the C++ `CROHelper`.
    #[test]
    fn links_random_modules_as_the_cpp_does() {
        let space = space();
        let mut sum = crc32fast::Hasher::new();
        for seed in 0..CASES {
            if !ENDS_THE_CPP.contains(&seed) {
                run_case(&space, seed, &mut sum);
            }
        }
        assert_eq!(sum.finalize(), WHAT_THE_CPP_DOES);
    }
    const CASES: u64 = 400;
    /// Damaged so that the C++ ends or never comes back.
    const ENDS_THE_CPP: [u64; 2] = [75, 301];
    const WHAT_THE_CPP_DOES: u32 = 0xD95F_20D3;

    fn run_case(space: &AddressSpace, seed: u64, sum: &mut crc32fast::Hasher) {
        let mut random = Random(seed);
        let names = ["static", "alpha", "beta", "gamma"];
        let placed = [0, 1, 2, 3].map(|segment| (SEGMENT_AREA + segment * 0x100, 0x40));
        space.zero_block(VAddr(REGION), REGION_SIZE);
        let mut sizes = Vec::new();
        for index in 0..names.len() {
            let mut file = random.image(&names, index, placed).build();
            if seed % 2 == 1 && random.below(3) == 0 {
                // From the header to the last table, some words are not what they should be.
                for _ in 0..1 + random.below(2) {
                    let words = if random.below(2) == 0 { END } else { 0x200 };
                    let at = (HASH_SIZE + 4 * random.below(words)) as usize;
                    let value = random.below(0x2000) >> random.below(13);
                    file[at..at + 4].copy_from_slice(&value.to_le_bytes());
                }
            }
            assert!(file.len() as u32 <= MODULE_SIZE);
            space.write_block(VAddr(REGION + index as u32 * MODULE_SIZE), &file);
            sizes.push(file.len() as u32);
        }
        let memory = || {
            let mut memory = vec![0; REGION_SIZE as usize];
            space.read_block(VAddr(REGION), &mut memory);
            memory
        };

        let linker = Linker::new(space.clone());
        let crs = VAddr(REGION);
        // Commands: the static module, rebase, link, register and fix, unregister, unlink, clear, unrebase.
        let mut step = |command: u32, index: usize, a: u32, b: u32| {
            let base = VAddr(REGION + index as u32 * MODULE_SIZE);
            let module = linker.module(base);
            let result = match command {
                0 => {
                    module.init_lists();
                    module.rebase(sizes[index], None).map(|()| 0)
                }
                1 => {
                    let data = SEGMENT_AREA + index as u32 * 0x1000;
                    let placement = Placement { crs, data, data_size: 0x40 + a, bss: data + 0x800, bss_size: 0x80 };
                    module.rebase(sizes[index], Some(&placement)).map(|()| 0)
                }
                2 => module.link(crs, a != 0).map(|()| 0),
                3 => {
                    module.register(crs, a != 0);
                    Ok(module.fix(b))
                }
                4 => {
                    module.unregister(crs);
                    module.unlink(crs).map(|()| 0)
                }
                5 => module.unlink(crs).map(|()| 0),
                6 => module.clear_relocations().map(|()| 0),
                _ => {
                    module.unrebase(index == 0);
                    Ok(module.code_pages().map_or(0, |(start, size)| start.0 ^ size))
                }
            };
            let result = result.unwrap_or_else(|code| code.0);
            sum.update(&result.to_le_bytes());
            sum.update(&memory());
            result & 0x8000_0000 == 0
        };
        if !step(0, 0, 0, 0) {
            return;
        }
        for round in 0..2 {
            let mut loaded = Vec::new();
            for index in 1..names.len() {
                let room = if random.below(8) == 0 { 0 } else { 0x40 };
                let fix = if round == 0 { 0 } else { random.below(4) };
                if step(1, index, room, 0) && step(2, index, random.below(2), 0) {
                    step(3, index, u32::from(random.below(4) != 0), fix);
                    loaded.push(index);
                }
            }
            for &index in &loaded {
                if random.below(2) == 0 {
                    step(5, index, 0, 0);
                    step(2, index, 0, 0);
                }
            }
            while !loaded.is_empty() {
                let index = loaded.swap_remove(random.below(loaded.len() as u32) as usize);
                let _ = step(4, index, 0, 0)
                    && (linker.module(VAddr(REGION + index as u32 * MODULE_SIZE)).is_fixed() || step(6, index, 0, 0));
                step(7, index, 0, 0);
            }
        }
        step(7, 0, 0, 0);
    }
}
