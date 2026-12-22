// SPDX-License-Identifier: GPL-3.0-or-later
// Translated from Teakra (apbp, btdmp, core_timing, icu, memory_interface, mmio, teakra, timer),
// Copyright (c) 2018 Weiyi Wang, MIT licence.
//! Unit `audio-dsp-lle`: what the Teak core has around it: mailboxes to the ARM11 (APBP), timers, sound output (BTDMP),
//! interrupt controller, memory interface, and the registers of all of them.

use super::dma::{Ahbm, DATA_WORDS, Dma, DspRam};
use super::pipes::{Direction, PipeStatus, slot};
use crate::teak_bus::{TeakBus, TeakInterrupts};
use bytemuck::{Pod, Zeroable};
use cal3ds_api::dsp::{DspEvent, DspInterrupt, DspPipe};
use cal3ds_api::{StateError, StateReader, StateWriter};
use std::collections::VecDeque;
use std::ops::RangeInclusive;

const REGISTERS: u16 = 0x800;
/// Interrupt lines into the controller
mod irq {
    pub const TIMER_1: u16 = 1 << 0x9;
    pub const TIMER_0: u16 = 1 << 0xA;
    pub const BTDMP: u16 = 1 << 0xB;
    pub const APBP: u16 = 1 << 0xE;
    pub const DMA: u16 = 1 << 0xF;
}
/// Bit of the semaphore with which the firmware says that it wrote to a pipe.
const PIPE_SEMAPHORE: u16 = 0x8000;

/// One direction of the mailboxes between the two processors. The flags of the interrupts stay over a reset, as in the C++.
#[derive(Clone, Copy, Default, Pod, Zeroable)]
#[repr(C)]
pub struct Apbp {
    data: [u16; 3],
    ready: [u16; 3],
    interrupt_disabled: [u16; 3],
    semaphore: u16,
    semaphore_mask: u16,
    semaphore_signaled: u16,
}

impl Apbp {
    fn reset(&mut self) {
        *self = Self { interrupt_disabled: self.interrupt_disabled, ..Self::default() };
    }
    /// Whether that raises an interrupt.
    #[must_use]
    fn send(&mut self, channel: usize, value: u16) -> bool {
        self.data[channel] = value;
        self.ready[channel] = 1;
        self.interrupt_disabled[channel] == 0
    }
    fn recv(&mut self, channel: usize) -> u16 {
        self.ready[channel] = 0;
        self.data[channel]
    }
    pub fn is_ready(&self, channel: usize) -> bool {
        self.ready[channel] != 0
    }
    fn unmasked(&self) -> bool {
        self.semaphore & !self.semaphore_mask != 0
    }
    /// Whether that raises an interrupt.
    #[must_use]
    fn set_semaphore(&mut self, bits: u16) -> bool {
        self.semaphore |= bits;
        self.semaphore_signaled |= u16::from(self.unmasked());
        self.unmasked()
    }
    fn clear_semaphore(&mut self, bits: u16) {
        self.semaphore &= !bits;
        self.semaphore_signaled = self.unmasked().into();
    }
}

/// The interrupt controller. A reset leaves it alone, as in the C++.
#[derive(Clone, Copy, Default, Pod, Zeroable)]
#[repr(C)]
struct Icu {
    request: u16,
    /// For `int0` to `int2` and the vectored interrupt.
    enabled: [u16; 4],
    vector_low: [u16; 16],
    vector_high: [u16; 16],
    switches_context: [u16; 16],
}

impl Icu {
    fn trigger(&mut self, lines: u16, out: &mut TeakInterrupts) {
        self.request |= lines;
        for (i, enabled) in self.enabled[..3].iter().enumerate() {
            out.lines |= u8::from(enabled & lines != 0) << i;
        }
        // Of several, the last one stays.
        if let Some(i) = (lines & self.enabled[3]).checked_ilog2() {
            let i = i as usize;
            let vector = u32::from(self.vector_low[i]) | u32::from(self.vector_high[i]) << 16;
            out.vectored = Some((vector, self.switches_context[i] != 0));
        }
    }
}

