// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-liveness`: the work of two frames, followed backwards from what is on display.

use super::KeyMap;
use super::memory_ranges::{LinePattern, MemoryLayout, MemoryRange, MemoryRanges};
use cal3ds_api::PAddr;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StepKind {
    #[default]
    Draw,
    Copy,
    Transfer,
    Fill,
    GuestRead,
}

/// How the rows of something a draw reads go with the rows of its target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Link {
    /// Any of it may go into any row.
    Whole,
    /// What the target held, row for row. `buffer`: 0 colour, 1 depth values, 2 stencil values.
    Rows { buffer: u8 },
    /// A texture whose rows go with those of the target in a straight line:
    /// row of the texture = `scale` * row of the target + `offset`, both as rows of memory.
    /// `scale` and `row_bytes` must not be 0. `buffer` is not used.
    Mapped { buffer: u8, scale: f32, offset: f32, row_bytes: u32, rows: u32, edge: Edge },
}
impl Link {
    /// Whether rows `first..last` of the target take from more than one row past the texture's edge.
    pub fn past_edge(&self, first: u32, last: u32) -> bool {
        let Link::Mapped { scale, offset, rows, .. } = *self else {
            return false;
        };
        let (low, high) = mapped_span(scale, offset, first, last);
        low < -1.0 || high > rows as f32 + 1.0
    }
}
/// What a texture has past its edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Stops,
    Repeats,
    Mirrors,
}

/// Rows of the texture for the two ends of `first..last`, the lower one first.
fn mapped_span(scale: f32, offset: f32, first: u32, last: u32) -> (f32, f32) {
    let one_end = scale * first as f32 + offset;
    let other_end = scale * last as f32 + offset;
    (one_end.min(other_end), one_end.max(other_end))
}

/// One piece of work in a frame. Colour, depth and stencil are its three writes.
#[derive(Debug, Default, PartialEq)]
pub struct Step {
    pub key: u64,
    pub kind: StepKind,
    pub writes: [MemoryRange; 3],
    /// What it reads. Without a link any of it may go into any row, as with [`Link::Whole`], but a draw does
    /// not count as a copy for it.
    pub reads: Vec<(MemoryRange, Option<Link>)>,
    /// First row, and the one after the last. `(_, 0)`: not followed by rows.
    pub rows: (u32, u32),
    pub buffer_start: [PAddr; 3],
    /// Not 0 for a write that is not empty, if the step is followed by rows.
    pub row_bytes: [u32; 3],
    pub buffer_layout: [MemoryLayout; 3],
    pub lines: LinePattern,
    /// All of the colour it writes is new, whatever was there.
    pub replaces: bool,
    pub replaces_depth: bool,
    pub replaces_stencil: bool,
    /// What it writes is an image of its own, although a copy may leave gaps in it.
    pub renews: bool,
    pub shown: bool,
    pub always_carried_out: bool,
    pub is_image: bool,
}
impl Clone for Step {
    fn clone(&self) -> Self {
        Self { reads: self.reads.clone(), ..*self }
    }
    /// Keeps the buffer: looks are kept for later in every frame.
    fn clone_from(&mut self, source: &Self) {
        let mut reads = std::mem::take(&mut self.reads);
        reads.clone_from(&source.reads);
        *self = Self { reads, ..*source };
    }
}
impl Step {
    pub fn follows_rows(&self) -> bool {
        self.rows.1 != 0
    }
    /// The memory of rows `first..last` of one of its buffers.
    pub fn rows_of(&self, buffer: usize, first: u32, last: u32) -> MemoryRange {
        let start = self.buffer_start[buffer];
        let bytes = self.row_bytes[buffer];
        MemoryRange::new(
            start.offset(first.wrapping_mul(bytes)),
            start.offset(last.wrapping_mul(bytes)),
            self.buffer_layout[buffer],
        )
    }
    /// The rows of a buffer that hold any of `part`.
    fn rows_holding(&self, buffer: usize, part: &MemoryRange) -> (u32, u32) {
        rows_holding(self.buffer_start[buffer], self.row_bytes[buffer], part)
    }
    /// Rows in whole tiles, as far as the step has them. `None` if it has none of them.
    fn clip_to_tiles(&self, (first, last): (u32, u32)) -> Option<(u32, u32)> {
        let first = tile_down(first).max(self.rows.0);
        let last = tile_up(last).min(self.rows.1);
        (last > first).then_some((first, last))
    }

