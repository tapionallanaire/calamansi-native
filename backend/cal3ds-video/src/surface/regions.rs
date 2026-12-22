// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-surface-model`: sets and maps of address ranges, in place of `boost::icl`.
//!
//! Both are sorted vectors. The C++ has trees whose nodes come from a pool (`node_pool.h`), because a texture copy
//! that changes the owner of hundreds of separate rows took and gave back a node for each. Here such a copy is one
//! call with all of its rows ([`Regions::insert_all`], [`RegionMap::set_all`]): one pass over the pieces around them,
//! and one allocation.

use super::Interval;
use cal3ds_api::PAddr;
use std::ops::Range;

/// The addresses that two ranges share. Empty if there are none.
pub fn overlap<A: Copy + Ord>(a: &Range<A>, b: &Range<A>) -> Range<A> {
    a.start.max(b.start)..a.end.min(b.end)
}
/// Bytes in a range.
pub fn length(range: &Interval) -> u32 {
    range.end.0.saturating_sub(range.start.0)
}
/// An empty range lies in every other.
pub fn contains(outer: &Interval, inner: &Interval) -> bool {
    inner.is_empty() || (outer.start <= inner.start && inner.end <= outer.end)
}

/// A value for each address of some ranges (`boost::icl::interval_map`). Neighbours with the same value are one piece.
///
/// `A` is the kind of address: `PAddr`, or `u32` for a map of pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegionMap<T, A = PAddr> {
    ranges: Vec<Range<A>>,
    values: Vec<T>,
}
impl<T, A> Default for RegionMap<T, A> {
    fn default() -> Self {
        Self { ranges: Vec::new(), values: Vec::new() }
    }
}

impl<T: Copy + PartialEq, A: Copy + Ord> RegionMap<T, A> {
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }
    pub fn clear(&mut self) {
        self.ranges.clear();
        self.values.clear();
    }
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (Range<A>, T)> + '_ {
        self.ranges.iter().cloned().zip(self.values.iter().copied())
    }
    /// Pieces that share addresses with `range`, whole and in order (`equal_range`).
    pub fn overlapping(&self, range: &Range<A>) -> impl DoubleEndedIterator<Item = (Range<A>, T)> + '_ {
        let found = self.find(range);
        self.ranges[found.clone()].iter().cloned().zip(self.values[found].iter().copied())
    }
    /// Whether every address of `range` has a value.
    pub fn covers(&self, range: &Range<A>) -> bool {
        if range.is_empty() {
            return true;
        }
        let pieces = &self.ranges[self.find(range)];
        pieces.first().is_some_and(|piece| piece.start <= range.start)
            && pieces.last().is_some_and(|piece| piece.end >= range.end)
            && pieces.windows(2).all(|pair| pair[0].end == pair[1].start)
    }

    /// These return whether anything changed.
    pub fn set(&mut self, range: Range<A>, value: T) -> bool {
        self.change(&[range], |_| Some(value))
    }
    pub fn remove(&mut self, range: Range<A>) -> bool {
        !self.find(&range).is_empty() && self.change(&[range], |_| None)
    }

    /// Indices of the pieces that share addresses with `range`.
    fn find(&self, range: &Range<A>) -> Range<usize> {
        let first = self.ranges.partition_point(|piece| piece.end <= range.start);
        let end = self.ranges.partition_point(|piece| piece.start < range.end);
        first..end.max(first)
    }

    /// Gives every stretch inside of `parts` (sorted, apart from each other) the value that `new` makes of its old one.
    fn change(&mut self, parts: &[Range<A>], new: impl Fn(Option<T>) -> Option<T>) -> bool {
        let (Some(first), Some(last)) = (parts.first(), parts.last()) else { return false };
        if first.is_empty() {
            return false;
        }
        // With the pieces that only touch, because they may become one with a new one.
        let from = self.ranges.partition_point(|piece| piece.end < first.start);
        let to = self.ranges.partition_point(|piece| piece.start <= last.end);

        let mut changed = Self::default();
        let mut old = Walk { map: self, next: from, end: to };
        let mut at = self.ranges.get(from).map_or(first.start, |piece| piece.start.min(first.start));
        for part in parts {
            old.advance(at..part.start, |range, value| changed.push(range, value));
            old.advance(part.clone(), |range, value| changed.push(range, new(value)));
            at = part.end;
        }
        let end = self.ranges[from..to].last().map_or(at, |piece| piece.end);
        old.advance(at..end, |range, value| changed.push(range, value));

        if changed.ranges == self.ranges[from..to] && changed.values == self.values[from..to] {
            return false;
        }
        self.ranges.splice(from..to, changed.ranges);
        self.values.splice(from..to, changed.values);
        true
    }

    fn push(&mut self, range: Range<A>, value: Option<T>) {
        let Some(value) = value else { return };
        match (self.ranges.last_mut(), self.values.last()) {
            (Some(last), Some(same)) if last.end == range.start && *same == value => last.end = range.end,
            _ => {
                self.ranges.push(range);
                self.values.push(value);
            }
        }
    }
}

