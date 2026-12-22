// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-liveness`: sets of guest memory, each piece with what it is used as.

use cal3ds_api::PAddr;

/// What a piece of memory is used as: plain bytes (0), or a surface with rows of a certain length and
/// pixels of a certain size. Kind in the top 4 bits, then bits per pixel, then width.
///
/// Games use the same memory for several surfaces in a frame, and the pixels of one are not an image for
/// another whose rows have another length.
pub type MemoryLayout = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum LayoutKind {
    /// Copies, fills and reads by the game
    Bytes = 0,
    /// The colour buffer of a draw, or the source of a display transfer
    Colour = 1,
    /// The depth values of a draw's depth/stencil buffer
    Depth = 2,
    /// What a draw samples
    Texture = 3,
    /// The stencil values of a draw's depth/stencil buffer
    Stencil = 4,
}

pub const fn make_layout(kind: LayoutKind, width: u32, bits_per_pixel: u32) -> MemoryLayout {
    ((kind as u32) << 28) | (bits_per_pixel << 16) | width
}
/// The length of a row and the size of a pixel, without the kind.
pub const fn layout_pixels(layout: MemoryLayout) -> u32 {
    layout & 0x0FFF_FFFF
}
const fn is_kind(layout: MemoryLayout, kind: LayoutKind) -> bool {
    layout >> 28 == kind as u32
}

/// A piece of guest memory and what it is used as.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryRange {
    pub start: PAddr,
    pub end: PAddr,
    pub layout: MemoryLayout,
}
impl MemoryRange {
    pub const fn new(start: PAddr, end: PAddr, layout: MemoryLayout) -> Self {
        Self { start, end, layout }
    }
    pub fn is_empty(&self) -> bool {
        self.start >= self.end
    }
    /// Whether the two share memory.
    pub fn overlaps(&self, other: &Self) -> bool {
        self.start < other.end && other.start < self.end
    }
    /// Whether what is stored as one can be read as the other.
    pub fn same_image(&self, other: &Self) -> bool {
        if self.layout == 0 || other.layout == 0 {
            return true;
        }
        let texture = is_kind(self.layout, LayoutKind::Texture);
        if texture || is_kind(other.layout, LayoutKind::Texture) {
            // A texture may be laid over colours with rows of another length and still be of use, to
            // average them for one. Over depth or stencil only where the rows line up.
            let drawn_as = if texture { other.layout } else { self.layout };
            return !(is_kind(drawn_as, LayoutKind::Depth) || is_kind(drawn_as, LayoutKind::Stencil))
                || layout_pixels(self.layout) == layout_pixels(other.layout);
        }
        self.layout == other.layout
    }
    fn shares_image(&self, other: &Self) -> bool {
        self.overlaps(other) && self.same_image(other)
    }
}

/// Lines of bytes with gaps between them, as a texture copy writes them: `line` bytes written, `gap` bytes
/// left alone, and so on from `origin` (an image of 240 columns copied into rows of 256). None if `line` is 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct LinePattern {
    pub origin: PAddr,
    pub line: u32,
    pub gap: u32,
}
impl LinePattern {
    /// Whether the lines of the two are the same bytes wherever both have lines.
    pub fn same_lines(&self, other: &Self) -> bool {
        self.line != 0
            && self.line == other.line
            && self.gap == other.gap
            && self.origin.0.abs_diff(other.origin.0).is_multiple_of(self.line + self.gap)
    }
}