    /// Rows of a draw whose result is in `live`.
    pub fn needed_rows(&self, live: &MemoryRanges) -> Option<(u32, u32)> {
        if self.shown {
            return Some(self.rows);
        }
        let (mut first, mut last) = (u32::MAX, 0);
        for (buffer, write) in self.writes.iter().enumerate() {
            let hull = live.hull(write);
            if !hull.is_empty() {
                let (from, to) = self.rows_holding(buffer, &hull);
                first = first.min(from);
                last = last.max(to);
            }
        }
        if last <= first { None } else { self.clip_to_tiles((first, last)) }
    }

    /// The same for a display transfer: of one that is shown, only what lies in the places on display. With
    /// `images`, all of each image counts, seen or not.
    pub fn transfer_rows(&self, live: &MemoryRanges, shown: &[ShownPlace], images: bool) -> Option<(u32, u32)> {
        if images && self.is_image {
            return Some(self.rows);
        }
        let write = &self.writes[0];
        let mut wanted = live.hull(write);
        if !images && self.shown {
            for (place, _) in shown.iter().filter(|(place, _)| place.overlaps(write)) {
                let start = place.start.max(write.start);
                let end = place.end.min(write.end);
                wanted = if wanted.is_empty() {
                    MemoryRange::new(start, end, 0)
                } else {
                    MemoryRange::new(wanted.start.min(start), wanted.end.max(end), wanted.layout)
                };
            }
        }
        if wanted.is_empty() { None } else { self.clip_to_tiles(self.rows_holding(0, &wanted)) }
    }

    /// Adds what the step reads for its rows `first..last`.
    pub fn add_reads_for(&self, first: u32, last: u32, live: &mut MemoryRanges) {
        for (read, link) in &self.reads {
            let link = link.unwrap_or(Link::Whole);
            let (scale, offset, row_bytes, rows, edge) = match link {
                Link::Whole => {
                    live.add(*read);
                    continue;
                }
                Link::Rows { buffer } => {
                    live.add(self.rows_of(buffer.into(), first, last));
                    continue;
                }
                Link::Mapped { scale, offset, row_bytes, rows, edge, .. } => (scale, offset, row_bytes, rows, edge),
            };
            let height = rows as f32;
            let (low, high) = mapped_span(scale, offset, first, last);
            let (low, high) = (low + Solver::ROW_SLACK, high - Solver::ROW_SLACK);
            let mut add = |from: f32, to: f32| {
                let from = tile_down(from.clamp(0.0, height).floor() as u32);
                let to = tile_up(to.clamp(0.0, height).ceil() as u32).min(rows);
                if to > from {
                    let end = read.start.offset(to.wrapping_mul(row_bytes)).min(read.end);
                    live.add(MemoryRange::new(read.start.offset(from.wrapping_mul(row_bytes)), end, read.layout));
                }
            };
            if edge == Edge::Stops {
                // Past the edge the row at the edge is taken, or none.
                add(low.min(height - 1.0), high.max(1.0));
                continue;
            }
            if link.past_edge(first, last) {
                if low < -height || high > 2.0 * height {
                    live.add(*read);
                    continue;
                }
                let mirrors = edge == Edge::Mirrors;
                if low < 0.0 {
                    if mirrors { add(0.0, -low) } else { add(height + low, height) }
                }
                if high > height {
                    if mirrors { add(2.0 * height - high, height) } else { add(0.0, high - height) }
                }
            }
            add(low, high);
        }
    }

