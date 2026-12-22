// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-core`: how alike the lists and draws of two frames are, for the hitch summary.

use crate::regs::{RegsInternal, base};
use cal3ds_api::PAddr;
use std::collections::HashMap;
use std::collections::hash_map::Entry;

/// Counted while `Experiment::MeasureCommandLists` is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListMeasures {
    /// Called lists, their words, and those that were the same when a list was last called at that address.
    pub lists: u32,
    pub words: u32,
    pub same_words: u32,
    /// Lists of which every word was.
    pub identical_lists: u32,

    /// Draws, by the place in the command lists they are made from.
    pub draws: u32,
    /// With every register as at the last draw from that place.
    pub same: u32,
    /// Of a place no draw came from before.
    pub fresh: u32,
    /// The others, by the registers that differ: rasterizer, texturing, framebuffer, lighting, geometry, geometry
    /// shader, vertex shader. A draw may count in several.
    pub differ: [u32; 7],
}

#[derive(Default)]
pub(super) struct Measuring {
    figures: ListMeasures,
    lists: HashMap<PAddr, Vec<u32>>,
    draws: HashMap<u64, Box<[u32; RegsInternal::COUNT]>>,
}
// A game that calls into ever new places is not to fill the memory with them.
const MOST_LISTS: usize = 4096;
const MOST_DRAWS: usize = 20000;

/// Registers that data only passes through on its way elsewhere (uniform values, shader code, tables, fixed attributes),
/// those that say where the command list is, and the two a draw is started with.
const PASSES_THROUGH: [(u32, u32); 14] = [
    (0x000, 0x03F), // interrupts and the end of a list
    (0x0AF, 0x0B7), // procedural texture tables
    (0x0E6, 0x0EF), // fog table
    (0x1C5, 0x1CF), // lighting tables
    (0x22E, 0x22F), // starts a draw
    (0x232, 0x235), // fixed attribute
    (0x238, 0x23D), // where the command list is
    (0x25F, 0x25F), // primitive restart
    (0x290, 0x298), // geometry shader: uniforms
    (0x29B, 0x2A3), // code
    (0x2A5, 0x2AD), // operand descriptors
    (0x2C0, 0x2C8), // vertex shader: uniforms
    (0x2CB, 0x2D3), // code
    (0x2D5, 0x2DD), // operand descriptors
];

impl Measuring {
    pub fn take(&mut self) -> ListMeasures {
        std::mem::take(&mut self.figures)
    }
    pub fn called_list(&mut self, addr: PAddr, words: Vec<u32>) {
        if words.is_empty() {
            return;
        }
        if self.lists.len() > MOST_LISTS {
            self.lists.clear();
        }
        let previous = self.lists.entry(addr).or_default();
        let same = words.iter().zip(&*previous).filter(|(new, old)| new == old).count();
        self.figures.lists += 1;
        self.figures.words += words.len() as u32;
        self.figures.same_words += same as u32;
        self.figures.identical_lists += u32::from(words.len() == previous.len() && same == words.len());
        *previous = words;
    }
    pub fn draw(&mut self, site: u64, now: &[u32; RegsInternal::COUNT]) {
        if self.draws.len() > MOST_DRAWS {
            self.draws.clear();
        }
        self.figures.draws += 1;
        let before = match self.draws.entry(site) {
            Entry::Vacant(entry) => {
                entry.insert(Box::new(*now));
                self.figures.fresh += 1;
                return;
            }
            Entry::Occupied(entry) => entry.into_mut(),
        };
        let mut differs = [false; 7];
        for (id, (new, old)) in (0..).zip(now.iter().zip(before.iter())) {
            if new != old && !PASSES_THROUGH.iter().any(|&(first, last)| (first..=last).contains(&id)) {
                // As far as blocks of 64 registers tell the two shaders apart.
                const STARTS: [u32; 6] =
                    [base::TEXTURING, base::FRAMEBUFFER, base::LIGHTING, base::PIPELINE, base::GS, 0x2C0];
                differs[STARTS.partition_point(|&start| start <= id)] = true;
            }
        }
        self.figures.same += u32::from(differs == [false; 7]);
        for (count, differs) in self.figures.differ.iter_mut().zip(differs) {
            *count += u32::from(differs);
        }
        **before = *now;
    }
}

#[test]
fn draws_and_lists_of_two_frames() {
    let mut measuring = Measuring::default();
    let mut regs = [0; RegsInternal::COUNT];
    measuring.draw(1, &regs);
    regs[0x2C1] = 1; // passes through
    measuring.draw(1, &regs);
    regs[0x101] = 1;
    regs[0x2BA] = 1;
    measuring.draw(1, &regs);
    measuring.called_list(PAddr(8), vec![1, 2]);
    measuring.called_list(PAddr(8), vec![1, 3]);
    measuring.called_list(PAddr(8), vec![1, 3]);
    measuring.called_list(PAddr(8), vec![1]);
    let expected = ListMeasures {
        lists: 4,
        words: 7,
        same_words: 4,
        identical_lists: 1,
        draws: 3,
        same: 1,
        fresh: 1,
        differ: [0, 0, 1, 0, 0, 1, 0],
    };
    assert_eq!(measuring.take(), expected);
    assert_eq!(measuring.take(), ListMeasures::default());
}
