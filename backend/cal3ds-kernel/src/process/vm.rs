// SPDX-License-Identifier: GPL-3.0-or-later
//! The areas of an address space (`vm_manager.cpp`).

use super::{Vma, VmaState, perm};
use crate::errors::{INVALID_ADDRESS, INVALID_ADDRESS_STATE, MISALIGNED_ADDRESS, MISALIGNED_SIZE, OUT_OF_MEMORY};
use cal3ds_api::regions::{PAGE_MASK, SHARED_PAGE_VADDR};
use cal3ds_api::{KResult, PAddr, VAddr};
use cal3ds_common::speculation;
use cal3ds_mem::AddressSpace;
use std::collections::BTreeMap;

impl Vma {
    fn end(&self) -> u32 {
        self.base.0 + self.size
    }
    /// Whether `next`, which starts where this ends, is more of the same.
    fn goes_on_in(&self, next: &Vma) -> bool {
        let same_memory = match (self.backing, next.backing) {
            (None, None) => true,
            (Some(memory), Some(next)) => memory.offset(self.size) == next,
            _ => false,
        };
        same_memory
            && (self.permissions, self.state) == (next.permissions, next.state)
            // The two pages of the kernel are neighbours in memory here, but two things to a program that asks.
            && next.base.0 != SHARED_PAGE_VADDR
    }
}

/// The areas of an address space. Every change goes to the page table at once. The areas cover all of it without a gap,
/// free ones included, and two neighbours always differ.
///
/// This knows neither kernel nor machine, so what they have to hear of waits here until
/// [`Machine::pass_on_memory_changes`](crate::Machine::pass_on_memory_changes).
pub struct VmManager {
    pub space: AddressSpace,
    areas: BTreeMap<u32, Vma>,
    locked: bool,
    changes: u64,
    /// `changes` when the hooks were last told.
    reported: u64,
    code_changes: Vec<(VAddr, u32)>,
}

impl VmManager {
    /// The New 3DS's. The Old one stops at half of it.
    pub const MAX_ADDRESS: u32 = 0x4000_0000;

    /// Nothing may be mapped in `space` yet.
    pub fn new(space: AddressSpace) -> Self {
        let free = Vma { size: Self::MAX_ADDRESS, ..Vma::default() };
        let areas = BTreeMap::from([(0, free)]);
        Self { space, areas, locked: false, changes: 0, reported: 0, code_changes: Vec::new() }
    }
    /// `None` past the end of the address space.
    pub fn find(&self, addr: VAddr) -> Option<&Vma> {
        self.areas.range(..=addr.0).next_back().map(|(_, area)| area).filter(|area| addr.0 < area.end())
    }
    pub fn areas(&self) -> impl Iterator<Item = &Vma> {
        self.areas.values()
    }
    /// Goes up with every change, for Run-Ahead: a frame that is played ahead does not change areas as a rule, and
    /// [`Self::restore`] is only needed if one did.
    pub fn changes(&self) -> u64 {
        self.changes
    }
    /// Whether anything changed since the last call.
    pub(super) fn take_changed(&mut self) -> bool {
        std::mem::replace(&mut self.reported, self.changes) != self.changes
    }
    pub(super) fn take_code_changes(&mut self) -> Vec<(VAddr, u32)> {
        std::mem::take(&mut self.code_changes)
    }

    /// Whether all of the range is free.
    pub fn is_free(&self, target: VAddr, size: u32) -> bool {
        self.find(target).is_some_and(|area| {
            area.backing.is_none() && u64::from(target.0) + u64::from(size) <= u64::from(area.end())
        })
    }
    /// Whole pages, at least one, inside the address space.
    fn check_range(target: VAddr, size: u32) -> KResult {
        if target.0 >= Self::MAX_ADDRESS {
            Err(INVALID_ADDRESS)
        } else if target.0 & PAGE_MASK != 0 {
            Err(MISALIGNED_ADDRESS)
        } else if size & PAGE_MASK != 0 || size == 0 {
            Err(MISALIGNED_SIZE)
        } else if size > Self::MAX_ADDRESS - target.0 {
            Err(INVALID_ADDRESS_STATE)
        } else {
            Ok(())
        }
    }