    /// The rows made from what is in `stale`: `add_reads_for` the other way round.
    pub fn stale_rows(&self, stale: &MemoryRanges) -> Option<StaleRows<'_>> {
        let mut found: Option<StaleRows<'_>> = None;
        for (read, link) in &self.reads {
            let hull = stale.hull(read);
            if hull.is_empty() {
                continue;
            }
            let (from, to) = match link {
                None | Some(Link::Whole) => self.rows,
                Some(Link::Rows { buffer }) => {
                    let (from, to) = self.rows_holding((*buffer).into(), &hull);
                    (tile_down(from), tile_up(to))
                }
                Some(link @ Link::Mapped { .. }) => self.rows_mapped_to(link, read, &hull),
            };
            let from = from.max(self.rows.0);
            let to = to.min(self.rows.1);
            if to > from {
                let (first, last) = found.map_or((from, to), |found| (found.first.min(from), found.last.max(to)));
                found = Some(StaleRows { first, last, read });
            }
        }
        found
    }

    /// Rows of the target that take from `part` of a texture. An empty span if there are none.
    fn rows_mapped_to(&self, link: &Link, read: &MemoryRange, part: &MemoryRange) -> (u32, u32) {
        let Link::Mapped { scale, offset, row_bytes, rows, edge, .. } = *link else {
            return self.rows;
        };
        let (first_row, last_row) = self.rows;
        let height = rows as f32;
        let (texture_from, texture_to) = rows_holding(read.start, row_bytes, part);
        let (texture_from, texture_to) = (texture_from as f32, texture_to as f32);
        let mut span = (last_row, first_row);
        let mut take = |from: f32, to: f32| {
            let one_end = (from - offset) / scale;
            let other_end = (to - offset) / scale;
            let most = last_row as f32;
            let low = (one_end.min(other_end) + Solver::ROW_SLACK).clamp(0.0, most);
            let high = (one_end.max(other_end) - Solver::ROW_SLACK).clamp(0.0, most);
            if let Some((low, high)) = self.clip_to_tiles((low.floor() as u32, high.ceil() as u32)) {
                span = (span.0.min(low), span.1.max(high));
            }
        };
        if edge == Edge::Stops {
            const FAR_AWAY: f32 = 1e9;
            take(
                if texture_from <= 0.0 { -FAR_AWAY } else { texture_from },
                if texture_to >= height { FAR_AWAY } else { texture_to },
            );
        } else if !link.past_edge(first_row, last_row) {
            take(texture_from, texture_to);
        } else {
            let (low, high) = mapped_span(scale, offset, first_row, last_row);
            if low < -height || high > 2.0 * height {
                return self.rows;
            }
            let (below, above) = if edge == Edge::Mirrors {
                ((-texture_to, -texture_from), (2.0 * height - texture_to, 2.0 * height - texture_from))
            } else {
                ((texture_from - height, texture_to - height), (texture_from + height, texture_to + height))
            };
            take(texture_from, texture_to);
            if below.0 < -1.0 {
                take(below.0, below.1.min(-1.0));
            }
            if above.1 > height + 1.0 {
                take(above.0.max(height + 1.0), above.1);
            }
        }
        span
    }

    /// A copy or a transfer, or a draw over at least a screen that takes from a texture.
    pub fn is_copy(&self) -> bool {
        match self.kind {
            StepKind::Copy | StepKind::Transfer => true,
            StepKind::Draw => {
                let row_pixels = self.buffer_layout[0] & 0xFFFF;
                !self.writes[0].is_empty()
                    && self.rows.1.saturating_sub(self.rows.0) * row_pixels >= Solver::SCREEN_PIXELS
                    && self.reads.iter().any(|(_, link)| matches!(link, Some(Link::Whole | Link::Mapped { .. })))
            }
            StepKind::Fill | StepKind::GuestRead => false,
        }
    }

    /// Takes the depth and stencil values it replaces out of `ranges`.
    pub fn remove_replaced_depth(&self, ranges: &mut MemoryRanges) {
        if self.replaces_depth && self.replaces_stencil {
            // All of the buffer, as whatever it is read
            ranges.remove(&self.writes[1]);
            return;
        }
        if self.replaces_depth {
            ranges.remove_layout(&self.writes[1]);
        }
        if self.replaces_stencil {
            ranges.remove_layout(&self.writes[2]);
        }
    }
    /// Whether what it writes into one of its buffers is in `ranges`.
    pub(super) fn write_is_in(&self, buffer: usize, ranges: &MemoryRanges) -> bool {
        if buffer == 0 && self.lines.line != 0 {
            ranges.intersects_lines(&self.writes[0], &self.lines)
        } else {
            ranges.intersects(&self.writes[buffer])
        }
    }
    /// Takes the colour it replaces out of `ranges`, be it all of it or the lines of a copy.
    pub(super) fn remove_replaced_colour(&self, ranges: &mut MemoryRanges) {
        if self.replaces {
            ranges.remove(&self.writes[0]);
        } else {
            ranges.remove_lines(&self.writes[0], &self.lines);
        }
    }
    pub(super) fn add_reads(&self, ranges: &mut MemoryRanges) {
        for (read, _) in &self.reads {
            ranges.add(*read);
        }
    }
}

