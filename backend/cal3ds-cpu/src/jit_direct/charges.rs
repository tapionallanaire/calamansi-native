// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-direct-translator`: where the time of each block is paid.
//!
//! The time a block takes is taken off the count where it ends. What a block that comes after it takes can be taken
//! off with it, and that one has nothing left to take off: the sum along every way through the region is what it was.
//! All the blocks that can come after it then begin with the same already paid, whichever they are (those it does not
//! all belong to take off the rest, or put something back). Where the region is left instead it is put back on the way
//! out, and where other code comes in it is taken off on the way in.

use super::Config;
use super::program::{Program, Successor};
use crate::jit_asm::decode::Op;

/// More than this is not paid ahead.
const MOST: i64 = 1000;
/// How often a loop goes round, roughly.
const TURNS: u32 = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Amount {
    Unknown,
    UnderWay,
    Is(i64),
}

/// Blocks that come after the same block are a group: they are paid for together, all the same before them. A group
/// goes by the index of one of its members.
struct Groups<'a> {
    program: &'a Program,
    /// By group, in the order of the code.
    members: Vec<Vec<usize>>,
    /// The group that comes after each block.
    after: Vec<Option<usize>>,
    /// How often each block is run, roughly.
    weight: Vec<f32>,
    /// By group: what it costs to have anything paid before it. Where the program leaves the region instead it is
    /// given back.
    back: Vec<f32>,
    amount: Vec<Amount>,
}

impl Program {
    pub fn find_charges(&mut self, config: &Config) {
        for block in &mut self.blocks {
            block.charge = block.ticks as i32;
        }
        if !config.merge_time || !config.count_cycles {
            return;
        }
        let group_of = self.groups();
        let mut groups = Groups::new(self, &group_of);
        for group in &group_of {
            if groups.amount[*group] == Amount::Unknown {
                groups.choose(*group);
            }
        }
        let Groups { after, amount, .. } = groups;
        let paid = |group: usize| if let Amount::Is(amount) = amount[group] { amount } else { 0 };
        for (b, block) in self.blocks.iter_mut().enumerate() {
            let before = paid(group_of[b]);
            let after = after[b].map_or(0, paid);
            block.prepaid = before as u32;
            block.charge = (block.ticks as i64 - before + after) as i32;
            block.paid_after = after as u32;
        }
    }

    fn weights(&self) -> Vec<f32> {
        let mut frequency = vec![0f32; self.blocks.len()];
        let mut depth = vec![1u32; self.blocks.len()];
        for (b, block) in self.blocks.iter().enumerate() {
            for head in block.successors().filter_map(Successor::block).filter(|head| *head <= b) {
                for depth in &mut depth[head..=b] {
                    *depth = (*depth * TURNS).min(TURNS * TURNS * TURNS);
                }
            }
        }
        for (b, block) in self.blocks.iter().enumerate() {
            if block.entered_from_outside {
                // (After a call: as often as that)
                let after_call = self.block_right_before(b).is_some_and(|before| !self.falls_through(before));
                frequency[b] += if after_call { frequency[b - 1] } else { 1.0 };
            }
            let is_forward = |successor: &Successor| successor.block().is_none_or(|to| to > b);
            let forward = block.successors().filter(is_forward).count() as f32;
            for to in block.successors().filter(is_forward).filter_map(Successor::block) {
                frequency[to] += frequency[b] / forward;
            }
        }
        frequency.iter().zip(depth).map(|(frequency, depth)| frequency * depth as f32).collect()
    }

    /// The group of each block.
    fn groups(&self) -> Vec<usize> {
        let mut group: Vec<usize> = (0..self.blocks.len()).collect();
        let find = |group: &[usize], mut b: usize| {
            while group[b] != b {
                b = group[b];
            }
            b
        };
        for block in &self.blocks {
            let mut successors = block.successors().filter_map(Successor::block);
            if let (Some(first), Some(second)) = (successors.next(), successors.next()) {
                let second = find(&group, second);
                group[second] = find(&group, first);
            }
        }
        (0..group.len()).map(|b| find(&group, b)).collect()
    }
}

impl<'a> Groups<'a> {
    fn new(program: &'a Program, group_of: &[usize]) -> Self {
        let blocks = &program.blocks;
        let mut groups = Self {
            program,
            members: vec![Vec::new(); blocks.len()],
            after: vec![None; blocks.len()],
            weight: program.weights(),
            back: vec![0.0; blocks.len()],
            amount: vec![Amount::Unknown; blocks.len()],
        };
        for (b, group) in group_of.iter().enumerate() {
            groups.members[*group].push(b);
        }
        // (From the end on: sums of this kind depend on their order)
        for (b, block) in blocks.iter().enumerate().rev() {
            let Some(after) = block.successors().find_map(Successor::block).map(|to| group_of[to]) else {
                continue;
            };
            groups.after[b] = Some(after);
            let outside = block.successors().filter(|successor| successor.block().is_none()).count();
            groups.back[after] += outside as f32 * 0.5 * groups.weight[b];
            // A loop's conditional branch back pays it only once the time has been looked at (see the end of a block
            // in `emit`): two instructions more in every turn of the loop, the payment and a branch of its own back to
            // the loop's head; one, the payment behind the branch, where the branch is seldom taken
            let last = program.last_inst(block);
            if let (Op::B, true, Some(head)) =
                (last.op, last.is_conditional() && last.target.0 <= last.pc.0, block.first_successor().block())
            {
                let more = if program.leaves_loop(b, Some(head)) { 1.0 } else { 2.0 };
                groups.back[after] += more * groups.weight[b];
            }
        }
        groups
    }

    /// One member of a group has all of its time paid before it: the one that is come to most, of those where it is
    /// known what comes after. From the end of the code on.
    fn choose(&mut self, group: usize) {
        let mut chosen = 0;
        let mut best = 0.0;
        self.amount[group] = Amount::UnderWay;
        for n in 0..self.members[group].len() {
            let member = self.members[group][n];
            let mut whole = self.program.blocks[member].ticks as i64;
            if let Some(after) = self.after[member] {
                if self.amount[after] == Amount::Unknown {
                    self.choose(after);
                }
                match self.amount[after] {
                    Amount::Is(amount) => whole += amount,
                    // (Round a loop)
                    _ => continue,
                }
            }
            if whole > MOST {
                continue;
            }
            let gain = self.gain(group, member);
            if gain > best {
                (best, chosen) = (gain, whole);
            }
        }
        self.amount[group] = Amount::Is(chosen);
    }

    /// What it saves to have the time of this member paid before the group.
    fn gain(&self, group: usize, member: usize) -> f32 {
        let mut gain = -self.back[group];
        for other in self.members[group].iter().copied() {
            let outside = if !self.program.blocks[other].entered_from_outside {
                0.0
            } else if self.program.block_right_before(other).is_some() {
                self.weight[other - 1]
            } else {
                1.0
            };
            if other == member {
                gain += self.weight[other] - outside.min(self.weight[other]);
            } else {
                gain -= outside;
            }
        }
        gain
    }
}
