// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-core`: PicaCore: command processor, draws, GPU timing, list hand-over to a decoder thread, save state.
//!
//! Copies of command lists that the emulation thread makes before the decoder thread runs them.

use crate::core::{CommandHeader, expand_mask, irq_matches};
use crate::regs::{IndexFormat, PipelineRegs, RegsInternal, id};
use bytemuck::Zeroable;
use cal3ds_api::PAddr;
use cal3ds_mem::{GuestMemory, GuestSlice};

/// A list may be read this far past its end: a command can say it has more parameters than its list has room for, and
/// the console reads them from what follows.
pub const LIST_SLACK: u32 = 260 * 4;

/// More than any game's frame has (Kirby: Planet Robobot jumps some 3000 times a frame). A list that jumps to itself
/// would go on for ever.
const MOST_LISTS: usize = 32768;
const MOST_BYTES: usize = 16 << 20;
/// More buffers than a frame draws into. The rest are not told.
const MOST_TARGETS: usize = 32;

/// A called list in the common copy buffer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CalledList {
    pub addr: PAddr,
    pub len: u32,
    pub offset: u32,
}
/// Registers that decide which lists are called and what a draw reads, as the lists handed over so far leave them. The
/// decoder's own registers are behind these while it has work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListScanState {
    /// Interrupt request, compare and autostop; sizes and addresses of the two command buffers.
    pub regs: [u32; 7],
    /// The first registers of the pipeline: attributes, loaders, index array, draw triggers.
    pub vertex: [u32; 0x30],
    /// Draws followed so far, for whoever follows to take.
    pub draws_followed: u32,
    /// Depth format, colour format, depth address, colour address, dimensions.
    pub framebuffer: [u32; 5],
}
const REQUEST: usize = 0;
const COMPARE: usize = 1;
const AUTOSTOP: usize = 2;
const SIZE: usize = 3;
const ADDR: usize = 5;
const REGS: [u32; 7] = [
    id::IRQ_REQUEST,
    id::IRQ_COMPARE,
    id::IRQ_AUTOSTOP,
    id::COMMAND_BUFFER_SIZE[0],
    id::COMMAND_BUFFER_SIZE[1],
    id::COMMAND_BUFFER_ADDR[0],
    id::COMMAND_BUFFER_ADDR[1],
];
const FRAMEBUFFER: [u32; 5] = [
    id::DEPTH_FORMAT,
    id::COLOR_FORMAT,
    id::DEPTH_BUFFER_ADDRESS,
    id::COLOR_BUFFER_ADDRESS,
    id::COLOR_BUFFER_ADDRESS + 1,
];
const VERTEX: u32 = id::VERTEX_BASE_ADDRESS;
const VERTEX_LAST: u32 = VERTEX + 0x2F;
const _: () = assert!(id::TRIGGER_DRAW_INDEXED <= VERTEX_LAST && VERTEX_LAST < id::COMMAND_BUFFER_SIZE[0]);

impl ListScanState {
    /// Only right while no list is being decoded.
    pub fn of(regs: &RegsInternal) -> Self {
        let words = regs.words();
        Self {
            regs: REGS.map(|id| words[id as usize]),
            vertex: std::array::from_fn(|i| words[VERTEX as usize + i]),
            draws_followed: 0,
            framebuffer: FRAMEBUFFER.map(|id| words[id as usize]),
        }
    }
}
#[derive(Debug, Default)]
pub struct Taken {
    pub lists: Vec<CalledList>,
    pub bytes: Vec<u8>,
    /// Memory that the lists draw to.
    pub targets: Vec<(PAddr, u32)>,
}