fn tile_down(row: u32) -> u32 {
    row - row % Solver::TILE_ROWS
}
fn tile_up(row: u32) -> u32 {
    row.next_multiple_of(Solver::TILE_ROWS)
}
fn rows_holding(start: PAddr, row_bytes: u32, part: &MemoryRange) -> (u32, u32) {
    let from = part.start.0.wrapping_sub(start.0) / row_bytes;
    let to = part.end.0.wrapping_sub(start.0).div_ceil(row_bytes);
    (from, to)
}

/// Rows of a step that come out stale, and the last of its reads that makes them so.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StaleRows<'a> {
    pub first: u32,
    pub last: u32,
    pub read: &'a MemoryRange,
}

/// A place that was on display, and the last frame in which it was.
pub type ShownPlace = (MemoryRange, u32);

/// What a look found of a key, all steps with it taken together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub key: u64,
    pub needed: bool,
    pub kept_for_later: bool,
}

/// What a look at two frames found.
#[derive(Clone, Copy, Debug)]
pub struct Look<'a> {
    pub from_cache: bool,
    pub outcomes: &'a [Outcome],
    /// One per step, those of the frame before first.
    pub needed: &'a [bool],
}

#[derive(Debug, Default)]
struct KeptLook {
    valid: bool,
    before_hash: u64,
    after_hash: u64,
    before: Vec<Step>,
    after: Vec<Step>,
    outcomes: Vec<Outcome>,
    needed: Vec<bool>,
}

pub const fn mix_hash(hash: u64, value: u64) -> u64 {
    let added = value.wrapping_add(0x9E37_79B9_7F4A_7C15).wrapping_add(hash << 12).wrapping_add(hash >> 4);
    let hash = (hash ^ added).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    hash ^ (hash >> 31)
}

/// Finds the steps of two frames whose results are never seen, as if the second frame came again and again.
///
/// It runs every frame on the decoder thread, so it keeps all of its buffers.
#[derive(Debug, Default)]
pub struct Solver {
    needed: Vec<bool>,
    in_image: Vec<bool>,
    for_later: Vec<bool>,
    outcomes: Vec<Outcome>,
    outcome_index: KeyMap<usize>,
    live: MemoryRanges,
    other: MemoryRanges,
    kept_looks: [KeptLook; Self::KEPT_LOOKS],
    kept_next: usize,
    looks_in_a_row: u32,
    looks_repeated: u32,
    looks_made: u32,
}
impl Solver {
    /// Rounds over the two frames before giving up.
    pub const MAX_ROUNDS: usize = 8;
    /// Rows are in memory eight at a time (tiles of 8x8).
    pub const TILE_ROWS: u32 = 8;
    /// The smaller screen: a draw over that many pixels may be a copy of an image.
    pub const SCREEN_PIXELS: u32 = 240 * 320;
    /// Rows by which texture coordinates may be off.
    pub const ROW_SLACK: f32 = 1.0 / 32.0;
    /// Looks kept, enough for games that take turns with two or three buffers.
    pub const KEPT_LOOKS: usize = 4;
    /// Frames with more steps are not kept.
    pub const MOST_KEPT_STEPS: usize = 1024;
    /// After this many looks in a row that were not found again, only one in `KEEP_STRIDE_AFTER` is kept.
    pub const KEEP_ALWAYS_UP_TO: u32 = 32;
    pub const KEEP_STRIDE_AFTER: u32 = 8;

    /// Quick check for the kept looks. Equal hashes do not mean equal steps.
    pub fn hash_steps(steps: &[Step]) -> u64 {
        steps.iter().fold(steps.len() as u64, |hash, step| {
            let hash = mix_hash(hash, step.key ^ u64::from(step.shown));
            mix_hash(hash, (u64::from(step.writes[0].start.0) << 32) | u64::from(step.writes[0].end.0))
        })
    }