/// `count_mode`; everything else counts once.
mod count {
    pub const AUTO_RESTART: u16 = 1;
    pub const FREE_RUNNING: u16 = 2;
    pub const EVENTS: u16 = 3;
}

#[derive(Clone, Copy, Default, Pod, Zeroable)]
#[repr(C)]
pub(super) struct Timer {
    pub counter: u32,
    pub start_low: u16,
    pub start_high: u16,
    /// What the registers show. It follows `counter` while `updates_registers` is set.
    pub counter_low: u16,
    pub counter_high: u16,
    pub updates_registers: u16,
    pub paused: u16,
    /// See [`count`].
    pub count_mode: u16,
    /// Only 0 is known. The C++ ends the program at others.
    pub scale: u16,
}

impl Timer {
    fn start(&self) -> u32 {
        u32::from(self.start_low) | u32::from(self.start_high) << 16
    }
    fn set(&mut self, counter: u32) {
        self.counter = counter;
        if self.updates_registers != 0 {
            self.counter_low = counter as u16;
            self.counter_high = (counter >> 16) as u16;
        }
    }
    pub fn restart(&mut self) {
        if self.count_mode != count::FREE_RUNNING {
            self.set(self.start());
        }
    }
    fn counts_cycles(&self) -> bool {
        self.paused == 0 && self.count_mode != count::EVENTS
    }
    /// Where it goes on from 0.
    fn after_zero(&self) -> Option<u32> {
        match self.count_mode {
            count::AUTO_RESTART => Some(self.start()),
            count::FREE_RUNNING => Some(u32::MAX),
            _ => None,
        }
    }
    /// Whether it got to 0.
    #[must_use]
    fn count_down(&mut self) -> bool {
        self.set(self.counter - 1);
        self.counter == 0
    }
    #[must_use]
    pub fn tick(&mut self) -> bool {
        if !self.counts_cycles() {
            return false;
        }
        if self.counter != 0 {
            return self.count_down();
        }
        if let Some(counter) = self.after_zero() {
            self.set(counter);
        }
        false
    }
    #[must_use]
    pub fn tick_event(&mut self) -> bool {
        self.paused == 0 && self.count_mode == count::EVENTS && self.counter != 0 && self.count_down()
    }
    /// Cycles for which it does nothing but count.
    pub fn max_skip(&self) -> u64 {
        if !self.counts_cycles() {
            u64::MAX
        } else if self.counter != 0 {
            u64::from(self.counter) - 1
        } else {
            self.after_zero().map_or(u64::MAX, u64::from)
        }
    }
    /// At most [`Self::max_skip`]. At 0 a skip of nothing leaves one more than the start, and the tick that always comes
    /// after a skip takes it off.
    pub fn skip(&mut self, cycles: u64) {
        if !self.counts_cycles() {
            return;
        }
        let from = if self.counter == 0 {
            let Some(counter) = self.after_zero() else { return };
            counter.wrapping_add(1)
        } else {
            self.counter
        };
        self.set(from.wrapping_sub(cycles as u32));
    }
}

/// Plays samples from a queue. The game's sound is on the first of two.
pub(super) struct Btdmp {
    pub clock_config: u16,
    /// Cycles per sample. How it follows from `clock_config` is not known; every game uses this one.
    pub period: u16,
    timer: u16,
    pub enabled: u16,
    queue: VecDeque<u16>,
}

impl Default for Btdmp {
    fn default() -> Self {
        Self { clock_config: 0, period: 4096, timer: 0, enabled: 0, queue: VecDeque::with_capacity(Self::QUEUE) }
    }
}