/// Takes the memory of `range` out of `pieces`, each of which has its range where `range_of` says. With
/// `same_layout_only`, only pieces with exactly the layout of `range` are cut.
pub fn cut_out_range<T: Clone>(
    pieces: &mut Vec<T>,
    range: &MemoryRange,
    same_layout_only: bool,
    range_of: impl Fn(&mut T) -> &mut MemoryRange,
) {
    let mut index = 0;
    while index < pieces.len() {
        let piece = range_of(&mut pieces[index]);
        if !piece.overlaps(range) || (same_layout_only && piece.layout != range.layout) {
            index += 1;
            continue;
        }
        match (piece.start < range.start, piece.end > range.end) {
            (true, true) => {
                let mut rest = pieces[index].clone();
                range_of(&mut rest).start = range.end;
                range_of(&mut pieces[index]).end = range.start;
                pieces.insert(index + 1, rest);
                index += 2;
            }
            (true, false) => {
                piece.end = range.start;
                index += 1;
            }
            (false, true) => {
                piece.start = range.end;
                index += 1;
            }
            (false, false) => {
                pieces.remove(index);
            }
        }
    }
}

/// A piece of which the gaps between the lines are all that is left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Gaps {
    range: MemoryRange,
    lines: LinePattern,
}

/// Pieces of guest memory, kept sorted and merged per layout, so that the same pieces are the same value.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct MemoryRanges {
    /// Sorted by layout, then start. Those of one layout neither overlap nor touch.
    ranges: Vec<MemoryRange>,
    gaps: Vec<Gaps>,
}
impl Clone for MemoryRanges {
    fn clone(&self) -> Self {
        Self { ranges: self.ranges.clone(), gaps: self.gaps.clone() }
    }
    /// Keeps the buffers: this runs several times per frame.
    fn clone_from(&mut self, source: &Self) {
        self.ranges.clone_from(&source.ranges);
        self.gaps.clone_from(&source.gaps);
    }
}
impl MemoryRanges {
    /// Most pieces with gaps. Past it a piece stays whole, which can only make more work needed.
    const MAX_GAPS: usize = 16;

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty() && self.gaps.is_empty()
    }
    /// Number of pieces.
    pub fn len(&self) -> usize {
        self.ranges.len() + self.gaps.len()
    }
    pub fn clear(&mut self) {
        self.ranges.clear();
        self.gaps.clear();
    }
    /// Each piece in turn, those of which only gaps are left among them.
    pub fn iter(&self) -> impl Iterator<Item = &MemoryRange> {
        self.ranges.iter().chain(self.gaps.iter().map(|piece| &piece.range))
    }

    /// Whether any of them shares memory with the range and can be read as it.
    pub fn intersects(&self, range: &MemoryRange) -> bool {
        self.iter().any(|piece| piece.shares_image(range))
    }
    /// The same for what a copy writes into the range in lines: of a piece of which only the gaps between
    /// such lines are left (`remove_lines`), a copy with the same lines touches nothing.
    pub fn intersects_lines(&self, range: &MemoryRange, lines: &LinePattern) -> bool {
        self.ranges.iter().any(|piece| piece.shares_image(range))
            || self.gaps.iter().any(|piece| piece.range.shares_image(range) && !piece.lines.same_lines(lines))
    }
    /// The range from the first to the last byte it has in common with those that can be read as it; empty
    /// if there is none.
    pub fn hull(&self, range: &MemoryRange) -> MemoryRange {
        let mut hull = MemoryRange::default();
        for piece in self.iter().filter(|piece| piece.shares_image(range)) {
            let start = piece.start.max(range.start);
            let end = piece.end.min(range.end);
            hull = if hull.is_empty() {
                MemoryRange::new(start, end, range.layout)
            } else {
                MemoryRange::new(hull.start.min(start), hull.end.max(end), range.layout)
            };
        }
        hull
    }

    pub fn add(&mut self, mut range: MemoryRange) {
        if range.is_empty() {
            return;
        }
        // Everything of its layout that it overlaps or touches becomes one with it.
        let first = self.ranges.partition_point(|other| (other.layout, other.end) < (range.layout, range.start));
        let mut last = first;
        while let Some(other) = self.ranges.get(last)
            && other.layout == range.layout
            && other.start <= range.end
        {
            range.start = range.start.min(other.start);
            range.end = range.end.max(other.end);
            last += 1;
        }
        if first == last {
            self.ranges.insert(first, range);
        } else {
            self.ranges[first] = range;
            self.ranges.drain(first + 1..last);
        }
    }
    /// Takes the memory of the range out, whatever it is laid out as.
    pub fn remove(&mut self, range: &MemoryRange) {
        self.cut(range, false);
    }
    /// Takes the memory of the range out of pieces with exactly its layout only: overwriting depth values
    /// leaves stencil, raw bytes and texture reads alone.
    pub fn remove_layout(&mut self, range: &MemoryRange) {
        self.cut(range, true);
    }
    fn cut(&mut self, range: &MemoryRange, same_layout_only: bool) {
        if range.is_empty() {
            return;
        }
        cut_out_range(&mut self.ranges, range, same_layout_only, |piece| piece);
        if !self.gaps.is_empty() {
            cut_out_range(&mut self.gaps, range, same_layout_only, |piece| &mut piece.range);
            self.sort_gaps();
        }
    }
    /// Takes the lines out of the memory of the range, which is what a copy with gaps replaces: what the
    /// pieces hold of the range is left for the gaps alone.
    pub fn remove_lines(&mut self, range: &MemoryRange, lines: &LinePattern) {
        if range.is_empty() || lines.line == 0 {
            return;
        }
        let mut left = [Gaps::default(); Self::MAX_GAPS];
        let mut count = 0;
        for other in self.ranges.iter().filter(|other| other.overlaps(range)) {
            if self.gaps.len() + count >= Self::MAX_GAPS {
                return;
            }
            let part = MemoryRange::new(other.start.max(range.start), other.end.min(range.end), other.layout);
            left[count] = Gaps { range: part, lines: *lines };
            count += 1;
        }
        if count == 0 {
            return;
        }
        cut_out_range(&mut self.ranges, range, false, |piece| piece);
        for mut piece in left.into_iter().take(count) {
            // With what is there of its layout and its lines that it overlaps or touches it becomes one, as
            // ranges do.
            self.gaps.retain(|other| {
                let joins = other.range.layout == piece.range.layout
                    && other.lines == piece.lines
                    && other.range.start <= piece.range.end
                    && piece.range.start <= other.range.end;
                if joins {
                    piece.range.start = piece.range.start.min(other.range.start);
                    piece.range.end = piece.range.end.max(other.range.end);
                }
                !joins
            });
            self.gaps.push(piece);
        }
        self.sort_gaps();
    }
    fn sort_gaps(&mut self) {
        self.gaps.sort_unstable_by_key(|piece| (piece.range.start, piece.range.end, piece.range.layout, piece.lines));
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_random::Random;
    use super::*;

    fn range(start: u32, end: u32, layout: MemoryLayout) -> MemoryRange {
        MemoryRange::new(PAddr(start), PAddr(end), layout)
    }
    const COLOUR240: MemoryLayout = make_layout(LayoutKind::Colour, 240, 32);
    const DEPTH240: MemoryLayout = make_layout(LayoutKind::Depth, 240, 24);
    const DEPTH128: MemoryLayout = make_layout(LayoutKind::Depth, 128, 24);
    const TEXTURE240: MemoryLayout = make_layout(LayoutKind::Texture, 240, 32);

    #[test]
    fn merges_neighbours_and_splits_on_a_cut_in_the_middle() {
        let mut set = MemoryRanges::default();
        set.add(range(0x18000000, 0x18001000, COLOUR240));
        set.add(range(0x18001000, 0x18002000, COLOUR240));
        assert_eq!(set.len(), 1);
        set.remove(&range(0x18000800, 0x18001200, 0));
        assert_eq!(set.len(), 2);
        assert!(set.intersects(&range(0x18000000, 0x18000800, COLOUR240)));
        assert!(!set.intersects(&range(0x18000800, 0x18001200, COLOUR240)));
        assert!(set.intersects(&range(0x18001200, 0x18002000, COLOUR240)));
        let hull = set.hull(&range(0x18000400, 0x18001800, COLOUR240));
        assert_eq!(hull, range(0x18000400, 0x18001800, COLOUR240));
    }

    #[test]
    fn layouts_decide_what_can_be_read_as_what() {
        let mut set = MemoryRanges::default();
        set.add(range(0x18010000, 0x18020000, DEPTH240));
        assert!(!set.intersects(&range(0x18010000, 0x18020000, COLOUR240)));
        assert!(!set.intersects(&range(0x18010000, 0x18020000, DEPTH128)));
        assert!(set.intersects(&range(0x18010000, 0x18020000, DEPTH240)));
        assert!(set.intersects(&range(0x18010000, 0x18020000, 0)));
        let mut colours = MemoryRanges::default();
        colours.add(range(0x18030000, 0x18040000, COLOUR240));
        assert!(colours.intersects(&range(0x18030000, 0x18040000, TEXTURE240)));
    }

    #[test]
    fn depth_and_stencil_are_apart() {
        let of = |kind, width| range(0x18300000, 0x18301000, make_layout(kind, width, 32));
        let depth = of(LayoutKind::Depth, 240);
        let stencil = of(LayoutKind::Stencil, 240);
        let bytes = range(0x18300000, 0x18301000, 0);
        let texture = of(LayoutKind::Texture, 240);
        let other_texture = of(LayoutKind::Texture, 128);
        assert!(!depth.same_image(&stencil));
        assert!(depth.same_image(&bytes) && stencil.same_image(&bytes));
        assert!(depth.same_image(&texture) && stencil.same_image(&texture));
        assert!(!depth.same_image(&other_texture) && !stencil.same_image(&other_texture));

        let mut live = MemoryRanges::default();
        for piece in [depth, stencil, bytes, texture] {
            live.add(piece);
        }
        live.remove_layout(&depth);
        assert_eq!(live.len(), 3);
        assert!(live.intersects(&stencil) && live.intersects(&bytes) && live.intersects(&texture));

        let mut both = MemoryRanges::default();
        both.add(depth);
        both.add(stencil);
        both.remove_layout(&depth);
        assert!(!both.intersects(&depth));
        assert!(both.intersects(&stencil));
        live.remove(&depth);
        assert!(live.is_empty());
    }

    #[test]
    fn a_copy_with_the_same_lines_touches_no_gaps() {
        let whole = range(0x18050000, 0x18060000, COLOUR240);
        let mut set = MemoryRanges::default();
        set.add(whole);
        let lines = LinePattern { origin: PAddr(0x18050000), line: 960, gap: 64 };
        set.remove_lines(&whole, &lines);
        assert!(!set.intersects_lines(&whole, &lines));
        assert!(!set.intersects_lines(&whole, &LinePattern { origin: PAddr(0x18050000 + 1024), ..lines }));
        assert!(set.intersects_lines(&whole, &LinePattern { origin: PAddr(0x18050000 + 1020), ..lines }));
        assert!(set.intersects(&whole));
        assert!(set.intersects_lines(&whole, &LinePattern { origin: PAddr(0x18050000), line: 480, gap: 32 }));
    }

    #[test]
    fn too_many_gaps_leave_the_piece_whole() {
        let mut set = MemoryRanges::default();
        let lines = LinePattern { origin: PAddr(0), line: 12, gap: 4 };
        for index in 0..17 {
            set.add(range(index * 0x100, index * 0x100 + 0x80, 0));
        }
        set.remove_lines(&range(0, 0x1080, 0), &lines);
        assert!(set.gaps.is_empty() && set.ranges.len() == 17);
        set.remove_lines(&range(0, 0x1000, 0), &lines);
        assert_eq!((set.ranges.len(), set.gaps.len()), (1, 16));
        set.remove_lines(&range(0x1000, 0x1080, 0), &lines);
        assert_eq!((set.ranges.len(), set.gaps.len()), (1, 16));
    }

    /// Cutting pieces with gaps in two makes more of them than `remove_lines` would.
    #[test]
    fn no_more_gaps_are_taken_once_cuts_made_too_many() {
        let mut set = MemoryRanges::default();
        for index in 0..16 {
            set.add(range(index * 0x100, index * 0x100 + 0x80, 0));
        }
        let lines = LinePattern { origin: PAddr(0), line: 12, gap: 4 };
        set.remove_lines(&range(0, 0x1000, 0), &lines);
        set.remove(&range(0x20, 0x40, 0));
        assert_eq!((set.ranges.len(), set.gaps.len()), (0, 17));
        for index in 0..17 {
            set.add(range(0x2000 + index * 0x100, 0x2080 + index * 0x100, 0));
        }
        set.remove_lines(&range(0x2000, 0x2080, 0), &lines);
        set.remove_lines(&range(0x2000, 0x4000, 0), &lines);
        assert_eq!((set.ranges.len(), set.gaps.len()), (17, 17));
    }

    /// Bytes of a small memory per layout, the set written the obvious way.
    #[test]
    fn matches_a_set_of_bytes() {
        const SIZE: u32 = 96;
        let layouts = [0, COLOUR240, DEPTH240, DEPTH128, TEXTURE240];
        let mut random = Random(1);
        for _ in 0..400 {
            let mut set = MemoryRanges::default();
            // `exact` has the bytes that are really left, `loose` those without the lines taken out
            let mut exact = [[false; SIZE as usize]; 5];
            let mut loose = exact;
            for _ in 0..40 {
                let start = random.below(SIZE);
                let end = start + random.below(SIZE - start + 1);
                let which = random.below(5) as usize;
                let piece = range(start, end, layouts[which]);
                let bytes = start as usize..end as usize;
                match random.below(6) {
                    0..3 => {
                        set.add(piece);
                        exact[which][bytes.clone()].fill(true);
                        loose[which][bytes].fill(true);
                    }
                    3 => {
                        set.remove(&piece);
                        for row in exact.iter_mut().chain(&mut loose) {
                            row[bytes.clone()].fill(false);
                        }
                    }
                    4 => {
                        set.remove_layout(&piece);
                        exact[which][bytes.clone()].fill(false);
                        loose[which][bytes].fill(false);
                    }
                    _ => {
                        let lines = LinePattern { origin: PAddr(random.below(4)), line: 6, gap: 2 };
                        set.remove_lines(&piece, &lines);
                        for byte in bytes {
                            if (byte as u32 + 8 - lines.origin.0) % 8 < 6 {
                                exact.iter_mut().for_each(|row| row[byte] = false);
                            }
                        }
                    }
                }
                let sorted =
                    |a: &MemoryRange, b: &MemoryRange| a.layout < b.layout || (a.layout == b.layout && a.end < b.start);
                assert!(set.ranges.is_sorted_by(sorted), "{set:?}");
                for (layout, (exact, loose)) in layouts.iter().zip(exact.iter().zip(&loose)) {
                    for byte in 0..SIZE as usize {
                        let held = set.iter().any(|piece| {
                            piece.layout == *layout && (piece.start.0..piece.end.0).contains(&(byte as u32))
                        });
                        assert!(held || !exact[byte], "lost byte {byte} of layout {layout:X}");
                        assert!(!held || loose[byte], "invented byte {byte} of layout {layout:X}");
                    }
                }
                let asked = range(random.below(SIZE / 2), SIZE / 2 + random.below(SIZE / 2) + 1, layouts[which]);
                let held: Vec<u32> = (asked.start.0..asked.end.0)
                    .filter(|&byte| set.intersects(&range(byte, byte + 1, asked.layout)))
                    .collect();
                let hull = set.hull(&asked);
                assert_eq!(set.intersects(&asked), !held.is_empty());
                match (held.first(), held.last()) {
                    (Some(&first), Some(&last)) => assert_eq!(hull, range(first, last + 1, asked.layout)),
                    _ => assert!(hull.is_empty()),
                }
            }
        }
    }
}
