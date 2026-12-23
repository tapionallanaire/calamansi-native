// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-liveness`: how many columns of a buffer draws reach, and which depth buffers are shared.

use super::memory_ranges::{MemoryLayout, MemoryRange};
use cal3ds_api::PAddr;

/// What decides how far a draw reaches. The same as for the draw before it: nothing new to note.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrawKey {
    pub colour: PAddr,
    pub depth: PAddr,
    pub size: u32,
    pub formats: u32,
    pub right: u32,
    pub frame: u32,
}

#[derive(Clone, Copy, Debug, Default)]
struct ColumnUse {
    buffer: MemoryRange,
    now: u32,
    before: u32,
    stretch: u32,
    whole_frame: u32,
    last_frame: u32,
}

/// How many columns of a colour or depth buffer draws really reach. Games draw a screen of 240 columns into a
/// buffer 256 wide; a draw over the columns in use replaces what the buffer held. Forgotten when anything but
/// a draw, or a surface with another layout, writes the memory.
#[derive(Debug, Default)]
pub struct ColumnUseTracker {
    uses: [ColumnUse; 12],
    last_draw: DrawKey,
}
impl ColumnUseTracker {
    /// Frames of one measurement, before `now` becomes `before`.
    pub const COLUMN_STRETCH: u32 = 64;

    /// Notes how far a draw reaches into its buffers. False if the draw is like the one right before it.
    pub fn note_draw(&mut self, draw: &DrawKey, colour_buffer: &MemoryRange, depth_buffer: &MemoryRange) -> bool {
        if *draw == self.last_draw {
            return false;
        }
        self.last_draw = *draw;
        for buffer in [colour_buffer, depth_buffer] {
            if !buffer.is_empty() {
                self.track_buffer(buffer, draw.right, draw.frame);
            }
        }
        true
    }

    /// A transfer, a fill or a surface with another layout wrote the range: all columns of what overlaps it
    /// count as in use, but for the buffer that starts at `except` with the layout of `range`.
    pub fn note_whole_write(&mut self, range: &MemoryRange, frame: u32, except: Option<PAddr>) {
        for known in &mut self.uses {
            let excepted = except == Some(known.buffer.start) && known.buffer.layout == range.layout;
            if known.buffer.overlaps(range) && !excepted {
                known.whole_frame = frame;
            }
        }
    }