impl Btdmp {
    const QUEUE: usize = 16;

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
    pub fn is_full(&self) -> bool {
        self.queue.len() >= Self::QUEUE
    }
    pub fn send(&mut self, value: u16) {
        if self.is_full() {
            log::debug!("the DSP makes more sound than is played");
        } else {
            self.queue.push_back(value);
        }
    }
    fn play(&mut self) -> [i16; 2] {
        [(); 2].map(|()| self.queue.pop_front().unwrap_or(0) as i16)
    }
    /// Whether the queue ran out.
    #[must_use]
    pub fn tick(&mut self, out: impl FnOnce([i16; 2])) -> bool {
        if self.enabled == 0 {
            return false;
        }
        self.timer += 1;
        if self.timer < self.period {
            return false;
        }
        self.timer = 0;
        let had_some = !self.is_empty();
        out(self.play());
        had_some && self.is_empty()
    }
    /// Cycles until just before the queue runs out.
    pub fn max_skip(&self) -> u64 {
        if self.enabled == 0 || self.is_empty() {
            return u64::MAX;
        }
        let until_next = self.period.saturating_sub(self.timer).saturating_sub(1);
        u64::from(until_next) + (self.queue.len() as u64).div_ceil(2).saturating_sub(1) * u64::from(self.period)
    }
    pub fn skip(&mut self, cycles: u64, mut out: impl FnMut([i16; 2])) {
        if self.enabled == 0 {
            return;
        }
        let period = u64::from(self.period);
        let timer = if self.timer >= self.period { 0 } else { u64::from(self.timer) } + cycles;
        self.timer = (timer % period) as u16;
        for _ in 0..timer / period {
            out(self.play());
        }
    }

    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&[self.clock_config, self.timer, self.enabled]);
        w.slice(&Vec::from_iter(self.queue.iter().copied()));
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        *self = Self::default();
        [self.clock_config, self.timer, self.enabled] = r.pod()?;
        let queue: Vec<u16> = r.vec()?;
        if self.timer >= self.period || queue.len() > Self::QUEUE {
            return Err(StateError::Invalid("sound output of the DSP out of range"));
        }
        self.queue.extend(queue);
        Ok(())
    }
}

/// Which part of data memory an address means.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct MemoryInterface {
    x_page: u16,
    y_page: u16,
    z_page: u16,
    page_mode: u16,
    registers_at: u16,
    x_size: [u16; 2],
    y_size: [u16; 2],
}

impl Default for MemoryInterface {
    fn default() -> Self {
        let sizes = ([0x20; 2], [0x1E; 2]);
        Self { x_page: 0, y_page: 0, z_page: 0, page_mode: 0, registers_at: 0x8000, x_size: sizes.0, y_size: sizes.1 }
    }
}

impl MemoryInterface {
    fn register(&self, address: u16) -> Option<u16> {
        let offset = u32::from(address).checked_sub(self.registers_at.into())?;
        (offset < REGISTERS.into()).then_some(offset as u16)
    }
    fn data_word(&self, address: u16) -> u32 {
        let page = if self.page_mode == 0 {
            self.z_page
        } else if u32::from(address) <= u32::from(self.x_size[0]) * 0x400 {
            self.x_page
        } else {
            self.y_page
        };
        // There are two pages. The C++ ends the program at others.
        DATA_WORDS + u32::from(address) + u32::from(page & 1) * 0x1_0000
    }
}

/// What the side of the ARM11 knows about the program, and what it has not taken yet.
#[derive(Default)]
pub(super) struct Link {
    /// The program runs and has said where its pipes are. Before that and after, nothing it does raises an event.
    pub loaded: bool,
    /// In words.
    pub pipe_base: u16,
    /// Of the two signals that make a pipe event, those that have come.
    semaphore_signaled: bool,
    data_signaled: bool,
    /// The debug pipe was emptied, and the firmware is told once it has read the command before.
    owes_debug_reply: bool,
    pub events: Vec<DspEvent>,
}

pub(super) struct Peripherals {
    pub ram: DspRam,
    pub from_cpu: Apbp,
    pub from_dsp: Apbp,
    pub link: Link,
    /// What the DSP played since these were last taken.
    pub samples: Vec<[i16; 2]>,
    timers: [Timer; 2],
    btdmp: [Btdmp; 2],
    icu: Icu,
    miu: MemoryInterface,
    ahbm: Ahbm,
    dma: Dma,
    /// Registers, or bits of them, that do nothing keep what is written.
    plain: Box<[u16; REGISTERS as usize]>,
    interrupts: TeakInterrupts,
    /// Cycles that timers and sound have not counted yet, and how many of them they need not be told of one by one: that
    /// is how long none of them does anything. Most cycles of the core cost one addition this way.
    lag: u64,
    quiet: u64,
}