impl<T: Copy + PartialEq> RegionMap<T> {
    pub fn set_all(&mut self, regions: &Regions, value: T) -> bool {
        self.change(&regions.0.ranges, |_| Some(value))
    }
    pub fn remove_all(&mut self, regions: &Regions) -> bool {
        self.change(&regions.0.ranges, |_| None)
    }
}
impl<A: Copy + Ord> RegionMap<i32, A> {
    /// Counts up or down. Where the count comes to 0 there is no piece any more.
    pub fn add(&mut self, range: Range<A>, delta: i32) -> bool {
        self.change(&[range], |count| Some(count.unwrap_or(0) + delta).filter(|count| *count != 0))
    }
}

/// Goes through some pieces of a map once, section by section.
struct Walk<'a, T, A> {
    map: &'a RegionMap<T, A>,
    next: usize,
    end: usize,
}
impl<T: Copy, A: Copy + Ord> Walk<'_, T, A> {
    /// Hands out each stretch of `section` with its value, and the gaps with `None`.
    fn advance(&mut self, section: Range<A>, mut take: impl FnMut(Range<A>, Option<T>)) {
        let mut at = section.start;
        while self.next < self.end {
            let piece = &self.map.ranges[self.next];
            let part = overlap(piece, &section);
            if !part.is_empty() {
                if at < part.start {
                    take(at..part.start, None);
                }
                at = part.end;
                take(part, Some(self.map.values[self.next]));
            }
            if piece.end > section.end {
                break;
            }
            self.next += 1;
        }
        if at < section.end {
            take(at..section.end, None);
        }
    }
}

/// Sorted intervals without overlaps (`boost::icl::interval_set`). Neighbours are one interval.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Regions(RegionMap<()>);

impl Regions {
    /// `rows` pieces of `row_size` bytes, `row_stride` apart.
    pub fn of_rows(addr: PAddr, row_size: u32, row_stride: u32, rows: u32) -> Self {
        debug_assert!(row_stride >= row_size || rows <= 1);
        let mut regions = Self::default();
        if row_size != 0 {
            for row in 0..rows {
                let start = addr.offset(row * row_stride);
                regions.0.push(start..start.offset(row_size), Some(()));
            }
        }
        regions
    }

