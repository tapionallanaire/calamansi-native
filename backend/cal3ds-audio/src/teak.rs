// SPDX-License-Identifier: GPL-3.0-or-later
// Translated from Teakra, Copyright (c) 2018 Weiyi Wang, MIT licence.
//! Unit `audio-teakra-cpu`: TeakLite II processor interpreter (Teakra port, part 1).
//!
//! The core of the DSP: 40-bit accumulators, two multipliers, and address registers with modulo and
//! bit-reversed steps. Every instruction takes one cycle here. `teak/decoder.rs` has the instruction
//! table, `teak/interpreter.rs` what the instructions do, `teak/registers.rs` the register file.

mod decoder;
mod interpreter;
mod registers;
#[cfg(test)]
mod tests;

use crate::teak_bus::{TeakBus, TeakInterrupts};
use cal3ds_api::{State, StateError, StateReader, StateWriter};
use decoder::DecodeTable;
use interpreter::Core;
use registers::Registers;

const STATE_VERSION: u16 = 1;

/// Interrupts that were signalled and are not in the registers yet.
#[derive(Default)]
struct Pending {
    lines: u8,
    vectored: bool,
    /// Of the last vectored interrupt. It stays: the register file only has a pending bit.
    address: u32,
    switches_context: bool,
}

impl Pending {
    fn poll(&mut self, bus: &mut impl TeakBus) {
        let TeakInterrupts { lines, vectored } = bus.take_interrupts();
        self.lines |= lines;
        if let Some((address, switches_context)) = vectored {
            self.vectored = true;
            self.address = address;
            self.switches_context = switches_context;
        }
    }
}

pub struct Teak {
    registers: Registers,
    pending: Pending,
    faults: u32,
    table: &'static DecodeTable,
}

impl Default for Teak {
    fn default() -> Self {
        Self::new()
    }
}

impl Teak {
    pub fn new() -> Self {
        Self { registers: Registers::default(), pending: Pending::default(), faults: 0, table: decoder::decode_table() }
    }

    /// Resets the registers. As in the C++, an interrupt that was signalled before still arrives.
    pub fn reset(&mut self) {
        self.registers = Registers::default();
        self.faults = 0;
    }

    pub fn run(&mut self, bus: &mut impl TeakBus, cycles: u32) {
        let pending = &mut self.pending;
        let mut core = Core { r: &mut self.registers, bus, idle: false, faults: &mut self.faults };
        let cycles = cycles as u64;
        let mut cycle = 0;
        while cycle < cycles {
            if core.idle {
                cycle += core.bus.skip(cycles - cycle - 1);
                // One more tick, so that a peripheral can raise its interrupt.
                if cycle < cycles - 1 {
                    cycle += 1;
                    core.bus.tick();
                }
            }

            pending.poll(core.bus);
            if pending.lines != 0 {
                for (i, ip) in core.r.ip.iter_mut().enumerate() {
                    *ip |= (pending.lines >> i) as u16 & 1;
                }
                pending.lines = 0;
            }
            if std::mem::take(&mut pending.vectored) {
                core.r.ipv = 1;
            }

            let op = core.fetch();
            let entry = self.table[op as usize];
            let expansion = if entry.has_expansion() { core.fetch() } else { 0 };

            if core.r.rep != 0 {
                if core.r.repc == 0 {
                    core.r.rep = 0;
                } else {
                    core.r.repc -= 1;
                    core.r.pc = core.r.pc.wrapping_sub(1);
                }
            }
            if core.r.lp != 0 {
                let pc = core.r.pc;
                let block = core.r.innermost();
                if block.end + 1 == pc {
                    if block.lc == 0 {
                        core.r.bcn -= 1;
                        core.r.lp = (core.r.bcn != 0) as u16;
                    } else {
                        block.lc -= 1;
                        core.r.pc = block.start;
                    }
                }
            }

            core.execute(entry, op, expansion);

            // Teakra: not sure if the loop of one instruction can be interrupted, and how. So it cannot.
            if core.r.ie != 0 && core.r.rep == 0 {
                Self::interrupt(&mut core, pending);
            }
            core.bus.tick();
            cycle += 1;
        }
    }

    /// Enters the handler of the first pending interrupt that is enabled.
    fn interrupt<B: TeakBus>(core: &mut Core<'_, B>, pending: &mut Pending) {
        let r = &mut *core.r;
        let line = (0..3).find(|&i| r.modes.im[i] != 0 && r.ip[i] != 0);
        let (address, switches_context) = if let Some(i) = line {
            r.ip[i] = 0;
            (6 + i as u32 * 8, r.ic[i] != 0)
        } else if r.modes.imv != 0 && r.ipv != 0 {
            r.ipv = 0;
            // The address is the one of the latest signal, which can come from the instruction that just
            // ran. That signal stays pending.
            pending.poll(core.bus);
            (pending.address, pending.switches_context)
        } else {
            return;
        };
        core.r.ie = 0;
        core.push_pc();
        core.r.pc = address;
        core.idle = false;
        if switches_context {
            core.context_store();
        }
    }

    pub fn pc(&self) -> u32 {
        self.registers.pc
    }
}

impl State for Teak {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"TEAK", STATE_VERSION, |w| {
            w.pod(&self.registers);
            w.pod(&self.pending.lines);
            w.flag(self.pending.vectored);
            w.pod(&self.pending.address);
            w.flag(self.pending.switches_context);
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"TEAK", |r, version| {
            if version != STATE_VERSION {
                return Err(StateError::Version { found: version, want: STATE_VERSION });
            }
            let registers: Registers = r.pod()?;
            if !registers.is_valid() {
                return Err(StateError::Invalid("Teak registers out of range"));
            }
            let pending =
                Pending { lines: r.pod()?, vectored: r.flag()?, address: r.pod()?, switches_context: r.flag()? };
            self.registers = registers;
            self.pending = pending;
            self.faults = 0;
            Ok(())
        })
    }
}