/// The bits `at` of `word`.
fn bits(word: u16, at: RangeInclusive<u32>) -> u16 {
    word >> at.start() & (0xFFFF >> (15 - (at.end() - at.start())))
}
/// Puts fields into the bits they start at. They must fit.
fn with_fields<const N: usize>(mut word: u16, fields: [(RangeInclusive<u32>, u16); N]) -> u16 {
    for (at, value) in fields {
        let mask = 0xFFFF >> (15 - (at.end() - at.start())) << at.start();
        word = word & !mask | value << at.start() & mask;
    }
    word
}

/// The second BTDMP has its registers 0x80 after the first.
fn btdmp_register(address: u16) -> (usize, u16) {
    if address >= 0x322 { (1, address - 0x80) } else { (0, address) }
}

impl Peripherals {
    pub fn new(ram: DspRam) -> Self {
        Self {
            ram,
            from_cpu: Apbp::default(),
            from_dsp: Apbp::default(),
            link: Link::default(),
            samples: Vec::new(),
            timers: Default::default(),
            btdmp: Default::default(),
            icu: Icu::default(),
            miu: MemoryInterface::default(),
            ahbm: Ahbm::default(),
            dma: Dma::default(),
            plain: bytemuck::zeroed_box(),
            interrupts: TeakInterrupts::default(),
            lag: 0,
            quiet: 0,
        }
    }

    /// Clears DSP memory too. What the C++ keeps stays here too: the interrupt controller, interrupts on their way, and
    /// plain registers.
    pub fn reset(&mut self) {
        self.ram.write_bytes(0, &vec![0; cal3ds_api::regions::DSP_RAM_SIZE as usize]);
        self.miu = MemoryInterface::default();
        self.from_cpu.reset();
        self.from_dsp.reset();
        self.timers = Default::default();
        self.btdmp = Default::default();
        self.ahbm = Ahbm::default();
        self.dma = Dma::default();
        self.link.owes_debug_reply = false;
        self.lag = 0;
        self.quiet = 0;
    }

    // Timers and sound

    /// Brings timers and sound up to now. After anything that touches them, `quiet` has to be found anew.
    pub fn catch_up(&mut self) {
        if self.lag != 0 {
            let cycles = std::mem::take(&mut self.lag);
            self.advance(cycles);
        }
        self.quiet = self.max_skip();
    }
    fn max_skip(&self) -> u64 {
        let timers = self.timers.iter().map(Timer::max_skip);
        timers.chain(self.btdmp.iter().map(Btdmp::max_skip)).min().unwrap_or(0)
    }
    fn advance(&mut self, cycles: u64) {
        self.timers.iter_mut().for_each(|timer| timer.skip(cycles));
        self.btdmp[0].skip(cycles, |sample| self.samples.push(sample));
        self.btdmp[1].skip(cycles, |_| {});
    }
    fn trigger(&mut self, lines: u16) {
        self.icu.trigger(lines, &mut self.interrupts);
    }
    fn raise(&mut self, raised: bool, line: u16) {
        if raised {
            self.trigger(line);
        }
    }
    #[cold]
    fn tick_all(&mut self) {
        self.catch_up();
        let raised = self.timers[0].tick();
        self.raise(raised, irq::TIMER_0);
        let raised = self.timers[1].tick();
        self.raise(raised, irq::TIMER_1);
        let raised = self.btdmp[0].tick(|sample| self.samples.push(sample));
        self.raise(raised, irq::BTDMP);
        let raised = self.btdmp[1].tick(|_| {});
        self.raise(raised, irq::BTDMP);
        self.quiet = self.max_skip();
    }

    // The side of the ARM11

    pub fn send(&mut self, channel: usize, value: u16) {
        let raised = self.from_cpu.send(channel, value);
        self.raise(raised, irq::APBP);
    }
    pub fn recv(&mut self, channel: usize) -> u16 {
        self.from_dsp.recv(channel)
    }
    pub fn set_semaphore(&mut self, value: u16) {
        let raised = self.from_cpu.set_semaphore(value);
        self.raise(raised, irq::APBP);
    }

