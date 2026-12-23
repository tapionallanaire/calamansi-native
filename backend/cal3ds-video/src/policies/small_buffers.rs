// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-policies`: small buffers whose texels a filter steps through, which look wrong at a higher scale.

use cal3ds_api::PAddr;
use cal3ds_pica::policies::BlurBuffer;

#[derive(Clone, Copy, Debug)]
struct Entry {
    buffer: BlurBuffer,
    /// Drawn to with a depth buffer, so it is a picture of its own and keeps the higher scale. Stays until the entry
    /// goes.
    with_depth: bool,
    seen: u64,
}

/// The buffers seen last. A buffer that no filter has used for some VBlanks does not count: its address may be in use for
/// something else.
#[derive(Clone, Debug, Default)]
struct SmallBuffers(Vec<Entry>);
impl SmallBuffers {
    const MAX: usize = 16;
    /// The cache remembers how a buffer was used for as long.
    const MEMORY_VBLANKS: u64 = 8;

    /// Whether the buffer is new.
    fn note(&mut self, buffer: BlurBuffer, frame: u64) -> bool {
        if let Some(known) = self.0.iter_mut().find(|entry| entry.buffer == buffer) {
            known.seen = frame;
            return false;
        }
        let entry = Entry { buffer, with_depth: false, seen: frame };
        if self.0.len() < Self::MAX {
            self.0.push(entry);
        } else if let Some(oldest) = self.0.iter_mut().min_by_key(|entry| entry.seen) {
            *oldest = entry;
        }
        true
    }
    fn position(&self, buffer: BlurBuffer, frame: u64) -> Option<usize> {
        self.0.iter().position(|entry| entry.buffer == buffer && frame.wrapping_sub(entry.seen) <= Self::MEMORY_VBLANKS)
    }
    fn is_tracked(&self, buffer: BlurBuffer, frame: u64) -> bool {
        self.position(buffer, frame).is_some_and(|index| !self.0[index].with_depth)
    }
    fn note_depth(&mut self, buffer: BlurBuffer, frame: u64) {
        if let Some(index) = self.position(buffer, frame) {
            self.0[index].with_depth = true;
        }
    }
}

/// Buffers of blurs that take several draws, which stay at native size. There a tap that is a texel off blurs, while at
/// a higher scale the taps would show as separate copies.
#[derive(Clone, Debug, Default)]
pub struct BlurTargets(SmallBuffers);
impl BlurTargets {
    /// `BlurTapDetector` found a tap. Whether source and target are new.
    pub fn note_pair(&mut self, source: BlurBuffer, target: BlurBuffer, frame: u64) -> (bool, bool) {
        if !source.is_small() || !target.is_small() {
            return (false, false);
        }
        (self.0.note(source, frame), self.0.note(target, frame))
    }
    /// Draws go to this buffer. Whether it is to be of native size.
    pub fn note_framebuffer(&mut self, buffer: BlurBuffer, using_depth: bool, frame: u64) -> bool {
        if using_depth {
            self.0.note_depth(buffer, frame);
        }
        self.0.is_tracked(buffer, frame)
    }
    pub fn is_native(&self, buffer: BlurBuffer, frame: u64) -> bool {
        self.0.is_tracked(buffer, frame)
    }
}

/// A texture copy into a tiled or linear buffer, as far as [`TexelSteppedBuffers`] has to know it.
#[derive(Clone, Copy, Debug)]
pub struct TiledCopy {
    pub target: BlurBuffer,
    pub target_is_tiled: bool,
    pub target_levels: u32,
    pub output_gap: u32,
    pub source_is_native: bool,
}

/// Buffers that a filter of one draw (`MultiUnitFilter`) reads through several texture units. What is copied into them
/// from a render target of a higher scale is averaged down to native size.
#[derive(Clone, Debug, Default)]
pub struct TexelSteppedBuffers(SmallBuffers);
impl TexelSteppedBuffers {
    /// Whether the buffer is new.
    pub fn note(&mut self, buffer: BlurBuffer, frame: u64) -> bool {
        buffer.addr != PAddr(0)
            && buffer.width != 0
            && buffer.height != 0
            && buffer.is_small()
            && self.0.note(buffer, frame)
    }
    /// The buffer is drawn to with a depth buffer.
    pub fn note_depth_use(&mut self, buffer: BlurBuffer, frame: u64) {
        self.0.note_depth(buffer, frame);
    }
    pub fn is_tracked(&self, buffer: BlurBuffer, frame: u64) -> bool {
        self.0.is_tracked(buffer, frame)
    }
    /// Whether the copy is to arrive in native size.
    pub fn averages(&self, copy: &TiledCopy, frame: u64) -> bool {
        !copy.source_is_native
            && copy.target_is_tiled
            && copy.target_levels == 1
            && copy.output_gap == 0
            && self.is_tracked(copy.target, frame)
    }
}