    pub fn insert(&mut self, range: Interval) {
        if !self.covers(&range) {
            self.0.set(range, ());
        }
    }
    pub fn remove(&mut self, range: Interval) {
        self.0.remove(range);
    }
    /// Returns whether anything was missing.
    pub fn insert_all(&mut self, regions: &Self) -> bool {
        self.0.set_all(regions, ())
    }
    /// Returns whether anything was there.
    pub fn remove_all(&mut self, regions: &Self) -> bool {
        self.0.remove_all(regions)
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn intersects(&self, range: &Interval) -> bool {
        !self.0.find(range).is_empty()
    }
    pub fn covers(&self, range: &Interval) -> bool {
        self.0.covers(range)
    }
    /// The first interval that shares addresses with `range`, whole.
    pub fn first_overlapping(&self, range: &Interval) -> Option<&Interval> {
        self.0.ranges[self.0.find(range)].first()
    }
    /// Parts of `range` that are in the set.
    pub fn within(&self, range: &Interval) -> Vec<Interval> {
        self.0.ranges[self.0.find(range)].iter().map(|piece| overlap(piece, range)).collect()
    }
    /// The same as a set.
    pub fn clipped(&self, range: &Interval) -> Self {
        let ranges = self.within(range);
        Self(RegionMap { values: vec![(); ranges.len()], ranges })
    }
    pub fn iter(&self) -> std::slice::Iter<'_, Interval> {
        self.0.ranges.iter()
    }
}
impl From<Interval> for Regions {
    fn from(range: Interval) -> Self {
        let mut regions = Self::default();
        regions.insert(range);
        regions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: u32 = 64;

    fn bytes(range: Range<u32>) -> Interval {
        PAddr(range.start)..PAddr(range.end)
    }
    fn slots_of(range: &Interval) -> Range<usize> {
        range.start.0 as usize..range.end.0 as usize
    }

    struct Random(u32);
    impl Random {
        fn below(&mut self, end: u32) -> u32 {
            self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
            (self.0 >> 16) % end
        }
        fn range(&mut self) -> Interval {
            let start = self.below(SIZE);
            bytes(start..start + self.below((SIZE - start).min(20) + 1))
        }
    }

    /// What the map has to be, from one value for each address.
    fn pieces<T: Copy + PartialEq>(model: &[Option<T>]) -> Vec<(Interval, T)> {
        let mut pieces: Vec<(Interval, T)> = Vec::new();
        for (at, value) in (0..).zip(model) {
            match (value, pieces.last_mut()) {
                (Some(value), Some((range, last))) if range.end.0 == at && last == value => range.end.0 += 1,
                (Some(value), _) => pieces.push((bytes(at..at + 1), *value)),
                (None, _) => {}
            }
        }
        pieces
    }

    /// Every operation against a model with one value for each byte.
    #[test]
    fn map_is_the_same_as_one_value_for_each_address() {
        let mut random = Random(1);
        let mut map = RegionMap::<i32>::default();
        let mut model = [None::<i32>; SIZE as usize];
        for step in 0..40_000 {
            let before = model;
            let value = random.below(3) as i32 + 1;
            let range = random.range();
            let slots = slots_of(&range);
            let changed = match random.below(5) {
                0 => {
                    model[slots].fill(Some(value));
                    map.set(range, value)
                }
                1 => {
                    model[slots].fill(None);
                    map.remove(range)
                }
                2 => {
                    let delta = if step % 2 == 0 { 1 } else { -1 };
                    for slot in &mut model[slots] {
                        *slot = Some(slot.unwrap_or(0) + delta).filter(|count| *count != 0);
                    }
                    map.add(range, delta)
                }
                operation => {
                    let size = random.below(4);
                    let stride = size + random.below(5);
                    let count = random.below(8);
                    let start = random.below(SIZE - 7 * 7 - 3);
                    let new = (operation == 3).then_some(value);
                    for row in 0..count {
                        let row = (start + row * stride) as usize;
                        model[row..row + size as usize].fill(new);
                    }
                    let rows = Regions::of_rows(PAddr(start), size, stride, count);
                    if new.is_some() { map.set_all(&rows, value) } else { map.remove_all(&rows) }
                }
            };
            assert_eq!(changed, before != model);
            assert!(map.iter().eq(pieces(&model)), "{map:?}");
            assert_eq!(map.is_empty(), model == [None; SIZE as usize]);

            let asked = random.range();
            let inside = &model[slots_of(&asked)];
            assert_eq!(map.covers(&asked), inside.iter().all(Option::is_some));
            if !asked.is_empty() {
                let overlapping = pieces(&model).into_iter().filter(|(piece, _)| !overlap(piece, &asked).is_empty());
                assert!(map.overlapping(&asked).eq(overlapping));
            }
        }
    }

    #[test]
    fn set_is_the_same_as_one_bit_for_each_address() {
        let mut random = Random(2);
        let mut set = Regions::default();
        let mut model = [None::<()>; SIZE as usize];
        for _ in 0..20_000 {
            let range = random.range();
            let slots = slots_of(&range);
            if random.below(2) == 0 {
                model[slots].fill(Some(()));
                set.insert(range);
            } else {
                model[slots].fill(None);
                set.remove(range);
            }
            assert!(set.iter().cloned().eq(pieces(&model).into_iter().map(|(range, ())| range)));

            let asked = random.range();
            let mut inside = [None; SIZE as usize];
            let slots = slots_of(&asked);
            inside[slots.clone()].copy_from_slice(&model[slots.clone()]);
            assert_eq!(set.covers(&asked), inside[slots].iter().all(Option::is_some));
            if !asked.is_empty() {
                let within: Vec<_> = pieces(&inside).into_iter().map(|(range, ())| range).collect();
                assert_eq!(set.intersects(&asked), !within.is_empty());
                assert_eq!(set.within(&asked), within);
                assert!(set.clipped(&asked).iter().eq(&within));
            }
        }
    }

    #[test]
    fn neighbours_join_and_the_end_of_the_address_space_is_reached() {
        let mut set = Regions::from(bytes(0..8));
        set.insert(bytes(8..16));
        set.insert(bytes(u32::MAX - 8..u32::MAX));
        assert!(set.iter().cloned().eq([bytes(0..16), bytes(u32::MAX - 8..u32::MAX)]));
        set.remove(bytes(4..u32::MAX));
        assert!(set.iter().cloned().eq([bytes(0..4)]));
        // Rows without a gap are one piece.
        assert_eq!(Regions::of_rows(PAddr(16), 8, 8, 4), Regions::from(bytes(16..48)));

        // Of pages.
        let mut map = RegionMap::<_, u32>::default();
        map.set(0..8, 1);
        map.set(8..16, 2);
        assert!(map.covers(&(4..12)));
        assert_eq!(map.iter().count(), 2);
        map.set(0..8, 2);
        assert!(map.iter().eq([(0..16, 2)]));
    }
}