    /// The firmware wrote to a reply register.
    fn replied(&mut self, channel: usize) {
        let kind = match channel {
            0 => DspInterrupt::Zero,
            1 => DspInterrupt::One,
            _ => return self.pipe_signal(true),
        };
        if self.link.loaded {
            self.link.events.push(DspEvent { kind, pipe: DspPipe::Debug });
        }
    }
    /// The firmware says that something happened to a pipe with a reply in register 2, which is the slot, and with the
    /// semaphore. They come in either order.
    fn pipe_signal(&mut self, from_data: bool) {
        if !self.link.loaded {
            return;
        }
        if from_data {
            self.link.data_signaled = true;
        } else if self.from_dsp.semaphore & PIPE_SEMAPHORE != 0 {
            self.link.semaphore_signaled = true;
        }
        if !(self.link.semaphore_signaled && self.link.data_signaled) {
            return;
        }
        self.link.semaphore_signaled = false;
        self.link.data_signaled = false;
        let slot = self.recv(2);
        if slot % 2 != Direction::DspToCpu as u16 {
            return;
        }
        let pipe = match slot / 2 {
            0 => return self.drain_debug_pipe(),
            1 => DspPipe::Dma,
            2 => DspPipe::Audio,
            3 => DspPipe::Binary,
            other => return log::error!("the DSP uses the unknown pipe {other}"),
        };
        self.link.events.push(DspEvent { kind: DspInterrupt::Pipe, pipe });
    }
    /// Pipe 0 is for debugging. The console empties it by itself and throws the data away.
    ///
    /// The C++ runs the DSP from in here until the command register is free. Here the firmware is told as soon as it
    /// takes the command before.
    fn drain_debug_pipe(&mut self) {
        let (slot, base) = (slot(0, Direction::DspToCpu), self.link.pipe_base);
        let Some(status) = PipeStatus::load(&self.ram, base, slot) else { return };
        if !status.take(&self.ram, base, status.readable()).is_empty() {
            self.link.owes_debug_reply = true;
            self.pay_debug_reply();
        }
    }
    fn pay_debug_reply(&mut self) {
        if self.link.owes_debug_reply && !self.from_cpu.is_ready(2) {
            self.link.owes_debug_reply = false;
            self.send(2, slot(0, Direction::DspToCpu).into());
        }
    }

    // Registers. Those that are not here are plain.