    /// Maps at the first place in `base..base + region_size` that is free and large enough, to be read and written.
    // The C++ looks at the first free area that ends far enough up, and fails if that is too small.
    pub fn map_to_free(
        &mut self,
        base: VAddr,
        region_size: u32,
        backing: PAddr,
        size: u32,
        state: VmaState,
    ) -> KResult<VAddr> {
        let end = base.0.saturating_add(region_size);
        let place = self.areas.values().filter(|area| area.backing.is_none()).find_map(|area| {
            let start = area.base.0.max(base.0);
            (size <= area.end().min(end).saturating_sub(start)).then_some(VAddr(start))
        });
        let target = place.ok_or(OUT_OF_MEMORY)?;
        self.map(target, backing, size, perm::READ | perm::WRITE, state)?;
        Ok(target)
    }
    /// The range has to be free.
    // The C++ maps to read and write first, which can join the area to its neighbour, and then gives `permissions` to
    // both. Here a neighbour keeps its own.
    pub fn map(&mut self, target: VAddr, backing: PAddr, size: u32, permissions: u32, state: VmaState) -> KResult {
        Self::check_range(target, size)?;
        if backing.0 & PAGE_MASK != 0 {
            return Err(MISALIGNED_ADDRESS);
        }
        if !self.is_free(target, size) {
            return Err(INVALID_ADDRESS_STATE);
        }
        let end = target.0 + size;
        self.split(target.0);
        self.split(end);
        self.areas.insert(target.0, Vma { base: target, size, backing: Some(backing), permissions, state });
        if !self.locked {
            self.space.map(target, size, backing);
            self.note_change();
        }
        self.join(target.0);
        self.join(end);
        Ok(())
    }
    /// Checks the old state and permissions of the range first: the state has to be the same, of the permissions there
    /// may be more. Does nothing while locked.
    pub fn change_state(
        &mut self,
        target: VAddr,
        size: u32,
        expected: (VmaState, u32),
        new: (VmaState, u32),
    ) -> KResult {
        if self.locked {
            return Ok(());
        }
        Self::check_range(target, size)?;
        let (state, permissions) = expected;
        let fits = |area: &Vma| area.state == state && area.permissions & permissions == permissions;
        if !self.in_range(target.0, target.0 + size).all(fits) {
            return Err(INVALID_ADDRESS_STATE);
        }
        self.change(target, size, |area| (area.state, area.permissions) = new)
    }
    /// Nothing of the range may be free.
    pub fn unmap(&mut self, target: VAddr, size: u32) -> KResult {
        self.change(target, size, |area| *area = Vma { base: area.base, size: area.size, ..Vma::default() })?;
        self.space.unmap(target, size);
        Ok(())
    }
    /// Changes the permissions of memory that is mapped.
    pub fn reprotect(&mut self, target: VAddr, size: u32, permissions: u32) -> KResult {
        self.change(target, size, |area| area.permissions = permissions)?;
        if permissions & perm::WRITE != 0 {
            // Recompiled code holds words of read-only memory as constants (`fold_read_only_loads`). They are no longer
            // right once the process writes there.
            self.code_changes.push((target, size));
        }
        Ok(())
    }
    /// The physical ranges behind a virtual range.
    pub fn backing_blocks(&self, target: VAddr, size: u32) -> KResult<Vec<(PAddr, u32)>> {
        let mut blocks = Vec::new();
        let mut done = 0;
        while done < size {
            let at = target.offset(done);
            let Some((area, backing)) = self.find(at).and_then(|area| Some((area, area.backing?))) else {
                log::error!("Trying to use already freed memory");
                return Err(INVALID_ADDRESS_STATE);
            };
            let len = (area.end() - at.0).min(size - done);
            blocks.push((backing.offset(at.0 - area.base.0), len));
            done += len;
        }
        Ok(blocks)
    }