    /// Looks at `current`, given that `previous` ran before it and that `shown` was on display lately. The
    /// hashes are those of [`Self::hash_steps`]. `None` if it did not settle: then nothing is known.
    ///
    /// `shown` is not compared for the kept looks: `Step::shown` stands for it.
    pub fn look(
        &mut self,
        previous: &[Step],
        previous_hash: u64,
        current: &[Step],
        current_hash: u64,
        shown: &[ShownPlace],
    ) -> Option<Look<'_>> {
        let known = self.kept_looks.iter().position(|kept| {
            kept.valid
                && kept.after_hash == current_hash
                && kept.before_hash == previous_hash
                && kept.before == previous
                && kept.after == current
        });
        if let Some(known) = known {
            self.looks_repeated += 1;
            self.looks_in_a_row = 0;
            let kept = &self.kept_looks[known];
            self.needed.clone_from(&kept.needed);
            return Some(Look { from_cache: true, outcomes: &kept.outcomes, needed: &self.needed });
        }

        self.looks_made += 1;
        self.looks_in_a_row = (self.looks_in_a_row + 1).min(1 << 20);
        let keep = previous.len() <= Self::MOST_KEPT_STEPS
            && current.len() <= Self::MOST_KEPT_STEPS
            && (self.looks_in_a_row <= Self::KEEP_ALWAYS_UP_TO
                || self.looks_in_a_row.is_multiple_of(Self::KEEP_STRIDE_AFTER));

        let frames = Frames { previous, current };
        if !frames.go_back(shown, false, &mut self.live, &mut self.other, &mut self.needed)
            || !frames.go_back(shown, true, &mut self.live, &mut self.other, &mut self.in_image)
        {
            return None;
        }
        frames.keep_for_later(&self.in_image, &mut self.live, &mut self.other, &mut self.needed, &mut self.for_later);
        self.gather_outcomes(&frames);

        if keep {
            let kept = &mut self.kept_looks[self.kept_next];
            self.kept_next = (self.kept_next + 1) % Self::KEPT_LOOKS;
            previous.clone_into(&mut kept.before);
            current.clone_into(&mut kept.after);
            kept.before_hash = previous_hash;
            kept.after_hash = current_hash;
            kept.needed.clone_from(&self.needed);
            kept.outcomes.clone_from(&self.outcomes);
            kept.valid = true;
        }
        Some(Look { from_cache: false, outcomes: &self.outcomes, needed: &self.needed })
    }

    fn gather_outcomes(&mut self, frames: &Frames<'_>) {
        self.outcomes.clear();
        self.outcome_index.clear();
        for index in 0..frames.len() {
            let key = frames.step(index).key;
            let at = *self.outcome_index.entry(key).or_insert(self.outcomes.len());
            if at == self.outcomes.len() {
                self.outcomes.push(Outcome { key, ..Default::default() });
            }
            self.outcomes[at].needed |= self.needed[index];
            self.outcomes[at].kept_for_later |= self.for_later[index];
        }
    }

    /// [`Self::look`] for one use: whether each step of `current` is needed.
    pub fn solve(&mut self, previous: &[Step], current: &[Step], shown: &[ShownPlace]) -> Option<Vec<bool>> {
        self.look(previous, Self::hash_steps(previous), current, Self::hash_steps(current), shown)
            .map(|look| look.needed[previous.len()..].to_vec())
    }

    /// Forgets the kept looks. The counts stay.
    pub fn reset(&mut self) {
        self.needed.clear();
        self.in_image.clear();
        self.for_later.clear();
        self.outcomes.clear();
        self.outcome_index.clear();
        for kept in &mut self.kept_looks {
            kept.valid = false;
        }
        self.kept_next = 0;
        self.looks_in_a_row = 0;
    }
    pub fn reset_stats(&mut self) {
        self.looks_repeated = 0;
        self.looks_made = 0;
    }
    pub fn looks_repeated(&self) -> u32 {
        self.looks_repeated
    }
    pub fn looks_made(&self) -> u32 {
        self.looks_made
    }
    /// `Look::needed` of the last look, for the log.
    pub fn last_needed(&self) -> &[bool] {
        &self.needed
    }
}