    pub(super) fn read_register(&mut self, address: u16) -> u16 {
        self.catch_up();
        let at = usize::from(address);
        let plain = self.plain[at];
        match address {
            // The chip
            0x01A => 0xC902,

            0x020 | 0x030 => {
                let timer = &self.timers[at >> 4 & 1];
                with_fields(
                    plain,
                    [
                        (0..=1, timer.scale),
                        (2..=4, timer.count_mode),
                        (8..=8, timer.paused),
                        (9..=9, timer.updates_registers),
                        (10..=10, 0),
                    ],
                )
            }
            0x022 | 0x032 => 0,
            0x024 | 0x034 => self.timers[at >> 4 & 1].start_low,
            0x026 | 0x036 => self.timers[at >> 4 & 1].start_high,
            0x028 | 0x038 => self.timers[at >> 4 & 1].counter_low,
            0x02A | 0x03A => self.timers[at >> 4 & 1].counter_high,

            0x0C0 | 0x0C4 | 0x0C8 => self.from_dsp.data[(at - 0x0C0) / 4],
            0x0C2 | 0x0C6 | 0x0CA => {
                let value = self.from_cpu.recv((at - 0x0C2) / 4);
                self.pay_debug_reply();
                value
            }
            0x0CC => self.from_dsp.semaphore,
            0x0CE => self.from_cpu.semaphore_mask,
            0x0D0 => 0,
            0x0D2 => self.from_cpu.semaphore,
            0x0D4 => {
                let [a, b, c] = self.from_cpu.interrupt_disabled;
                with_fields(plain, [(8..=8, a), (12..=12, b), (13..=13, c)])
            }
            0x0D6 => {
                let ([a, b, c], [d, e, f]) = (self.from_dsp.ready, self.from_cpu.ready);
                let semaphore = self.from_cpu.semaphore_signaled;
                with_fields(
                    plain,
                    [(5..=5, a), (6..=6, b), (7..=7, c), (8..=8, d), (9..=9, semaphore), (12..=12, e), (13..=13, f)],
                )
            }
            // The register DSP_PSTS of the ARM11
            0x0D8 => {
                let ([a, b, c], [d, e, f]) = (self.from_dsp.ready, self.from_cpu.ready);
                let semaphore = self.from_cpu.semaphore_signaled;
                with_fields(
                    plain,
                    [
                        (9..=9, semaphore),
                        (10..=10, a),
                        (11..=11, b),
                        (12..=12, c),
                        (13..=13, d),
                        (14..=14, e),
                        (15..=15, f),
                    ],
                )
            }

            // Whether the AHBM is busy
            0x0E0 => 0,
            0x0E2 | 0x0E8 | 0x0EE => {
                let channel = &self.ahbm.channels[(at - 0x0E2) / 6];
                with_fields(plain, [(1..=2, channel.burst_size), (4..=5, channel.unit_size)])
            }
            0x0E4 | 0x0EA | 0x0F0 => with_fields(plain, [(8..=8, self.ahbm.channels[(at - 0x0E4) / 6].direction)]),
            0x0E6 | 0x0EC | 0x0F2 => self.ahbm.channels[(at - 0x0E6) / 6].dma_channels,

            0x10E => self.miu.x_page,
            0x110 => self.miu.y_page,
            0x112 => self.miu.z_page,
            0x114 | 0x116 => {
                let page = (at - 0x114) / 2;
                with_fields(plain, [(0..=5, self.miu.x_size[page]), (8..=13, self.miu.y_size[page])])
            }
            0x11A => with_fields(plain, [(6..=6, self.miu.page_mode)]),
            0x11E => self.miu.registers_at,

            0x184 => self.dma.enabled,
            // Teakra: SEOX?
            0x18C => 0xFFFF,
            0x1BE => self.dma.active,
            0x1C0..=0x1D8 if at % 2 == 0 => *self.dma.plain_register((at - 0x1C0) / 2),
            0x1DA => {
                let channel = self.dma.channel();
                let spaces = [(0..=3, channel.source_space), (4..=7, channel.destination_space)];
                with_fields(with_fields(plain, spaces), [(10..=10, channel.dword)])
            }
            0x1DC => self.dma.channel().y,
            0x1DE => self.dma.channel().z,

            0x200 => self.icu.request,
            // Acknowledge, trigger
            0x202 | 0x204 => 0,
            0x206 | 0x208 | 0x20A | 0x20C => self.icu.enabled[(at - 0x206) / 2],
            0x212..=0x24E if at % 4 == 2 => {
                let i = (at - 0x212) / 4;
                with_fields(plain, [(0..=1, self.icu.vector_high[i]), (15..=15, self.icu.switches_context[i])])
            }
            0x214..=0x250 if at.is_multiple_of(4) => self.icu.vector_low[(at - 0x214) / 4],

            _ => match btdmp_register(address) {
                (i, 0x2A2) => self.btdmp[i].clock_config,
                (i, 0x2BE) => self.btdmp[i].enabled,
                (i, 0x2C2) => {
                    let (full, empty) = (self.btdmp[i].is_full(), self.btdmp[i].is_empty());
                    with_fields(plain, [(3..=3, full.into()), (4..=4, empty.into())])
                }
                (_, 0x2C6 | 0x2CA) => 0,
                _ => plain,
            },
        }
    }