/// What following a list has to do with a register.
#[derive(Clone, Copy)]
enum Followed {
    Reg(usize),
    /// A write starts the command buffer.
    Jump(usize),
    Vertex(usize),
    Framebuffer(usize),
}
fn followed(register: u32, follow_draws: bool) -> Option<Followed> {
    Some(match register {
        id::IRQ_REQUEST => Followed::Reg(REQUEST),
        id::IRQ_COMPARE => Followed::Reg(COMPARE),
        id::IRQ_AUTOSTOP => Followed::Reg(AUTOSTOP),
        0x238..=0x23B => Followed::Reg((register - 0x238) as usize + SIZE),
        0x23C..=0x23D => Followed::Jump((register - 0x23C) as usize),
        VERTEX..=VERTEX_LAST if follow_draws => Followed::Vertex((register - VERTEX) as usize),
        0x116..=0x11E => Followed::Framebuffer(FRAMEBUFFER.iter().position(|&id| id == register)?),
        _ => return None,
    })
}
const _: () = {
    assert!(REGS[SIZE] == 0x238 && REGS[ADDR] == 0x23A && id::COMMAND_BUFFER_TRIGGER[0] == 0x23C);
    assert!(FRAMEBUFFER[0] == 0x116 && FRAMEBUFFER[4] == 0x11E);
};

/// The list that is being followed.
#[derive(Clone, Copy)]
enum Place {
    /// The one that was handed over.
    First,
    /// One jumped to: the last of the copies.
    Copy { addr: PAddr, offset: usize, in_memory: u32, taken: u32 },
}

struct Walk<'a> {
    memory: &'a GuestMemory,
    list: &'a [u8],
    state: &'a mut ListScanState,
    out: &'a mut Taken,
    place: Place,
    /// Words of the list, and how many may be read.
    len: u32,
    readable: u32,
    index: u32,
    stop: bool,
    all: bool,
}

/// Follows a list on the emulation thread, and takes the lists it calls along: the game may be told that they are done,
/// and write to them, before the decoder gets there. `false` if not every called list could be copied.
///
/// `list` may be longer than `len`: what follows the list, as far as it may be read. With `follow_draws` the guard is
/// told what vertex and index data the draws read, so that the pages of it that the game keeps writing are copied for the
/// list.
pub fn take_called_lists(
    memory: &GuestMemory,
    list: &[u8],
    len: u32,
    state: &mut ListScanState,
    follow_draws: bool,
    out: &mut Taken,
) -> bool {
    let readable = (list.len() / 4) as u32;
    let place = Place::First;
    let mut walk = Walk { memory, list, state, out, place, len: len / 4, readable, index: 0, stop: false, all: true };
    walk.note_targets();
    walk.follow(follow_draws);
    // What the decoder reads behind the last list is in the buffer as well, also where the list ends with the memory
    // it is in and nothing could be taken of what follows.
    if !walk.out.bytes.is_empty() {
        walk.out.bytes.resize(walk.out.bytes.len() + LIST_SLACK as usize, 0);
    }
    walk.all
}

