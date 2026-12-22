// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-core`: walks command lists and writes registers.

use super::{ListContext, PicaState, Position, Processor};
use crate::list_repeat::ListRepeat;
use crate::regs::{RegsInternal, UseGs, base, id, shader_id};
use cal3ds_api::PAddr;
use cal3ds_common::logging::Experiment;
use cal3ds_mem::{GpuUse, GuestMemory, GuestSlice};

/// The second word of a command: which register the first goes to, and what follows.
#[derive(Clone, Copy)]
pub(crate) struct CommandHeader(pub u32);
impl CommandHeader {
    #[inline]
    pub fn id(self) -> u32 {
        self.0 & 0xFFFF
    }
    /// Bit per byte of the register that is written.
    #[inline]
    pub fn mask(self) -> u32 {
        self.0 >> 16 & 0xF
    }
    /// Words that follow.
    #[inline]
    pub fn extra(self) -> u32 {
        self.0 >> 20 & 0xFF
    }
    /// They go to the registers behind this one, not to it again.
    #[inline]
    pub fn sequential(self) -> bool {
        self.0 >> 31 != 0
    }
}
/// A byte of ones for each of the four bits.
#[inline]
pub(crate) const fn expand_mask(mask: u32) -> u32 {
    const BYTES: [u32; 16] = {
        let mut table = [0; 16];
        let mut i = 0;
        while i < 16 {
            table[i] = (i as u32 & 1 | (i as u32 & 2) << 7 | (i as u32 & 4) << 14 | (i as u32 & 8) << 21) * 0xFF;
            i += 1;
        }
        table
    };
    BYTES[(mask & 0xF) as usize]
}
/// Whether an interrupt is raised: any byte of the two is the same. Not fully accurate, but close enough (GBATEK, "3DS
/// GPU Internal Registers - Finalize Interrupt").
pub(crate) fn irq_matches(request: u32, compare: u32) -> bool {
    (request ^ compare).to_le_bytes().contains(&0)
}