    pub(super) fn write_register(&mut self, address: u16, value: u16) {
        self.catch_up();
        let at = usize::from(address);
        // The bits without a meaning are read back. Where that would show, the read does not look here.
        self.plain[at] = value;
        match address {
            0x020 | 0x030 => {
                let timer = &mut self.timers[at >> 4 & 1];
                timer.scale = bits(value, 0..=1);
                timer.count_mode = bits(value, 2..=4);
                timer.paused = bits(value, 8..=8);
                timer.updates_registers = bits(value, 9..=9);
                if timer.scale != 0 || timer.count_mode > count::EVENTS {
                    log::error!("unknown configuration {value:#06X} of a timer of the DSP");
                }
                if bits(value, 10..=10) != 0 {
                    timer.restart();
                }
            }
            0x022 | 0x032 if value != 0 => {
                let i = at >> 4 & 1;
                let raised = self.timers[i].tick_event();
                self.raise(raised, [irq::TIMER_0, irq::TIMER_1][i]);
            }
            0x024 | 0x034 => self.timers[at >> 4 & 1].start_low = value,
            0x026 | 0x036 => self.timers[at >> 4 & 1].start_high = value,
            0x028 | 0x038 => self.timers[at >> 4 & 1].counter_low = value,
            0x02A | 0x03A => self.timers[at >> 4 & 1].counter_high = value,

            0x0C0 | 0x0C4 | 0x0C8 => {
                let channel = (at - 0x0C0) / 4;
                if self.from_dsp.send(channel, value) {
                    self.replied(channel);
                }
            }
            0x0CC => {
                if self.from_dsp.set_semaphore(value) {
                    self.pipe_signal(false);
                }
            }
            0x0CE => self.from_cpu.semaphore_mask = value,
            0x0D0 => self.from_cpu.clear_semaphore(value),
            0x0D4 => {
                self.from_cpu.interrupt_disabled = [bits(value, 8..=8), bits(value, 12..=12), bits(value, 13..=13)];
            }

            0x0E2 | 0x0E8 | 0x0EE => {
                let channel = &mut self.ahbm.channels[(at - 0x0E2) / 6];
                channel.burst_size = bits(value, 1..=2);
                channel.unit_size = bits(value, 4..=5);
            }
            0x0E4 | 0x0EA | 0x0F0 => self.ahbm.channels[(at - 0x0E4) / 6].direction = bits(value, 8..=8),
            0x0E6 | 0x0EC | 0x0F2 => self.ahbm.channels[(at - 0x0E6) / 6].dma_channels = value,

            0x10E => self.miu.x_page = value,
            0x110 => self.miu.y_page = value,
            0x112 => self.miu.z_page = value,
            0x114 | 0x116 => {
                let page = (at - 0x114) / 2;
                self.miu.x_size[page] = bits(value, 0..=5);
                self.miu.y_size[page] = bits(value, 8..=13);
            }
            0x11A => self.miu.page_mode = bits(value, 6..=6),
            0x11E => self.miu.registers_at = value,

            0x184 => self.dma.enabled = value,
            0x1BE => self.dma.active = value,
            0x1C0..=0x1D8 if at % 2 == 0 => *self.dma.plain_register((at - 0x1C0) / 2) = value,
            0x1DA => {
                let channel = self.dma.channel();
                channel.source_space = bits(value, 0..=3);
                channel.destination_space = bits(value, 4..=7);
                channel.dword = bits(value, 10..=10);
            }
            0x1DC => self.dma.channel().y = value,
            0x1DE => {
                self.dma.channel().z = value;
                if value == 0x40C0 {
                    self.dma.run(&self.ram, &mut self.ahbm);
                    self.trigger(irq::DMA);
                }
            }

            0x202 => self.icu.request &= !value,
            0x204 => self.trigger(value),
            0x206 | 0x208 | 0x20A | 0x20C => self.icu.enabled[(at - 0x206) / 2] = value,
            0x212..=0x24E if at % 4 == 2 => {
                let i = (at - 0x212) / 4;
                self.icu.vector_high[i] = bits(value, 0..=1);
                self.icu.switches_context[i] = bits(value, 15..=15);
            }
            0x214..=0x250 if at.is_multiple_of(4) => self.icu.vector_low[(at - 0x214) / 4] = value,

            _ => match btdmp_register(address) {
                (i, 0x2A2) => self.btdmp[i].clock_config = value,
                (i, 0x2BE) => self.btdmp[i].enabled = value,
                (i, 0x2C6) => self.btdmp[i].send(value),
                (i, 0x2CA) => self.btdmp[i].queue.clear(),
                _ => {}
            },
        }
        self.quiet = self.max_skip();
    }

