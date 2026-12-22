// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-scheduler`: measures what a draw that takes its data in place has to reckon with.

use cal3ds_api::PAddr;
use cal3ds_common::math::hash64;
use cal3ds_mem::GuestMemory;
use std::collections::HashMap;
use std::sync::Arc;

/// How many frames a line in the log is about.
const REPORT_FRAMES: u32 = 600;
/// More stretches of data than this are not remembered: a game that draws from ever new places would make the table
/// grow without end.
const MAX_REMEMBERED: usize = 1 << 20;

struct Use {
    addr: PAddr,
    len: u32,
    hash: u64,
    tick: u64,
    rewritten: bool,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Count {
    uses: u64,
    bytes: u64,
}
impl Count {
    fn add(&mut self, len: u32) {
        self.uses += 1;
        self.bytes += u64::from(len);
    }
}
#[derive(Default)]
struct Figures {
    frames: u32,
    draws: u64,
    all: Count,
    indices: Count,
    in_place: Count,
    /// As when last drawn with.
    unchanged: Count,
    /// Written anew since it was last drawn with.
    changed: Count,
    /// Not drawn with before.
    fresh: Count,
    /// Written anew before its commands were sent.
    rewritten_unsent: Count,
    /// Written anew after that, before the GPU was seen to be done.
    rewritten_pending: Count,
}

/// For measuring only (`Experiment::MeasureVertexData`). Hashes every stretch of data that a draw uses when the draw is
/// issued, again when its commands go to the GPU, and once more when the GPU is known to be done with them, and counts
///
/// - how much of the data is as it was when it was last drawn with (models, as a rule), written anew (what the game makes
///   every frame), or at a place not drawn from before;
/// - how much the game wrote anew before the commands were even sent: a draw in place is certain to get that wrong;
/// - how much it wrote anew before the GPU was seen to be done, looked at once a frame, so up to a frame after the GPU
///   really was: an upper bound of what a draw in place gets wrong.
///
/// The rasterizer calls it, and [`Self::on_submit`] comes from `Scheduler::before_submit`.
pub struct GuestDataWatch {
    memory: Arc<GuestMemory>,
    /// Of commands that have not been sent yet.
    recorded: Vec<Use>,
    /// Of commands the GPU is not known to be done with.
    sent: Vec<Use>,
    /// The hash of each stretch of data when it was last drawn with.
    last_hash: HashMap<(PAddr, u32), u64>,
    figures: Figures,
    copy: Vec<u8>,
}
impl GuestDataWatch {
    pub fn new(memory: Arc<GuestMemory>) -> Self {
        let (recorded, sent, copy) = Default::default();
        Self { memory, recorded, sent, last_hash: HashMap::new(), figures: Figures::default(), copy }
    }
    pub fn note_draw(&mut self) {
        self.figures.draws += 1;
    }
    /// A draw uses the range. `tick` is that of the commands being recorded.
    pub fn note_use(&mut self, addr: PAddr, len: u32, indices: bool, in_place: bool, tick: u64) {
        let Some(hash) = hash_of(&self.memory, &mut self.copy, addr, len).filter(|_| len != 0) else { return };
        self.figures.all.add(len);
        if indices {
            self.figures.indices.add(len);
        }
        if in_place {
            self.figures.in_place.add(len);
        }
        if self.last_hash.len() >= MAX_REMEMBERED && !self.last_hash.contains_key(&(addr, len)) {
            self.last_hash.clear();
        }
        let count = match self.last_hash.insert((addr, len), hash) {
            Some(last) if last == hash => &mut self.figures.unchanged,
            Some(_) => &mut self.figures.changed,
            None => &mut self.figures.fresh,
        };
        count.add(len);
        self.recorded.push(Use { addr, len, hash, tick, rewritten: false });
    }
    /// The commands recorded so far go to the GPU.
    pub fn on_submit(&mut self) {
        for one in &mut self.recorded {
            one.rewritten = hash_of(&self.memory, &mut self.copy, one.addr, one.len) != Some(one.hash);
            if one.rewritten {
                self.figures.rewritten_unsent.add(one.len);
            }
        }
        self.sent.append(&mut self.recorded);
    }
    /// `known` is how far the GPU is known to have come.
    pub fn end_frame(&mut self, known: u64) {
        let Self { memory, figures, copy, .. } = self;
        self.sent.retain(|one| {
            let done = one.tick <= known;
            if done && !one.rewritten && hash_of(memory, copy, one.addr, one.len) != Some(one.hash) {
                figures.rewritten_pending.add(one.len);
            }
            !done
        });
        figures.frames += 1;
        if figures.frames >= REPORT_FRAMES {
            std::mem::take(figures).report();
        }
    }
}
/// `None` if that is not memory.
fn hash_of(memory: &GuestMemory, copy: &mut Vec<u8>, addr: PAddr, len: u32) -> Option<u64> {
    // First: a length from a game's registers may be anything.
    let data = memory.phys(addr, len)?;
    copy.resize(len as usize, 0);
    data.copy_to(0, copy).then(|| hash64(copy))
}
impl Figures {
    fn report(self) {
        let per_frame = |count: u64| count as f64 / f64::from(self.frames);
        let kib = |count: Count| per_frame(count.bytes) / 1024.0;
        let share = |count: Count| 100.0 * count.bytes as f64 / self.all.bytes.max(1) as f64;
        log::info!(
            target: "Render.Vulkan",
            "Vertex data, {} frames: {:.0} draws a frame take {:.0} KiB in {:.0} pieces ({:.0} KiB of it indices), \
             {:.1}% in place. Of the bytes: as when last drawn with {:.1}%, written anew {:.1}%, not drawn with before \
             {:.1}%. Written anew before the commands were sent: {:.2}% ({:.1} pieces a frame); after that, before the \
             GPU was seen to be done: {:.2}% ({:.1} pieces a frame)",
            self.frames, per_frame(self.draws), kib(self.all), per_frame(self.all.uses), kib(self.indices),
            share(self.in_place), share(self.unchanged), share(self.changed), share(self.fresh),
            share(self.rewritten_unsent), per_frame(self.rewritten_unsent.uses), share(self.rewritten_pending),
            per_frame(self.rewritten_pending.uses)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::regions::FCRAM_PADDR;

    #[test]
    fn sorts_what_changes_and_when() {
        let memory = GuestMemory::new(false).unwrap();
        let mut watch = GuestDataWatch::new(memory.clone());
        let (model, sprite, late) = (PAddr(FCRAM_PADDR), PAddr(FCRAM_PADDR + 100), PAddr(FCRAM_PADDR + 200));
        for tick in 1..=2 {
            watch.note_draw();
            memory.write_phys(sprite, &[tick as u8 + 1; 10]);
            watch.note_use(model, 40, false, true, tick);
            watch.note_use(sprite, 10, true, false, tick);
            watch.note_use(late, 1, false, false, tick);
            watch.note_use(PAddr(FCRAM_PADDR), 0, false, false, tick);
            watch.note_use(PAddr(0x10), 8, false, false, tick);
            if tick == 2 {
                memory.write_phys(sprite, &[9]);
            }
            watch.on_submit();
            memory.write_phys(late, &[tick as u8]);
            watch.end_frame(tick - 1);
        }
        assert_eq!(watch.sent.len(), 3);
        watch.end_frame(2);
        let count = |uses, bytes| Count { uses, bytes };
        let figures = &watch.figures;
        assert!(watch.sent.is_empty() && figures.draws == 2 && figures.frames == 3);
        assert_eq!((figures.all, figures.indices, figures.in_place), (count(6, 102), count(2, 20), count(2, 80)));
        assert_eq!((figures.fresh, figures.unchanged, figures.changed), (count(3, 51), count(1, 40), count(2, 11)));
        assert_eq!(figures.rewritten_unsent, count(1, 10));
        // The sprite of tick 1 was written for tick 2 before anyone looked again.
        assert_eq!(figures.rewritten_pending, count(3, 12));
    }
}