/// Words of the list that is run. Behind what can be read they are 0.
#[derive(Clone, Copy)]
pub(super) enum ListWords<'a> {
    Copy(&'a [u8]),
    Live(GuestSlice<'a>),
    /// A list as the guard has it, which may be a copy from hand-over, and the memory from there on for what a command
    /// reads behind the end of the list.
    Guarded(GuestSlice<'a>, GuestSlice<'a>),
}
impl<'a> ListWords<'a> {
    /// The list at `addr` and all that follows it there.
    pub fn in_memory(memory: &'a GuestMemory, addr: PAddr) -> Self {
        let live = match memory.phys_len_from(addr) {
            0 => None,
            len => memory.phys(addr, len),
        };
        live.map_or(Self::Copy(&[]), Self::Live)
    }
    #[inline]
    pub fn word(&self, index: u32) -> u32 {
        let at = index as usize * 4;
        match self {
            Self::Copy(bytes) => bytes.get(at..at + 4).map_or(0, |word| u32::from_le_bytes(word.try_into().unwrap())),
            Self::Live(slice) => slice.read(at).unwrap_or(0),
            Self::Guarded(list, memory) => list.read(at).or_else(|| memory.read(at)).unwrap_or(0),
        }
    }
}

impl Position {
    pub fn site(self) -> u64 {
        u64::from(self.addr.0) << 32 | u64::from(self.index)
    }
}

const END: u32 = RegsInternal::COUNT as u32;
const fn within(register: u32, first: u32, count: u32) -> bool {
    first <= register && register < first + count
}
/// Whether something happens at a write to the register, even one that does not change it.
const fn is_special(register: u32) -> bool {
    use shader_id::*;
    match register {
        id::IRQ_REQUEST
        | id::TRIANGLE_TOPOLOGY
        | id::RESTART_PRIMITIVE
        | id::DEFAULT_ATTRIBUTE_INDEX
        | id::TRIGGER_DRAW
        | id::TRIGGER_DRAW_INDEXED => true,
        base::GS..END => {
            let vertex = register >= base::VS;
            let own = register - if vertex { base::VS } else { base::GS };
            within(own, BOOL_UNIFORMS, 1)
                || within(own, INT_UNIFORMS, 4)
                || vertex && own == OUTPUT_MASK
                || within(own, UNIFORM_VALUE, 8)
                || within(own, PROGRAM_WORD, 8)
                || within(own, SWIZZLE_WORD, 8)
        }
        _ => {
            within(register, id::COMMAND_BUFFER_TRIGGER[0], 2)
                || within(register, id::DEFAULT_ATTRIBUTE_VALUE, 3)
                || within(register, id::LIGHTING_LUT_DATA, 8)
                || within(register, id::FOG_LUT_DATA, 8)
                || within(register, id::PROCTEX_LUT_DATA, 8)
        }
    }
}
/// For each register how many from it on are not special. 0 for one that is.
static PLAIN_FROM: [u16; RegsInternal::COUNT] = {
    let mut table = [0; RegsInternal::COUNT];
    let (mut run, mut at) = (0, RegsInternal::COUNT);
    while at != 0 {
        at -= 1;
        run = if is_special(at as u32) { 0 } else { run + 1 };
        table[at] = run;
    }
    table
};

/// A list that runs, and all it works on.
pub(super) struct Run<'r, 'a> {
    pub memory: &'r GuestMemory,
    pub state: &'r mut PicaState,
    pub processor: &'r mut Processor,
    pub cx: &'r mut ListContext<'a>,
    pub words: ListWords<'r>,
    pub stop: bool,
    /// If the list is followed so as to repeat it.
    pub repeat: Option<&'r mut ListRepeat>,
}

impl<'r, 'a: 'r> Run<'r, 'a> {
    #[inline]
    fn next(&mut self) -> u32 {
        let at = &mut self.processor.at.index;
        let word = self.words.word(*at);
        *at += 1;
        word
    }

    pub fn commands(&mut self) {
        while self.processor.at.index < self.processor.at.len && !self.stop {
            self.processor.at.index += self.processor.at.index % 2;
            let value = self.next();
            let header = CommandHeader(self.next());
            self.write(header.id(), value, header.mask());

            let count = header.extra() as usize;
            if count == 0 {
                continue;
            }
            // Read where the list is now: a command that jumped has them read from the beginning of the list jumped to.
            let mut extra = [0; 256];
            let extra = &mut extra[..count];
            extra.fill_with(|| self.next());
            if header.sequential() {
                self.write_sequence(header.id() + 1, extra, header.mask());
            } else {
                self.write_repeated(header.id(), extra, header.mask());
            }
        }
        self.flush_software_batch();
    }

    /// The draws that wait to be drawn together go first if they are drawn by this register.
    #[inline]
    fn before_change(&mut self, register: u32) {
        if self.processor.batch.open && register < base::PIPELINE {
            self.flush_software_batch();
        }
    }

    #[inline]
    fn write(&mut self, register: u32, value: u32, mask: u32) {
        let Some(&plain) = PLAIN_FROM.get(register as usize) else {
            log::debug!(target: "HW.GPU", "a list writes {value:08X} to register {register:#05X}, which does not exist");
            return;
        };
        self.processor.delay.add_commands(1);
        // TODO: how does the mask act on ports, such as those of uniforms?
        let mask = expand_mask(mask);
        let old = self.state.regs.internal.words()[register as usize];
        let new = old & !mask | value & mask;
        // Games set their materials anew before every draw, mostly to what they are. That is not a change.
        if plain != 0 && new == old {
            return;
        }
        self.before_change(register);
        self.state.regs.internal.words_mut()[register as usize] = new;
        if plain == 0 && !self.port(register, &[value]) {
            self.trigger(register, value);
        }
        self.state.dirty.set(register);
    }

    /// The same register again and again: programs, tables, uniforms.
    fn write_repeated(&mut self, register: u32, values: &[u32], mask: u32) {
        let Some(&plain) = PLAIN_FROM.get(register as usize) else {
            log::debug!(
                target: "HW.GPU",
                "a list writes {} words to register {register:#05X}, which does not exist",
                values.len()
            );
            return;
        };
        self.before_change(register);
        self.processor.delay.add_commands(values.len() as u32);
        let mask = expand_mask(mask);
        // The register keeps the last.
        let word = &mut self.state.regs.internal.words_mut()[register as usize];
        *word = *word & !mask | values[values.len() - 1] & mask;
        self.state.dirty.set(register);
        if plain == 0 && !self.port(register, values) {
            for &value in values {
                if self.stop {
                    break;
                }
                self.trigger(register, value);
            }
        }
    }

    /// One register after the other. Those between two special ones go at once.
    fn write_sequence(&mut self, first: u32, values: &[u32], mask: u32) {
        let mut register = first as usize;
        let room = RegsInternal::COUNT.saturating_sub(register);
        if values.len() > room {
            log::debug!(
                target: "HW.GPU",
                "a list writes registers {register:#05X} to {:#05X}, not all of which exist",
                register + values.len()
            );
        }
        let mut values = &values[..values.len().min(room)];
        let byte_mask = expand_mask(mask);
        while !values.is_empty() && !self.stop {
            let plain = values.len().min(PLAIN_FROM[register].into());
            let (run, rest) = values.split_at(plain);
            if !run.is_empty() {
                self.processor.delay.add_commands(plain as u32);
                let old = &self.state.regs.internal.words()[register..][..plain];
                if old.iter().zip(run).fold(0, |all, (old, new)| all | (old ^ new) & byte_mask) != 0 {
                    self.before_change(register as u32);
                    let words = &mut self.state.regs.internal.words_mut()[register..][..plain];
                    for (word, value) in words.iter_mut().zip(run) {
                        *word = *word & !byte_mask | value & byte_mask;
                    }
                    self.state.dirty.set_range(register as u32, plain as u32);
                }
                register += plain;
            }
            values = rest;
            if let Some((&value, rest)) = values.split_first() {
                self.write(register as u32, value, mask);
                register += 1;
                values = rest;
            }
        }
    }

    /// Registers that data goes through to elsewhere, any number of words at once. `false` for other registers.
    fn port(&mut self, register: u32, values: &[u32]) -> bool {
        let PicaState { regs, luts, .. } = &mut *self.state;
        let texturing = &mut regs.internal.texturing;
        let count = values.len() as u32;
        match register {
            _ if within(register, id::DEFAULT_ATTRIBUTE_VALUE, 3) => {
                values.iter().for_each(|&value| self.submit_immediate(value));
            }
            _ if within(register, id::LIGHTING_LUT_DATA, 8) => {
                let config = regs.internal.lighting.lut_config_mut();
                luts.write_lighting(config.lut_type().0, config.index(), values);
                config.set_index(config.index() + count);
            }
            _ if within(register, id::FOG_LUT_DATA, 8) => {
                let first = texturing.fog_lut_offset();
                luts.write_fog(first, values);
                texturing.set_fog_lut_offset(first + count);
            }
            _ if within(register, id::PROCTEX_LUT_DATA, 8) => {
                let config = texturing.proctex_lut_config_mut();
                luts.write_proctex(config.ref_table(), config.index(), values);
                config.set_index(config.index() + count);
            }
            base::VS.. => return self.shader_port(true, register - base::VS, values),
            base::GS.. => return self.shader_port(false, register - base::GS, values),
            _ => return false,
        }
        true
    }

    /// Whether what goes to the vertex shader goes to the unit that can run geometry shaders as well.
    fn shares_with_gs(&self) -> bool {
        let pipeline = &self.state.regs.internal.pipeline;
        !pipeline.gs_unit_exclusive_configuration() && pipeline.use_gs() == UseGs::NO
    }
    fn shader_port(&mut self, vertex: bool, register: u32, values: &[u32]) -> bool {
        let both = vertex && self.shares_with_gs();
        let at = self.processor.at;
        let PicaState { regs, vs, gs, .. } = &mut *self.state;
        let regs = if vertex { &mut regs.internal.vs } else { &mut regs.internal.gs };
        if within(register, shader_id::UNIFORM_VALUE, 8) {
            if !vertex {
                gs.write_floats(regs, values);
                return true;
            }
            // To find the game's code that writes them.
            crate::frame_state::line(|| {
                format!(
                    "  uniforms from c{} ({} words) set by the command at {:08X}",
                    regs.uniform_setup().index(),
                    values.len(),
                    at.addr.offset(at.index.wrapping_mul(4)).0
                )
            });
            if let Some((first, count)) = vs.write_floats(regs, values)
                && both
            {
                let written = first as usize..(first + count) as usize;
                gs.uniforms.f[written.clone()].copy_from_slice(&vs.uniforms.f[written]);
            }
            return true;
        }
        let swizzles = within(register, shader_id::SWIZZLE_WORD, 8);
        if !swizzles && !within(register, shader_id::PROGRAM_WORD, 8) {
            return false;
        }
        let port = if swizzles { regs.swizzle_patterns_mut() } else { regs.program_mut() };
        let first = port.offset() as usize;
        let room = if vertex && !swizzles { 512 } else { crate::shader::PROGRAM_WORDS };
        if first + values.len() > room {
            log::error!(
                target: "HW.GPU",
                "Invalid {} {} offset {first} count {}",
                if vertex { "VS" } else { "GS" },
                if swizzles { "swizzle pattern" } else { "program" },
                values.len()
            );
            return true;
        }
        let targets = [(vertex, vs), (!vertex || both, gs)];
        for (_, setup) in targets.into_iter().filter(|(wanted, _)| *wanted) {
            if swizzles { setup.write_swizzles(first, values) } else { setup.write_program(first, values) }
        }
        port.set_offset((first + values.len()) as u32);
        true
    }

    fn trigger(&mut self, register: u32, value: u32) {
        let regs = &self.state.regs.internal;
        match register {
            id::IRQ_REQUEST => {
                if irq_matches(regs.misc.irq_request(), regs.misc.irq_compare()) {
                    self.stop |= regs.misc.irq_autostop() != 0;
                    self.cx.interrupts.push(self.processor.delay.take());
                }
            }
            id::TRIANGLE_TOPOLOGY => self.processor.assembler.reconfigure(regs.pipeline.triangle_topology().0),
            id::RESTART_PRIMITIVE => self.processor.assembler.reset(),
            id::DEFAULT_ATTRIBUTE_INDEX => self.processor.immediate.reset(),
            id::TRIGGER_DRAW | id::TRIGGER_DRAW_INDEXED => self.draw_arrays(register == id::TRIGGER_DRAW_INDEXED),
            _ if within(register, id::COMMAND_BUFFER_TRIGGER[0], 2) => {
                self.jump((register - id::COMMAND_BUFFER_TRIGGER[0]) as usize);
            }
            base::GS.. => self.shader_uniform(register, value),
            _ => unreachable!("register {register:#X} is not special"),
        }
    }
    fn shader_uniform(&mut self, register: u32, value: u32) {
        let vertex = register >= base::VS;
        let both = vertex && self.shares_with_gs();
        let PicaState { regs, vs, gs, .. } = &mut *self.state;
        let regs = &mut regs.internal;
        let own = register - if vertex { base::VS } else { base::GS };
        if own == shader_id::OUTPUT_MASK {
            if both {
                regs.gs.set_output_mask(value);
            }
            return;
        }
        let config = if vertex { &regs.vs } else { &regs.gs };
        for (_, setup) in [(vertex, vs), (!vertex || both, gs)].into_iter().filter(|(wanted, _)| *wanted) {
            match own.checked_sub(shader_id::INT_UNIFORMS) {
                None => setup.write_bools(config.bool_uniforms()),
                Some(index) => setup.write_int(index, config.int_uniform(index as usize)),
            }
        }
    }

    fn jump(&mut self, channel: usize) {
        let buffer = self.state.regs.internal.pipeline.command_buffer();
        let (addr, mut size) = (buffer.physical_address(channel), buffer.size(channel));
        let list = if size == 0 { None } else { self.called_list(addr, size) };
        if list.is_none() {
            // Nothing to run. What the command that jumped has left of parameters is read from the beginning of the
            // list jumped to: zeroes here.
            size = 0;
        }
        self.words = list.unwrap_or(ListWords::Copy(&[]));
        self.processor.at = Position { addr, len: size / 4, index: 0 };
        if Experiment::MeasureCommandLists.on() {
            let words = (0..size / 4).map(|index| self.words.word(index)).collect();
            self.processor.measures.called_list(addr, words);
        }
    }
    fn called_list(&mut self, addr: PAddr, size: u32) -> Option<ListWords<'r>> {
        // As it was when the list that jumps to it was handed over, if it was taken along then: the game may have been
        // told since that all of this is done, and be writing its next lists to the same place.
        if let Some(copy) = self.taken_list(addr, size) {
            return Some(ListWords::Copy(copy));
        }
        let there = self.memory.phys_len_from(addr);
        if there >= size
            && let Some(list) = self.memory.gpu_read(addr, size, GpuUse::CalledList)
            && let Some(memory) = self.memory.phys(addr, there)
        {
            return Some(ListWords::Guarded(list, memory));
        }
        self.processor.told_nowhere += 1;
        if self.processor.told_nowhere <= 8 {
            log::error!(
                target: "HW.GPU",
                "A command list jumps to {:08X} ({size} bytes), which is not in the emulated memory: the list ends there",
                addr.0
            );
        }
        None
    }
    fn taken_list(&mut self, addr: PAddr, size: u32) -> Option<&'a [u8]> {
        let ListContext { list_copy, called, called_bytes, .. } = *self.cx;
        if list_copy.is_none() && called.is_empty() {
            // Nothing was handed over.
            return None;
        }
        let processor = &mut *self.processor;
        let at = |index: usize| {
            called
                .get(index)
                .filter(|it| it.addr == addr && it.len == size)
                .map(|it| &called_bytes[it.offset as usize..])
        };
        // They are in the order of the jumps. The one before once more is for a jump that is written several times over.
        let next = processor.called_next;
        let copy = match at(next) {
            Some(copy) => {
                processor.called_next += 1;
                Some(copy)
            }
            None => next.checked_sub(1).and_then(at),
        };
        let Some(copy) = copy else {
            let figures = &mut processor.called;
            *(if next >= called.len() { &mut figures.past_the_copies } else { &mut figures.another_list }) += 1;
            return None;
        };
        processor.called.from_copy += 1;
        if processor.run_ahead_suppressed {
            return Some(copy);
        }
        // For the log: whether the game has written to the list since it handed it over.
        let list = ListWords::Copy(copy);
        if self
            .memory
            .phys(addr, size)
            .is_some_and(|now| (0..size / 4).any(|i| ListWords::Live(now).word(i) != list.word(i)))
        {
            processor.called.rewritten += 1;
            processor.told_rewritten += 1;
            if processor.told_rewritten <= 6 {
                log::info!(
                    target: "HW.GPU",
                    "A list a command list jumps to ({:08X}, {size} bytes) was written to by the game between its \
                     hand-over and its decoding; decoded as it was at hand-over",
                    addr.0
                );
            }
        }
        Some(copy)
    }
}