    /// Pages do not change until it is unlocked; loading a state builds the page table in one go.
    pub fn set_locked(&mut self, locked: bool) {
        if std::mem::replace(&mut self.locked, locked) && !locked {
            for area in self.areas.values() {
                if let Some(backing) = area.backing {
                    self.space.map(area.base, area.size, backing);
                }
            }
        }
    }
    /// Goes back to the areas that a Run-Ahead checkpoint kept (`areas().copied()`), and touches only pages of those
    /// that changed since: mapping everything anew each frame takes too long.
    pub fn restore(&mut self, checkpoint: &[Vma]) {
        let kept = checkpoint.iter().map(|area| (area.base.0, *area)).collect();
        let before = std::mem::replace(&mut self.areas, kept);
        let same = |a: &Vma, b: Option<&Vma>| b.is_some_and(|b| (a.size, a.backing) == (b.size, b.backing));
        for (base, area) in &before {
            if area.backing.is_some() && !same(area, self.areas.get(base)) {
                self.space.unmap(area.base, area.size);
            }
        }
        for (base, area) in &self.areas {
            if let Some(backing) = area.backing
                && !same(area, before.get(base))
            {
                self.space.map(area.base, area.size, backing);
            }
        }
    }

    pub fn log_layout(&self, level: log::Level) {
        for area in self.areas.values() {
            let flag = |bit, letter| if area.permissions & bit != 0 { letter } else { '-' };
            log::log!(
                level,
                "{:08X} - {:08X}  size: {:8X} {}{}{} {:?}",
                area.base.0,
                area.end(),
                area.size,
                flag(perm::READ, 'R'),
                flag(perm::WRITE, 'W'),
                flag(perm::EXECUTE, 'X'),
                area.state
            );
        }
    }

    /// Areas with a part in the range.
    fn in_range(&self, start: u32, end: u32) -> impl Iterator<Item = &Vma> {
        let first = self.find(VAddr(start)).map_or(start, |area| area.base.0);
        self.areas.range(first..end).map(|(_, area)| area)
    }
    /// Changes what is mapped in the range, of which nothing may be free. The page table does not know of states and
    /// permissions, so it only has to follow where memory goes.
    fn change(&mut self, target: VAddr, size: u32, change: impl Fn(&mut Vma)) -> KResult {
        assert!(!self.locked, "the address space is locked");
        Self::check_range(target, size)?;
        let end = target.0 + size;
        if self.in_range(target.0, end).any(|area| area.backing.is_none()) {
            return Err(INVALID_ADDRESS_STATE);
        }
        self.split(target.0);
        self.split(end);
        let mut borders = vec![end];
        for (base, area) in self.areas.range_mut(target.0..end) {
            change(area);
            borders.push(*base);
        }
        borders.into_iter().for_each(|border| self.join(border));
        self.note_change();
        Ok(())
    }
    /// A checkpoint of Run-Ahead does not have the page table, so a frame that changes it is emulated again.
    fn note_change(&mut self) {
        self.changes += 1;
        speculation::note_abort();
    }
    /// Makes `at` a border between two areas.
    fn split(&mut self, at: u32) {
        let Some((_, left)) = self.areas.range_mut(..at).next_back() else { return };
        if left.end() > at {
            let len = at - left.base.0;
            let backing = left.backing.map(|memory| memory.offset(len));
            let right = Vma { base: VAddr(at), size: left.size - len, backing, ..*left };
            left.size = len;
            self.areas.insert(at, right);
        }
    }
    /// Takes the border at `at` away if both sides are the same.
    fn join(&mut self, at: u32) {
        let Some(right) = self.areas.get(&at).copied() else { return };
        if let Some((_, left)) = self.areas.range_mut(..at).next_back()
            && left.goes_on_in(&right)
        {
            left.size += right.size;
            self.areas.remove(&at);
        }
    }
}
