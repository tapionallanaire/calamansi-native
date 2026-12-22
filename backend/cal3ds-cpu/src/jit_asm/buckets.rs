// SPDX-License-Identifier: GPL-3.0-or-later
//! Which blocks were made from which guest memory.

use super::Location;
use cal3ds_api::VAddr;
use std::collections::HashMap;
use std::ops::RangeInclusive;

const BUCKET_BITS: u32 = 6;

/// Which blocks were made from which guest memory, for telling which to throw away when that memory changes.
///
/// Kept by buckets of 64 bytes of guest memory and not by the exact stretches: a block takes from several places
/// (its code, and each word it holds as a constant), and the same memory is part of many blocks. An interval map
/// with a set of blocks for each interval copies those sets whenever a new stretch cuts an interval in two, which
/// with thousands of blocks over the same memory took most of the time of making a block. Here a stretch is a few
/// appends. A block is thrown away when anything in a bucket it took from changes: now and then one more than
/// strictly needed, never one less.
///
/// A block that was thrown away stays listed in its other buckets until those are taken as well; a block that is
/// no longer there is of no consequence to who asks.
#[derive(Debug, Default)]
pub struct GuestCodeBuckets {
    buckets: HashMap<u32, Vec<Location>>,
}

impl GuestCodeBuckets {
    /// The stretch from `first` to `last` (both part of it) belongs to `block`.
    pub fn add(&mut self, first: VAddr, last: VAddr, block: Location) {
        // A stretch is a run of instructions translated one after the other: a few hundred bytes at the most.
        // Anything far longer is not a stretch but two addresses that were taken for the ends of one, and walking
        // it bucket by bucket would not end in any useful time: what lies at its two ends is kept, which is where
        // code was read.
        const LONGEST: u32 = 0x10000;
        let (first, last) = (first.0, last.0);
        if last >= first && last - first > LONGEST {
            self.add(VAddr(first), VAddr(first + 0xFF), block);
            self.add(VAddr(last - 0xFF), VAddr(last), block);
            return;
        }
        for bucket in first >> BUCKET_BITS..=last >> BUCKET_BITS {
            let blocks = self.buckets.entry(bucket).or_default();
            if blocks.last() != Some(&block) {
                blocks.push(block);
            }
        }
    }

    pub fn clear(&mut self) {
        self.buckets.clear();
    }

    /// The blocks that took code from anywhere in `ranges`, each once and in order. They are forgotten there.
    pub fn take(&mut self, ranges: impl IntoIterator<Item = RangeInclusive<VAddr>>) -> Vec<Location> {
        let mut taken = Vec::new();
        for range in ranges {
            if range.is_empty() {
                continue;
            }
            let buckets = range.start().0 >> BUCKET_BITS..=range.end().0 >> BUCKET_BITS;
            if (buckets.end() - buckets.start()) as usize >= self.buckets.len() {
                // A long range: every bucket there is, looked at once.
                taken.extend(self.buckets.extract_if(|bucket, _| buckets.contains(bucket)).flat_map(|(_, b)| b));
            } else {
                taken.extend(buckets.filter_map(|bucket| self.buckets.remove(&bucket)).flatten());
            }
        }
        taken.sort_unstable();
        taken.dedup();
        taken
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Location = Location(0x1000);
    const B: Location = Location(0x1_0000_1000);
    const C: Location = Location(0x2000);

    #[test]
    fn takes_by_bucket_and_forgets() {
        // The same with few buckets (all of them looked at) and with many (looked up one by one).
        for others in [0, 100] {
            let mut map = GuestCodeBuckets::default();
            for n in 0..others {
                map.add(VAddr(0x8000_0000 + n * 64), VAddr(0x8000_0000 + n * 64), C);
            }
            map.add(VAddr(0x1000), VAddr(0x107F), B);
            map.add(VAddr(0x1000), VAddr(0x1043), A);
            map.add(VAddr(0x2000), VAddr(0x2003), A);
            assert_eq!(
                map.take([VAddr(0xF00)..=VAddr(0xFFF), VAddr(0x1080)..=VAddr(0x1FFF), VAddr(0x2040)..=VAddr(0x2040)]),
                []
            );
            // Not in the stretch of A, but in a bucket of it.
            assert_eq!(map.take([VAddr(0x107C)..=VAddr(0x107F)]), [A, B]);
            assert_eq!(map.take([VAddr(0x1040)..=VAddr(0x107F)]), []);
            // A is still listed where it was not taken.
            assert_eq!(map.take([VAddr(0x1000)..=VAddr(0x1000), VAddr(0x2000)..=VAddr(0x2000)]), [A, B]);
            assert_eq!(map.take([VAddr(0)..=VAddr(0x7FFF_FFFF)]), []);
            assert_eq!(map.take([VAddr(0)..=VAddr(u32::MAX)]).len(), (others != 0) as usize);
            assert!(map.buckets.is_empty());
        }
    }

    #[test]
    fn a_stretch_that_is_none_keeps_its_ends() {
        let mut map = GuestCodeBuckets::default();
        map.add(VAddr(0x100), VAddr(0xFFFF_FFFF), A);
        assert!(map.buckets.len() < 16);
        assert_eq!(map.take([VAddr(0x8000_0000)..=VAddr(0x8000_0000)]), []);
        assert_eq!(map.take([VAddr(0x1FF)..=VAddr(0x1FF)]), [A]);
        assert_eq!(map.take([VAddr(0xFFFF_FFFF)..=VAddr(0xFFFF_FFFF)]), [A]);
        map.clear();
        assert_eq!(map.take([VAddr(0)..=VAddr(u32::MAX)]), []);
    }
}