impl Walk<'_> {
    fn word(&self, place: Place, index: u32) -> u32 {
        let (bytes, start) = match place {
            Place::First => (self.list, 0),
            Place::Copy { offset, .. } => (&*self.out.bytes, offset),
        };
        let at = start + index as usize * 4;
        bytes.get(at..at + 4).map_or(0, |word| u32::from_le_bytes(word.try_into().unwrap()))
    }

    /// Walks as the command processor does, down to what that does with a command whose parameters reach beyond its
    /// list, so that the two come by the same jumps.
    fn follow(&mut self, follow_draws: bool) {
        while self.index < self.len && !self.stop {
            self.index += self.index % 2;
            if self.index + 1 >= self.readable {
                break;
            }
            let value = self.word(self.place, self.index);
            let header = CommandHeader(self.word(self.place, self.index + 1));
            self.index += 2;
            let own = followed(header.id(), follow_draws);
            if let Some(what) = own {
                self.write(what, header.id(), value, header.mask());
                if self.stop {
                    break;
                }
            }
            let count = header.extra();
            if count == 0 {
                continue;
            }
            // The parameters that follow, read where the list is now: after a jump that is the beginning of the list
            // jumped to.
            let (place, first) = (self.place, self.index);
            self.index += count;
            if self.index > self.readable {
                self.take_more(self.index);
            }
            let count = count.min(self.readable.saturating_sub(first));
            if count == 0 {
                continue;
            }
            if !header.sequential() {
                // The same register again and again: it keeps the last, and what writing it sets off comes to the same
                // however often.
                if let Some(what) = own {
                    self.write(what, header.id(), self.word(place, first + count - 1), header.mask());
                }
                continue;
            }
            // A jump among them moves the walk, and the rest are still the old list's.
            for i in 0..count {
                let register = header.id() + 1 + i;
                if let Some(what) = followed(register, follow_draws) {
                    self.write(what, register, self.word(place, first + i), header.mask());
                    if self.stop {
                        break;
                    }
                }
            }
        }
    }

    /// Adds what follows a called list in memory to its copy, because a command of it has parameters up to there.
    fn take_more(&mut self, words: u32) {
        let Place::Copy { addr, offset, in_memory, taken } = self.place else { return };
        let want = in_memory.min(words * 4 + 8);
        if want > taken {
            self.copy(addr.offset(taken), want - taken);
            self.place = Place::Copy { addr, offset, in_memory, taken: want };
            self.readable = want / 4;
        }
    }
    fn copy(&mut self, addr: PAddr, len: u32) {
        let start = self.out.bytes.len();
        self.out.bytes.resize(start + len as usize, 0);
        if let Some(from) = self.memory.phys(addr, len) {
            from.copy_to(0, &mut self.out.bytes[start..]);
        }
    }

    fn write(&mut self, what: Followed, register: u32, value: u32, mask: u32) {
        let mask = expand_mask(mask);
        let merge = |word: &mut u32| std::mem::replace(word, *word & !mask | value & mask) != *word;
        match what {
            Followed::Framebuffer(at) => {
                if merge(&mut self.state.framebuffer[at]) {
                    self.note_targets();
                }
            }
            Followed::Vertex(at) => {
                merge(&mut self.state.vertex[at]);
                if matches!(register, id::TRIGGER_DRAW | id::TRIGGER_DRAW_INDEXED) {
                    self.state.draws_followed = self.state.draws_followed.wrapping_add(1);
                    let guard = &self.memory.guard;
                    draw_reads(
                        self.memory,
                        &self.state.vertex,
                        register == id::TRIGGER_DRAW_INDEXED,
                        |addr, len| guard.is_volatile(addr, len),
                        |addr, len| guard.want_copy(addr, len),
                    );
                }
            }
            Followed::Reg(at) => {
                merge(&mut self.state.regs[at]);
                // The interrupt a list ends with: the decoder stops there.
                self.stop = at == REQUEST
                    && irq_matches(self.state.regs[REQUEST], self.state.regs[COMPARE])
                    && self.state.regs[AUTOSTOP] != 0;
            }
            Followed::Jump(channel) => self.jump(channel),
        }
    }

    fn jump(&mut self, channel: usize) {
        let addr = PAddr(self.state.regs[ADDR + channel] << 3 & 0x7FFF_FFFF);
        let len = (self.state.regs[SIZE + channel] & 0xF_FFFF) * 8;
        let in_memory = self.memory.phys_len_from(addr);
        if len == 0 || in_memory < len {
            // Nothing there to go on with: the decoder ends the list here as well.
            self.stop = true;
            return;
        }
        if self.out.lists.len() >= MOST_LISTS || self.out.bytes.len() + len as usize > MOST_BYTES {
            self.all = false;
            self.stop = true;
            return;
        }
        // The list and the two words after it, which the decoder reads where a list has an odd number of words. More of
        // what follows only once a command reaches there.
        let taken = in_memory.min(len + 8);
        let offset = self.out.bytes.len().next_multiple_of(8);
        self.out.bytes.resize(offset, 0);
        self.copy(addr, taken);
        self.out.lists.push(CalledList { addr, len, offset: offset as u32 });
        self.place = Place::Copy { addr, offset, in_memory, taken };
        (self.len, self.readable, self.index) = (len / 4, taken / 4, 0);
    }

    /// The buffers that draws write to as the registers name them now. Sizes that cannot be a buffer's are taken as no
    /// buffer: the registers may be on the way from one to another.
    fn note_targets(&mut self) {
        const COLOUR_BYTES: [u32; 8] = [4, 3, 2, 2, 2, 4, 4, 4];
        const DEPTH_BYTES: [u32; 4] = [2, 2, 3, 4];
        let [depth_format, colour_format, depth, colour, dimensions] = self.state.framebuffer;
        let (width, height) = (dimensions & 0x7FF, (dimensions >> 12 & 0x3FF) + 1);
        if !(1..=1024).contains(&width) {
            return;
        }
        let buffers = [
            (colour, COLOUR_BYTES[(colour_format >> 16 & 7) as usize]),
            (depth, DEPTH_BYTES[(depth_format & 3) as usize]),
        ];
        for (location, bytes) in buffers {
            let addr = PAddr(location << 3 & 0x7FFF_FFFF);
            let len = width * height * bytes;
            let targets = &mut self.out.targets;
            if !addr.is_null()
                && targets.len() < MOST_TARGETS
                && !targets.iter().any(|&(known, known_len)| known == addr && known_len >= len)
            {
                targets.push((addr, len));
            }
        }
    }
}