    /// Whether a viewport spans all columns in use of the buffer at `addr`.
    pub fn viewport_spans_columns_in_use(
        &self,
        addr: PAddr,
        layout: MemoryLayout,
        viewport_left: i32,
        viewport_right: f32,
        frame: u32,
    ) -> bool {
        self.uses.iter().find(|known| known.buffer.start == addr && known.buffer.layout == layout).is_some_and(
            |known| {
                known.before != 0
                    && frame.wrapping_sub(known.whole_frame) > Self::COLUMN_STRETCH
                    && viewport_left <= 0
                    && viewport_right >= known.now.max(known.before) as f32
            },
        )
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    fn track_buffer(&mut self, buffer: &MemoryRange, right: u32, frame: u32) {
        let known = self
            .uses
            .iter()
            .position(|known| known.buffer.start == buffer.start && known.buffer.layout == buffer.layout);
        // The same memory as a surface with other rows or layout: its columns are not those of this one.
        self.note_whole_write(buffer, frame, known.map(|_| buffer.start));
        let stretch = frame / Self::COLUMN_STRETCH;
        let index = known.unwrap_or_else(|| {
            let oldest = (0..self.uses.len()).min_by_key(|&index| self.uses[index].last_frame).unwrap_or(0);
            self.uses[oldest] = ColumnUse { buffer: *buffer, stretch, whole_frame: frame, ..Default::default() };
            oldest
        });
        let known = &mut self.uses[index];
        if known.stretch != stretch {
            known.before = if known.stretch.wrapping_add(1) == stretch { known.now } else { 0 };
            known.now = 0;
            known.stretch = stretch;
        }
        known.buffer.end = known.buffer.end.max(buffer.end);
        known.now = known.now.max(right);
        known.last_frame = frame;
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct DepthUse {
    depth: PAddr,
    colour: PAddr,
    changed_frame: u32,
    shared: bool,
}

/// Whether a depth buffer goes with more than one colour buffer.
#[derive(Debug, Default)]
pub struct DepthUseTracker {
    uses: [DepthUse; 4],
    next: usize,
}
impl DepthUseTracker {
    /// Frames a depth buffer counts as shared after it last changed its colour buffer.
    pub const SHARED_FOR: u32 = 8;

    /// Notes that the two are used together and returns whether the depth buffer was shared lately.
    pub fn note_pairing(&mut self, depth: PAddr, colour: PAddr, frame: u32) -> bool {
        if depth.is_null() || colour.is_null() {
            return false;
        }
        let Some(known) = self.uses.iter_mut().find(|known| known.depth == depth) else {
            self.uses[self.next] = DepthUse { depth, colour, ..Default::default() };
            self.next = (self.next + 1) % self.uses.len();
            return false;
        };
        if known.colour != colour {
            known.colour = colour;
            known.changed_frame = frame;
            known.shared = true;
        }
        known.shared && frame.wrapping_sub(known.changed_frame) <= Self::SHARED_FOR
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::super::memory_ranges::{LayoutKind, make_layout};
    use super::*;

    const COLOUR: PAddr = PAddr(0x18000000);
    const DEPTH: PAddr = PAddr(0x18300000);
    const BYTES: u32 = 256 * 416 * 4;
    const COLOUR_LAYOUT: MemoryLayout = make_layout(LayoutKind::Colour, 256, 32);
    const DEPTH_LAYOUT: MemoryLayout = make_layout(LayoutKind::Depth, 256, 32);
    const STRETCH: u32 = ColumnUseTracker::COLUMN_STRETCH;

    #[test]
    fn columns_in_use_are_known_after_a_stretch_and_forgotten_on_a_whole_write() {
        let colour = MemoryRange::new(COLOUR, COLOUR.offset(BYTES), COLOUR_LAYOUT);
        let depth = MemoryRange::new(DEPTH, DEPTH.offset(BYTES), DEPTH_LAYOUT);
        let mut tracker = ColumnUseTracker::default();
        let mut draw =
            DrawKey { colour: COLOUR, depth: DEPTH, size: (256 << 16) | 416, formats: 3, right: 240, frame: 1 };
        assert!(tracker.note_draw(&draw, &colour, &depth));
        assert!(!tracker.note_draw(&draw, &colour, &depth));
        assert!(!tracker.viewport_spans_columns_in_use(DEPTH, DEPTH_LAYOUT, 0, 240.0, 1));

        let frame = STRETCH + 2;
        draw.frame = frame;
        assert!(tracker.note_draw(&draw, &colour, &depth));
        assert!(tracker.viewport_spans_columns_in_use(COLOUR, COLOUR_LAYOUT, 0, 240.0, frame));
        assert!(tracker.viewport_spans_columns_in_use(DEPTH, DEPTH_LAYOUT, 0, 240.0, frame));
        assert!(!tracker.viewport_spans_columns_in_use(DEPTH, DEPTH_LAYOUT, 0, 239.0, frame));
        assert!(!tracker.viewport_spans_columns_in_use(DEPTH, DEPTH_LAYOUT, 1, 240.0, frame));

        tracker.note_whole_write(&MemoryRange::new(DEPTH, DEPTH.offset(0x1000), 0), frame, None);
        assert!(!tracker.viewport_spans_columns_in_use(DEPTH, DEPTH_LAYOUT, 0, 240.0, frame));
        assert!(tracker.viewport_spans_columns_in_use(COLOUR, COLOUR_LAYOUT, 0, 240.0, frame));
    }

    #[test]
    fn another_layout_over_the_same_memory_and_a_pause_forget_the_columns() {
        let colour = MemoryRange::new(COLOUR, COLOUR.offset(BYTES), COLOUR_LAYOUT);
        let none = MemoryRange::default();
        let mut tracker = ColumnUseTracker::default();
        let mut draw = DrawKey { colour: COLOUR, right: 240, frame: 1, ..Default::default() };
        tracker.note_draw(&draw, &colour, &none);
        draw.frame = STRETCH + 2;
        tracker.note_draw(&draw, &colour, &none);
        assert!(tracker.viewport_spans_columns_in_use(COLOUR, COLOUR_LAYOUT, 0, 240.0, draw.frame));

        let narrow = MemoryRange { layout: make_layout(LayoutKind::Colour, 128, 32), ..colour };
        tracker.note_draw(&DrawKey { size: 1, ..draw }, &narrow, &none);
        assert!(!tracker.viewport_spans_columns_in_use(COLOUR, COLOUR_LAYOUT, 0, 240.0, draw.frame));

        // A whole stretch without a draw: nothing is known of the one before.
        draw.frame = 5 * STRETCH;
        tracker.note_draw(&draw, &colour, &none);
        assert!(!tracker.viewport_spans_columns_in_use(COLOUR, COLOUR_LAYOUT, 0, 256.0, draw.frame));
    }

    #[test]
    fn a_depth_buffer_with_two_colour_buffers_is_shared_for_a_while() {
        let [depth, left, right] = [0x18200000, 0x18000000, 0x18100000].map(PAddr);
        let mut depths = DepthUseTracker::default();
        assert!(!depths.note_pairing(depth, left, 10));
        assert!(!depths.note_pairing(depth, left, 11));
        assert!(depths.note_pairing(depth, right, 12));
        assert!(depths.note_pairing(depth, right, 12 + DepthUseTracker::SHARED_FOR));
        assert!(!depths.note_pairing(depth, right, 13 + DepthUseTracker::SHARED_FOR));
        assert!(!depths.note_pairing(PAddr(0), left, 12));
        // Four others push it out
        for other in 1..=4 {
            depths.note_pairing(PAddr(other), left, 20);
        }
        assert!(!depths.note_pairing(depth, left, 21));
    }
}
