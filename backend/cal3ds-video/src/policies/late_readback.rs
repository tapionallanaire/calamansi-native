// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-policies`: small surfaces that the CPU reads again and again.

use cal3ds_api::PAddr;

/// When the CPU gets what it reads of a surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadTiming {
    /// It waits for the GPU.
    Waits,
    /// It gets it a frame late from here on. Told once, for the log.
    BecomesLate,
    Late,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    addr: PAddr,
    size: u32,
    /// 0 before the first read.
    last_read: u64,
    streak: u32,
    late: bool,
}

/// Small colour and depth surfaces that the CPU reads each frame: their readback comes one frame late instead of making
/// the CPU wait for the GPU.
#[derive(Clone, Debug, Default)]
pub struct LateReadback(Vec<Entry>);
impl LateReadback {
    /// No more surfaces than this are followed. The rest waits, and nothing is ever forgotten.
    pub const MAX_ENTRIES: usize = 16;

    pub const fn is_eligible(width: u32, height: u32, levels: u32) -> bool {
        const MAX_PIXELS: u64 = 256;
        levels == 1 && width as u64 * height as u64 <= MAX_PIXELS
    }

    pub fn note_read(&mut self, addr: PAddr, size: u32, frame: u64) -> ReadTiming {
        /// Frames with a read, one after the other.
        const STREAK: u32 = 8;
        /// Frames from one read to the next that still count as one after the other.
        const MAX_GAP: u64 = 4;

        let index = match self.0.iter().position(|entry| (entry.addr, entry.size) == (addr, size)) {
            Some(index) => index,
            None if self.0.len() == Self::MAX_ENTRIES => return ReadTiming::Waits,
            None => {
                self.0.push(Entry { addr, size, last_read: 0, streak: 0, late: false });
                self.0.len() - 1
            }
        };
        let entry = &mut self.0[index];
        if frame != entry.last_read {
            let goes_on = entry.last_read != 0 && frame.wrapping_sub(entry.last_read) <= MAX_GAP;
            entry.streak = if goes_on { entry.streak.wrapping_add(1) } else { 1 };
            entry.last_read = frame;
        }
        if entry.streak < STREAK {
            ReadTiming::Waits
        } else if std::mem::replace(&mut entry.late, true) {
            ReadTiming::Late
        } else {
            ReadTiming::BecomesLate
        }
    }

    /// Slot, address and size of what is read late. The slot stays the same and is below [`Self::MAX_ENTRIES`]. A
    /// surface stays late even when the game stops reading it.
    pub fn late(&self) -> impl Iterator<Item = (usize, PAddr, u32)> {
        self.0.iter().enumerate().filter(|(_, entry)| entry.late).map(|(slot, entry)| (slot, entry.addr, entry.size))
    }
}