/// Calls `want` with the vertex and index data that a draw reads, or more: what the vertex loader and the rasterizers
/// read for it. `vertex` are the pipeline's first registers as the lists leave them.
fn draw_reads(
    memory: &GuestMemory,
    vertex: &[u32; 0x30],
    indexed: bool,
    is_volatile: impl Fn(PAddr, u32) -> bool,
    mut want: impl FnMut(PAddr, u32),
) {
    let mut pipeline = PipelineRegs::zeroed();
    pipeline.0[..vertex.len()].copy_from_slice(vertex);
    let count = pipeline.num_vertices();
    if count == 0 {
        return;
    }
    let attributes = pipeline.vertex_attributes();
    let base = attributes.physical_base_address();
    let loaders = || {
        let used = attributes.attribute_loaders().iter().filter(|it| it.component_count() != 0 && it.byte_count() != 0);
        used.map(|it| (base.offset(it.data_offset()), it.byte_count()))
    };
    let mut range = Some((pipeline.vertex_offset(), pipeline.vertex_offset().wrapping_add(count - 1)));
    if indexed {
        let (addr, len) = crate::accelerated::index_range(&pipeline);
        want(addr, len);
        // Which vertices it reads is in the indices. They are looked through only if a volatile page lies where the
        // vertices of some loader can be at all.
        if !loaders().any(|(start, stride)| is_volatile(start, 0x10000 * stride)) {
            return;
        }
        range = match memory.phys_len_from(addr) {
            // The decoder draws nothing then.
            0 => None,
            // Indices that run out of the memory they are in: any vertex.
            there if there < len => Some((0, 0xFFFF)),
            _ => memory.phys(addr, len).map(|indices| index_bounds(&indices, pipeline.index_array().format())),
        };
    }
    let Some((lowest, highest)) = range else { return };
    for (start, stride) in loaders() {
        let vertices = highest.wrapping_sub(lowest).wrapping_add(1);
        want(start.offset(lowest.wrapping_mul(stride)), vertices.wrapping_mul(stride));
    }
}
/// Lowest and highest index.
pub(crate) fn index_bounds(indices: &GuestSlice<'_>, format: IndexFormat) -> (u32, u32) {
    let mut bounds = (0xFFFF, 0);
    let mut chunk = [0u8; 1024];
    for at in (0..indices.len()).step_by(chunk.len()) {
        let part = &mut chunk[..(indices.len() - at).min(1024)];
        indices.copy_to(at, part);
        let mut note = |index: u32| bounds = (bounds.0.min(index), bounds.1.max(index));
        if format == IndexFormat::BYTE {
            part.iter().for_each(|&index| note(index.into()));
        } else {
            part.as_chunks().0.iter().for_each(|&index| note(u16::from_le_bytes(index).into()));
        }
    }
    bounds
}

#[cfg(test)]
mod tests;
