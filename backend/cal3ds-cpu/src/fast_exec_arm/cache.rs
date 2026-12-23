// SPDX-License-Identifier: GPL-3.0-or-later
//! Decoded blocks by the address of their first instruction: a fixed number of slots, four for each hash.

use crate::fast_decode::BasicBlock;

const SETS: usize = 4096;
const WAYS: usize = 4;
/// No block starts here: instructions are aligned.
const FREE: u32 = u32::MAX;

pub(super) struct BlockCache {
    /// Apart from the blocks, so that looking through a set touches one cache line.
    tags: Box<[u32]>,
    pub blocks: Box<[BasicBlock]>,
    /// A bit for each way of the set that was used lately.
    used: Box<[u8]>,
}

impl BlockCache {
    pub fn new() -> Self {
        Self {
            tags: vec![FREE; SETS * WAYS].into(),
            blocks: vec![BasicBlock::default(); SETS * WAYS].into(),
            used: vec![0; SETS].into(),
        }
    }

    pub fn clear(&mut self) {
        for slot in 0..self.tags.len() {
            self.free(slot);
        }
        self.used.fill(0);
    }

    /// Drops the blocks with code in the range.
    pub fn invalidate(&mut self, start: u32, len: u32) {
        let end = u64::from(start) + u64::from(len);
        // Sets are hashed, so the blocks of a range may be anywhere.
        for slot in 0..self.tags.len() {
            let block = &self.blocks[slot];
            // A block at the top of memory ends at 0.
            let last = block.end_pc.wrapping_sub(1);
            if self.tags[slot] != FREE && u64::from(block.start_pc) < end && last >= start {
                self.free(slot);
            }
        }
    }

    /// Without ops, so that those who have it as their next block do not run it.
    fn free(&mut self, slot: usize) {
        self.tags[slot] = FREE;
        self.blocks[slot].ops.clear();
        self.blocks[slot].chain = None;
    }

    pub fn find(&mut self, pc: u32) -> Option<usize> {
        let set = set_of(pc);
        let way = self.tags[set * WAYS..][..WAYS].iter().position(|&tag| tag == pc)?;
        self.touch(set, way);
        Some(set * WAYS + way)
    }

    /// The slot for a block, and whether it is in there. If not, the block has to be decoded.
    pub fn find_or_allocate(&mut self, pc: u32) -> (usize, bool) {
        if let Some(slot) = self.find(pc) {
            return (slot, true);
        }
        let set = set_of(pc);
        let way = self.used[set].trailing_ones() as usize % WAYS;
        self.touch(set, way);
        let slot = set * WAYS + way;
        self.tags[slot] = pc;
        let ops = std::mem::take(&mut self.blocks[slot].ops);
        self.blocks[slot] = BasicBlock { start_pc: pc, end_pc: pc, ops, ..BasicBlock::default() };
        (slot, false)
    }

    /// The block that runs behind that of `slot`, if it is decoded.
    #[inline]
    pub fn next(&mut self, slot: usize, pc: u32, thumb: bool) -> Option<usize> {
        let fits = |block: &BasicBlock| block.start_pc == pc && block.thumb == thumb && !block.ops.is_empty();
        let block = &self.blocks[slot];
        if fits(block) {
            return Some(slot);
        }
        if let Some(chain) = block.chain
            && fits(&self.blocks[chain as usize])
        {
            return Some(chain as usize);
        }
        let next = self.find(pc).filter(|&next| fits(&self.blocks[next]))?;
        // The first one stays, or a branch that alternates would write each time.
        self.blocks[slot].chain.get_or_insert(next as u32);
        Some(next)
    }

    fn touch(&mut self, set: usize, way: usize) {
        let used = &mut self.used[set];
        *used |= 1 << way;
        if *used == (1 << WAYS) - 1 {
            *used = 1 << way;
        }
    }
}

/// Code has aligned addresses close to each other. This spreads them better than taking some of their bits.
fn set_of(pc: u32) -> usize {
    let hash = pc.wrapping_mul(0x9E37_79B9); // 2^32 / golden ratio
    ((hash ^ hash >> 16) >> 4) as usize % SETS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fast_decode::FastOp;

    fn add(cache: &mut BlockCache, pc: u32, end: u32) -> usize {
        let (slot, found) = cache.find_or_allocate(pc);
        assert!(!found);
        cache.blocks[slot].end_pc = end;
        cache.blocks[slot].ops.push(FastOp::default());
        slot
    }

    #[test]
    fn a_full_set_loses_a_block_that_was_not_used_lately() {
        let mut cache = BlockCache::new();
        let same: Vec<u32> = (0..).step_by(4).filter(|&pc| set_of(pc) == 7).take(5).collect();
        for &pc in &same[..4] {
            add(&mut cache, pc, pc + 4);
        }
        // The fourth one started a new round, in which only it and this one were used.
        assert!(cache.find(same[0]).is_some());
        add(&mut cache, same[4], same[4] + 4);
        let left: Vec<bool> = same.iter().map(|&pc| cache.find(pc).is_some()).collect();
        assert_eq!(left, [true, false, true, true, true]);
    }

    #[test]
    fn invalidation_takes_what_overlaps() {
        let mut cache = BlockCache::new();
        for pc in [0x1000, 0x1010, 0x1020, 0xFFFF_FFF0] {
            add(&mut cache, pc, pc.wrapping_add(0x10));
        }
        cache.invalidate(0x100F, 2);
        let left = |cache: &mut BlockCache| [0x1000, 0x1010, 0x1020, 0xFFFF_FFF0].map(|pc| cache.find(pc).is_some());
        assert_eq!(left(&mut cache), [false, false, true, true]);
        cache.invalidate(0x1020, 0);
        cache.invalidate(0x1000, 0x20);
        assert_eq!(left(&mut cache), [false, false, true, true]);
        cache.invalidate(0xFFFF_FFFC, 0x100);
        assert_eq!(left(&mut cache), [false, false, true, false]);
        cache.clear();
        assert_eq!(left(&mut cache), [false; 4]);
    }

    #[test]
    fn a_dropped_or_replaced_block_is_not_the_next_one() {
        let mut cache = BlockCache::new();
        let (a, b) = (add(&mut cache, 0x1000, 0x1010), add(&mut cache, 0x2000, 0x2010));
        assert_eq!(cache.next(a, 0x2000, false), Some(b));
        assert_eq!(cache.blocks[a].chain, Some(b as u32));
        assert_eq!(cache.next(a, 0x2000, true), None);
        assert_eq!(cache.next(a, 0x1000, false), Some(a));
        cache.invalidate(0x2000, 4);
        assert_eq!(cache.next(a, 0x2000, false), None);
        cache.blocks[b].start_pc = 0x3000;
        assert_eq!(cache.next(a, 0x2000, false), None);
    }
}
