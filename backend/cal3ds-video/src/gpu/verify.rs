// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-gpu`: the check of the rules that leave out a second eye's run (`GPU::TargetCheck`).

use super::borrow::borrowed;
use crate::work_rules::RuleVerify;
use cal3ds_api::PAddr;
use cal3ds_common::checked_guess;
use cal3ds_common::logging::Experiment;
use cal3ds_mem::GuestMemory;
use cal3ds_pica::facts::DrawPixelCopy;
use std::sync::Arc;

/// One check for this many times a rule could have one: the run is drawn twice then, and reading the images back waits
/// for the GPU.
const EVERY: u32 = 64;
/// As many bytes may differ in what is still taken for the same image. Two runs the rules take for the same may have
/// uniforms a millionth apart, which can move an edge by a pixel in a place or two. A guess: to be set by what the checks
/// show on a device.
const MOST_BYTES_OFF: usize = 64;
/// The largest stretch that is read back for a check. A top screen of four bytes a pixel is under half a megabyte.
const MOST_BYTES: u32 = 4 << 20;

/// What the GPU drew is written to the emulated memory as the console would hold it there, which is at the console's
/// resolution whatever the game is rendered at, and kept. What is there after the run was carried out is held against it
/// byte by byte.
pub(super) struct TargetCheck {
    memory: Arc<GuestMemory>,
    turn: u32,
    /// Where `kept` is from.
    kept_at: Option<PAddr>,
    kept: Vec<u8>,
    now: Vec<u8>,
    not_drawn: u64,
    made: u32,
    different_images: u32,
    not_comparable: u32,
    told: u32,
    measured: u32,
}

/// How far apart bytes are, of 255.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Distance {
    bytes: u64,
    sum: u64,
    over_8: u64,
    over_32: u64,
}
impl Distance {
    fn add(&mut self, a: u8, b: u8) {
        let off = a.abs_diff(b);
        self.bytes += 1;
        self.sum += u64::from(off);
        self.over_8 += u64::from(off > 8);
        self.over_32 += u64::from(off > 32);
    }
    fn average(&self) -> f64 {
        if self.bytes == 0 { 0.0 } else { self.sum as f64 / self.bytes as f64 }
    }
}
/// Of the colour, and of the alpha: byte 0 of every pixel of RGBA8. What lies between two rows of tiles is not of the
/// image.
fn distances(kept: &[u8], now: &[u8], copy: &DrawPixelCopy) -> [Distance; 2] {
    let mut distances = [Distance::default(); 2];
    let split = copy.row_bytes.is_multiple_of(4);
    let rows = kept.chunks(copy.stride_bytes as usize).zip(now.chunks(copy.stride_bytes as usize));
    for (kept, now) in rows.take(copy.rows as usize) {
        for (at, (&kept, &now)) in kept.iter().zip(now).take(copy.row_bytes as usize).enumerate() {
            distances[usize::from(split && at % 4 == 0)].add(kept, now);
        }
    }
    distances
}

impl TargetCheck {
    pub fn new(memory: Arc<GuestMemory>) -> Self {
        Self {
            memory,
            turn: 0,
            kept_at: None,
            kept: Vec::new(),
            now: Vec::new(),
            not_drawn: 0,
            made: 0,
            different_images: 0,
            not_comparable: 0,
            told: 0,
            measured: 0,
        }
    }
    fn read(memory: &GuestMemory, start: PAddr, end: PAddr, bytes: &mut Vec<u8>) -> bool {
        bytes.clear();
        if start.is_null() || end <= start || end.0 - start.0 > MOST_BYTES {
            return false;
        }
        let len = end.0 - start.0;
        if memory.phys_len_from(start) < len || borrowed(|gpu| gpu.write_back_for_check(start, len)).is_none() {
            return false;
        }
        bytes.resize(len as usize, 0);
        memory.phys(start, len).is_some_and(|slice| slice.copy_to(0, bytes))
    }
    /// Reads what is there now, if it can be held against what was kept. A draw that was held back for want of its
    /// pipeline is not in the image: nothing can be told from it.
    fn compare(&mut self, start: PAddr, len: u32) -> bool {
        let comparable = self.kept_at.take() == Some(start)
            && len as usize == self.kept.len()
            && borrowed(|gpu| gpu.draws_not_drawn()) == Some(self.not_drawn)
            && Self::read(&self.memory, start, start.offset(len), &mut self.now);
        self.not_comparable += u32::from(!comparable);
        comparable
    }
}