    // The host log says nothing of the state, so `complained` of the AHBM is not in it.
    pub fn save(&self, w: &mut StateWriter<'_>) {
        debug_assert_eq!(self.lag, 0, "saved in the middle of a slice");
        w.pod(&self.from_cpu);
        w.pod(&self.from_dsp);
        w.pod(&self.timers);
        self.btdmp.iter().for_each(|btdmp| btdmp.save(w));
        w.pod(&self.icu);
        w.pod(&self.miu);
        self.ahbm.save(w);
        w.pod(&self.dma);
        w.bytes(bytemuck::cast_slice(&self.plain[..]));
        w.pod(&self.interrupts.lines);
        w.flag(self.interrupts.vectored.is_some());
        let (address, switches_context) = self.interrupts.vectored.unwrap_or_default();
        w.pod(&address);
        w.flag(switches_context);

        w.slice(&self.samples);
        let link = &self.link;
        w.pod(&link.pipe_base);
        for flag in [link.loaded, link.semaphore_signaled, link.data_signaled, link.owes_debug_reply] {
            w.flag(flag);
        }
        w.slice(&Vec::from_iter(link.events.iter().map(|event| [event.kind as u8, event.pipe as u8])));
    }
    pub fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        self.link = Link::default();
        self.from_cpu = r.pod()?;
        self.from_dsp = r.pod()?;
        self.timers = r.pod()?;
        for btdmp in &mut self.btdmp {
            btdmp.load(r)?;
        }
        self.icu = r.pod()?;
        self.miu = r.pod()?;
        self.ahbm.load_state(r)?;
        self.dma = r.pod()?;
        *self.plain = r.pod()?;
        self.interrupts.lines = r.pod()?;
        let (is_vectored, address, switches_context) = (r.flag()?, r.pod()?, r.flag()?);
        self.interrupts.vectored = is_vectored.then_some((address, switches_context));

        self.samples = r.vec()?;
        let mut link = Link { pipe_base: r.pod()?, ..Link::default() };
        link.loaded = r.flag()?;
        link.semaphore_signaled = r.flag()?;
        link.data_signaled = r.flag()?;
        link.owes_debug_reply = r.flag()?;
        for [kind, pipe] in r.vec::<[u8; 2]>()? {
            let kind = match kind {
                0 => DspInterrupt::Zero,
                1 => DspInterrupt::One,
                2 => DspInterrupt::Pipe,
                _ => return Err(StateError::Invalid("unknown interrupt of the DSP")),
            };
            let pipe = match pipe {
                0 => DspPipe::Debug,
                1 => DspPipe::Dma,
                2 => DspPipe::Audio,
                3 => DspPipe::Binary,
                _ => return Err(StateError::Invalid("unknown pipe of the DSP")),
            };
            link.events.push(DspEvent { kind, pipe });
        }
        self.link = link;
        self.lag = 0;
        self.quiet = 0;
        Ok(())
    }
}

impl TeakBus for Peripherals {
    fn program_read(&self, address: u32) -> u16 {
        self.ram.read(address)
    }
    fn program_write(&mut self, address: u32, value: u16) {
        self.ram.write(address, value);
    }
    fn data_read(&mut self, address: u16) -> u16 {
        match self.miu.register(address) {
            Some(register) => self.read_register(register),
            None => self.ram.read(self.miu.data_word(address)),
        }
    }
    fn data_write(&mut self, address: u16, value: u16) {
        match self.miu.register(address) {
            Some(register) => self.write_register(register, value),
            None => self.ram.write(self.miu.data_word(address), value),
        }
    }
    fn tick(&mut self) {
        if self.lag < self.quiet {
            self.lag += 1;
        } else {
            self.tick_all();
        }
    }
    fn skip(&mut self, max: u64) -> u64 {
        self.catch_up();
        let cycles = max.min(self.quiet);
        self.advance(cycles);
        self.quiet = self.max_skip();
        cycles
    }
    fn take_interrupts(&mut self) -> TeakInterrupts {
        std::mem::take(&mut self.interrupts)
    }
}