/// The steps of two frames as one list.
struct Frames<'a> {
    previous: &'a [Step],
    current: &'a [Step],
}
impl<'a> Frames<'a> {
    fn len(&self) -> usize {
        self.previous.len() + self.current.len()
    }
    fn step(&self, index: usize) -> &'a Step {
        self.previous.get(index).unwrap_or_else(|| &self.current[index - self.previous.len()])
    }

    /// Goes from the last step to the first with the memory that is read later, again and again until what is
    /// read at the start fits what is left at the end. With `images`, from every image instead of what is on
    /// display. False if it does not settle.
    fn go_back(
        &self,
        shown: &[ShownPlace],
        images: bool,
        live: &mut MemoryRanges,
        at_end: &mut MemoryRanges,
        found: &mut Vec<bool>,
    ) -> bool {
        found.clear();
        found.resize(self.len(), false);
        live.clear();
        for _ in 0..Solver::MAX_ROUNDS {
            at_end.clone_from(live);
            for index in (0..self.len()).rev() {
                let step = self.step(index);
                if step.follows_rows() {
                    let rows = if step.kind == StepKind::Transfer {
                        step.transfer_rows(live, shown, images)
                    } else {
                        step.needed_rows(live)
                    };
                    found[index] = rows.is_some();
                    if let Some((first, last)) = rows {
                        if step.replaces {
                            live.remove(&step.writes[0]);
                        }
                        step.remove_replaced_depth(live);
                        step.add_reads_for(first, last, live);
                    }
                    continue;
                }
                found[index] = (if images { step.is_image } else { step.shown })
                    || (0..3).any(|buffer| step.write_is_in(buffer, live));
                if found[index] {
                    step.remove_replaced_colour(live);
                    step.add_reads(live);
                }
            }
            if live == at_end {
                return true;
            }
        }
        false
    }

    /// Whether the memory of a fill is filled again before anything but fills comes.
    fn is_filled_again(&self, index: usize) -> bool {
        let filled = &self.step(index).writes[0];
        for after in 1..=self.current.len() {
            let next = index + after;
            // After the last frame another one like it comes
            let step = self.step(if next < self.len() { next } else { next - self.current.len() });
            if step.kind != StepKind::Fill {
                return false;
            }
            if step.writes[0].start <= filled.start && step.writes[0].end >= filled.end {
                return true;
            }
        }
        false
    }

    /// Work that nothing reads now and that goes into no image may be read by a later frame (a shadow map
    /// drawn every other frame): it is needed after all, and so is what it was made from.
    fn keep_for_later(
        &self,
        in_image: &[bool],
        unseen: &mut MemoryRanges,
        read_later: &mut MemoryRanges,
        needed: &mut [bool],
        for_later: &mut Vec<bool>,
    ) {
        for_later.clear();
        for_later.resize(self.len(), false);
        unseen.clear();
        // Twice, because the first steps read what the last ones left
        for _ in 0..2 {
            for index in 0..self.len() {
                let step = self.step(index);
                let is_unseen =
                    !needed[index] && (in_image[index] || step.reads.iter().any(|(read, _)| unseen.intersects(read)));
                for_later[index] = !needed[index] && !is_unseen;
                if is_unseen {
                    for write in &step.writes {
                        unseen.add(*write);
                    }
                    continue;
                }
                if step.renews {
                    unseen.remove(&step.writes[0]);
                }
                step.remove_replaced_depth(unseen);
            }
        }

        // Copies are kept only if something that is kept reads them.
        read_later.clear();
        for (index, for_later) in for_later.iter_mut().enumerate() {
            let step = self.step(index);
            if !*for_later || step.is_copy() {
                continue;
            }
            if step.kind == StepKind::Fill && self.is_filled_again(index) {
                *for_later = false;
                continue;
            }
            step.add_reads(read_later);
        }
        loop {
            let mut again = false;
            for index in 0..self.len() {
                let step = self.step(index);
                if for_later[index] && !needed[index] && step.is_copy() && read_later.intersects(&step.writes[0]) {
                    needed[index] = true;
                    again = true;
                    step.add_reads(read_later);
                }
            }
            if !again {
                break;
            }
        }
        for (index, (needed, for_later)) in needed.iter_mut().zip(for_later).enumerate() {
            if *for_later && self.step(index).is_copy() {
                *for_later = *needed;
            } else if *for_later {
                *needed = true;
            }
        }
    }
}

#[cfg(test)]
mod tests;