impl RuleVerify for TargetCheck {
    fn due(&mut self) -> bool {
        if !Experiment::VerifyListRepeat.on() {
            return false;
        }
        let due = self.turn.is_multiple_of(EVERY);
        self.turn = self.turn.wrapping_add(1);
        due
    }
    fn keep(&mut self, start: PAddr, end: PAddr) -> bool {
        self.kept_at = Self::read(&self.memory, start, end, &mut self.kept).then_some(start);
        self.not_drawn = borrowed(|gpu| gpu.draws_not_drawn()).unwrap_or(0);
        self.kept_at.is_some()
    }
    fn differs(&mut self, rule: &'static str, start: PAddr, end: PAddr) -> bool {
        if !self.compare(start, end.0.wrapping_sub(start.0)) {
            return false;
        }
        let pairs = || self.kept.iter().zip(&self.now).enumerate().filter(|(_, (kept, now))| kept != now);
        let differing = pairs().count();
        self.made += 1;
        let different = differing > MOST_BYTES_OFF;
        if let (Some((first, (was, is))), Some((last, _))) = (pairs().next(), pairs().next_back()) {
            self.different_images += u32::from(different);
            if self.told < 16 || self.told.is_multiple_of(64) {
                let mut distance = Distance::default();
                self.kept.iter().zip(&self.now).for_each(|(&kept, &now)| distance.add(kept, now));
                log::warn!(
                    target: "HW.GPU",
                    "Check of the rule '{rule}': the image at {:08X}, drawn after all, has {differing} of {} bytes other \
                     than the one the rule took it to repeat ({} off by >8, {} by >32, {:.2} avg, bytes \
                     {first:X}..{last:X}, first {was:02X}->{is:02X}){}",
                    start.0, self.now.len(), distance.over_8, distance.over_32, distance.average(),
                    if different { "" } else { " (taken for the same image)" }
                );
            }
            self.told += 1;
        }
        if self.made == 16 || self.made.is_multiple_of(256) {
            log::info!(
                target: "HW.GPU",
                "Checks of the rules that leave a repeated run out: {} made, {} found another image, {} could not be \
                 compared",
                self.made, self.different_images, self.not_comparable
            );
        }
        checked_guess!(
            !different,
            "the rule '{rule}' took a run for a repetition that made another image: {differing} of {} bytes at {:08X}",
            self.now.len(),
            start.0
        );
        different
    }
    fn apart(&mut self, rule: &'static str, copy: &DrawPixelCopy) {
        let span = if copy.rows == 0 { 0 } else { (copy.rows - 1) * copy.stride_bytes + copy.row_bytes };
        if span == 0 {
            self.kept_at = None;
        }
        if !self.compare(copy.source, span) {
            return;
        }
        self.measured += 1;
        if self.measured > 16 && !self.measured.is_multiple_of(64) {
            return;
        }
        let what = format_args!(
            "Check of the rule '{rule}': the image at {:08X} with the scene drawn twice and blended, against its first \
             pass alone",
            copy.source.0
        )
        .to_string();
        let [colour, alpha] = distances(&self.kept, &self.now, copy);
        let say = |distance: Distance| {
            let average = distance.average();
            format!("({} bytes) {} >8, {} >32, {average:.2} avg", distance.bytes, distance.over_8, distance.over_32)
        };
        if alpha.bytes != 0 {
            log::info!(target: "HW.GPU", "{what}: RGB {}; alpha {}", say(colour), say(alpha));
        } else {
            log::info!(target: "HW.GPU", "{what}: {}", say(colour));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::borrow::lend;
    use super::*;
    use cal3ds_api::regions::VRAM_PADDR;
    use cal3ds_pica::rasterizer::NullRasterizer;

    const AT: PAddr = PAddr(VRAM_PADDR + 0x1000);

    #[test]
    fn a_few_bytes_off_are_the_same_image() {
        let memory = GuestMemory::new(false).unwrap();
        let mut check = TargetCheck::new(memory.clone());
        assert!(!check.keep(AT, AT.offset(0x100)), "nobody lent a rasterizer");
        lend(&mut NullRasterizer, |_| {
            let end = AT.offset(0x1000);
            for (bytes_off, different) in [(0, false), (64, false), (65, true)] {
                assert!(memory.write_phys(AT, &[7; 0x1000]) && check.keep(AT, end));
                memory.write_phys(AT.offset(0x20), &vec![9; bytes_off]);
                assert_eq!(check.differs("test", AT, end), different, "{bytes_off}");
                // What was kept is used up.
                assert!(!check.differs("test", AT, end));
            }
            assert_eq!((check.made, check.different_images, check.not_comparable), (3, 1, 3));
            assert!(check.keep(AT, end) && !check.differs("test", AT, end.offset(16)), "another range");
            assert!(!check.keep(AT, AT) && !check.keep(PAddr(0), end));
            assert!(!check.keep(AT, AT.offset(MOST_BYTES + 1)) && !check.keep(PAddr(0x4000_0000), PAddr(0x4000_0010)));
        });
    }

    #[test]
    fn gaps_are_left_out_and_alpha_is_apart() {
        let copy = DrawPixelCopy { source: AT, dest: AT, row_bytes: 4, stride_bytes: 8, rows: 2 };
        let kept = [0; 12];
        let now = [40, 9, 0, 0, 255, 255, 255, 255, 8, 0, 33, 0];
        let [colour, alpha] = distances(&kept, &now, &copy);
        assert_eq!(colour, Distance { bytes: 6, sum: 42, over_8: 2, over_32: 1 });
        assert_eq!(alpha, Distance { bytes: 2, sum: 48, over_8: 1, over_32: 1 });
    }
}
