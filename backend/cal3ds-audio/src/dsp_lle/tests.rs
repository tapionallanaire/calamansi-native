// SPDX-License-Identifier: GPL-3.0-or-later
// The tests of timer, BTDMP and DMA are translated from Teakra, Copyright (c) 2018 Weiyi Wang, MIT licence.
//! Unit `audio-dsp-lle`: the peripherals against the C++ (`oracle.cpp`) and against hardware results, and the whole DSP
//! with a small firmware of our own.

use super::dma::{Ahbm, DATA_WORDS, Dma};
use super::peripherals::{Btdmp, Timer};
use super::*;
use crate::teak_bus::{TeakBus, TeakInterrupts};
use cal3ds_api::dsp::DspInterrupt;
use cal3ds_api::pacing::Pacing;
use cal3ds_api::regions::{FCRAM_PADDR, VRAM_PADDR};
use cal3ds_api::settings::SinkType;
use cal3ds_api::{PAddr, StateMode};

const NEVER: u64 = u64::MAX;

fn memory() -> Arc<GuestMemory> {
    GuestMemory::new(false).unwrap()
}

// Timers

struct TimerTest(Timer, u32);
impl TimerTest {
    fn new(count_mode: u16, start: u32) -> Self {
        let mut timer = Timer {
            count_mode,
            updates_registers: 1,
            start_low: start as u16,
            start_high: (start >> 16) as u16,
            ..Timer::default()
        };
        timer.restart();
        Self(timer, 0)
    }
    fn tick(&mut self) {
        self.1 += u32::from(self.0.tick());
    }
    fn event(&mut self) {
        self.1 += u32::from(self.0.tick_event());
    }
    #[track_caller]
    fn is(&self, counter: u32, interrupts: u32, max_skip: u64) {
        let shown = u32::from(self.0.counter_low) | u32::from(self.0.counter_high) << 16;
        assert_eq!((shown, self.1, self.0.max_skip()), (counter, interrupts, max_skip));
    }
}

/// From 5 (and a high half) down to the interrupt, with a pause in between.
fn count_down(t: &mut TimerTest, high: u32, after: u64) {
    t.is(high + 5, 0, u64::from(high) + 4);
    t.tick();
    t.tick();
    t.is(high + 3, 0, u64::from(high) + 2);
    t.0.skip(u64::from(high) + 2);
    t.is(1, 0, 0);
    t.0.paused = 1;
    t.tick();
    t.is(1, 0, NEVER);
    t.0.paused = 0;
    t.tick();
    t.is(0, 1, after);
}

#[test]
fn a_timer_counts_once() {
    let mut t = TimerTest::new(0, 5);
    count_down(&mut t, 0, NEVER);
    t.tick();
    t.is(0, 1, NEVER);
}
#[test]
fn a_timer_starts_again() {
    let mut t = TimerTest::new(1, 0x1234_0005);
    count_down(&mut t, 0x1234_0000, 0x1234_0005);
    t.tick();
    t.is(0x1234_0005, 1, 0x1234_0004);
}
#[test]
fn a_timer_runs_freely() {
    let mut t = TimerTest::new(0, 0x1234_0005);
    t.0.count_mode = 2;
    t.is(0x1234_0005, 0, 0x1234_0004);
    t.0.restart();
    count_down(&mut t, 0x1234_0000, 0xFFFF_FFFF);
    t.tick();
    t.is(0xFFFF_FFFF, 1, 0xFFFF_FFFE);
}
#[test]
fn a_timer_counts_events() {
    let mut t = TimerTest::new(3, 5);
    t.is(5, 0, NEVER);
    t.tick();
    t.is(5, 0, NEVER);
    t.event();
    t.is(4, 0, NEVER);
    t.0.paused = 1;
    t.event();
    t.is(4, 0, NEVER);
    t.0.paused = 0;
    (0..3).for_each(|_| t.event());
    t.is(1, 0, NEVER);
    t.event();
    t.is(0, 1, NEVER);
    t.event();
    t.is(0, 1, NEVER);
}

// Sound output

#[test]
fn sound_is_played_from_the_queue() {
    struct Test(Btdmp, Vec<[i16; 2]>, u32);
    impl Test {
        fn skip(&mut self, cycles: u64) {
            self.0.skip(cycles, |sample| self.1.push(sample));
        }
        fn tick(&mut self) {
            self.2 += u32::from(self.0.tick(|sample| self.1.push(sample)));
        }
        /// Also takes the samples.
        #[track_caller]
        fn is(&mut self, interrupts: u32, max_skip: u64, samples: &[[i16; 2]], empty: bool, full: bool) {
            assert_eq!((self.2, self.0.max_skip()), (interrupts, max_skip));
            assert_eq!(
                (std::mem::take(&mut self.1), self.0.is_empty(), self.0.is_full()),
                (samples.to_vec(), empty, full)
            );
        }
    }
    let mut t = Test(Btdmp::default(), Vec::new(), 0);
    t.0.period = 1000;
    t.is(0, NEVER, &[], true, false);
    t.0.enabled = 1;
    t.is(0, NEVER, &[], true, false);
    t.skip(3050);
    t.is(0, NEVER, &[[0; 2]; 3], true, false);
    t.skip(949);
    t.is(0, NEVER, &[], true, false);
    t.tick();
    t.is(0, NEVER, &[[0; 2]], true, false);
    t.skip(999);
    t.is(0, NEVER, &[], true, false);
    t.skip(1);
    t.is(0, NEVER, &[[0; 2]], true, false);

    t.skip(100);
    t.0.send(0x1234);
    t.is(0, 899, &[], false, false);
    t.skip(899);
    t.is(0, 0, &[], false, false);
    t.tick();
    t.is(1, NEVER, &[[0x1234, 0]], true, false);

    t.skip(100);
    (1..=5).for_each(|value| t.0.send(value * 11));
    t.is(1, 2899, &[], false, false);
    t.skip(1500);
    t.is(1, 1399, &[[11, 22]], false, false);
    for i in 0..13 {
        assert!(!t.0.is_full());
        t.0.send(i);
    }
    t.is(1, 7399, &[], false, true);
    t.0.send(99); // lost
    (0..4567).for_each(|_| t.tick());
    t.is(1, 7399 - 4567, &[[33, 44], [55, 0], [1, 2], [3, 4], [5, 6]], false, false);
    t.skip(6399 - 4567);
    t.is(1, 1000, &[[7, 8]], false, false);
    t.tick();
    t.is(1, 999, &[[9, 10]], false, false);
    t.skip(999);
    t.is(1, 0, &[], false, false);
    t.tick();
    t.is(2, NEVER, &[[11, 12]], true, false);
}

// DMA. All of these were seen on hardware.

/// Source, destination, size and steps of the inner loop, 32-bit transfers, unit size, burst size; and what the first
/// bytes of the destination are after each run. `--` is a byte that stays.
type Case = (u16, u16, u16, [u16; 2], u16, u16, u16, &'static [&'static str]);
#[rustfmt::skip]
const READS: &[Case] = &[
    (0, 0, 4, [1, 1], 0, 0, 0, &["8000000082000000"]),
    (0, 0, 4, [1, 1], 0, 1, 0, &["8081000082830000"]),
    (0, 0, 4, [1, 1], 0, 2, 0, &["8081828380818283"]),
    (1, 0, 4, [1, 1], 0, 2, 0, &["8283808182838485"]),
    (2, 0, 4, [1, 1], 0, 2, 0, &["8081828384858687"]),
    (3, 0, 4, [1, 1], 0, 2, 0, &["8283848586878485"]),
    (0, 0, 4, [1, 1], 1, 0, 0, &["00810000"]),
    (0, 0, 4, [1, 2], 1, 0, 0, &["8000000000810000"]),
    (1, 0, 4, [1, 2], 1, 0, 0, &["0081000082000000"]),
    (2, 0, 4, [1, 2], 1, 0, 0, &["8200000000830000"]),
    (0, 0, 4, [1, 2], 1, 1, 0, &["8081000080810000"]),
    (1, 0, 4, [1, 2], 1, 1, 0, &["8081000082830000"]),
    (0, 0, 4, [1, 2], 1, 2, 0, &["8081828380818283"]),
    (1, 0, 4, [1, 2], 1, 2, 0, &["8081828380818283"]),
    (2, 0, 4, [1, 2], 1, 2, 0, &["8081828380818283"]),
    (3, 0, 4, [1, 2], 1, 2, 0, &["8081828384858687"]),
    (0, 0, 4, [1, 2], 1, 2, 2, &["8081828384858687", "88898A8B8C8D8E8F", "9091929394959697", "98999A9B9C9D9E9F", "8081828384858687"]),
    (0, 0, 4, [1, 1], 0, 2, 2, &["8081868788898E8F", "9091969798999E9F", "8081868788898E8F"]),
    (0, 0, 4, [1, 1], 0, 1, 2, &["8081000084850000", "888900008C8D0000", "8081000084850000"]),
    (0, 0, 4, [2, 1], 0, 1, 2, &["8081828384858687", "88898A8B8C8D8E8F", "8081828384858687"]),
    (1, 0, 4, [1, 1], 0, 1, 2, &["0000828300008687", "00008A8B00008E8F", "0000828300008687"]),
    (0, 0, 4, [2, 2], 1, 0, 2, &["8000000000810000", "8200000000830000", "8400000000850000", "8600000000870000", "8000000000810000"]),
];
#[rustfmt::skip]
const WRITES: &[Case] = &[
    (16, 0, 4, [1, 2], 0, 1, 0, &["2021222324252627"]),
    (16, 0, 4, [1, 2], 0, 0, 0, &["20--22--24--26--"]),
    (16, 0, 4, [1, 1], 0, 0, 0, &["20232427"]),
    (16, 0, 4, [1, 3], 0, 0, 0, &["20----23----24----27"]),
    (16, 0, 4, [1, 4], 0, 0, 0, &["20------22------24------26"]),
    (17, 0, 4, [1, 1], 0, 0, 0, &["22252629"]),
    (16, 1, 4, [1, 1], 0, 0, 0, &["--21222526"]),
    (16, 0, 4, [1, 1], 0, 1, 0, &["20232427"]),
    (16, 1, 4, [1, 1], 0, 1, 0, &["--2122252627"]),
    (16, 1, 4, [1, 2], 0, 1, 0, &["--21--23--25--27"]),
    (16, 0, 4, [1, 3], 0, 1, 0, &["2021--23----2425--27"]),
    (16, 0, 4, [1, 3], 0, 2, 0, &["20210000----0000--270000"]),
    (16, 0, 4, [1, 4], 0, 2, 0, &["20210000222300002425000026270000"]),
    (16, 0, 4, [1, 2], 0, 2, 0, &["2021000024250000"]),
    (16, 0, 4, [1, 1], 0, 2, 0, &["20230000"]),
    (16, 0, 4, [1, 5], 0, 2, 0, &["20210000--230000----0000------00"]),
    (16, 1, 4, [1, 1], 0, 2, 0, &["--21000026270000"]),
    (16, 0, 4, [1, 1], 1, 0, 0, &["2023"]),
    (16, 0, 4, [2, 1], 1, 0, 0, &["2027"]),
    (16, 0, 4, [2, 2], 1, 0, 0, &["20--24"]),
    (16, 0, 4, [2, 3], 1, 0, 0, &["20----27"]),
    (17, 0, 4, [2, 3], 1, 0, 0, &["20----27"]),
    (18, 0, 4, [2, 3], 1, 0, 0, &["24----2B"]),
    (16, 0, 4, [2, 3], 1, 1, 0, &["2021--27"]),
    (16, 0, 4, [2, 2], 1, 1, 0, &["20212425"]),
    (16, 0, 4, [2, 1], 1, 1, 0, &["2027"]),
    (16, 0, 4, [2, 4], 1, 1, 0, &["2021----2425"]),
    (16, 0, 8, [2, 4], 1, 2, 0, &["202122232425262728292A2B2C2D2E2F"]),
    (16, 0, 8, [2, 5], 1, 2, 0, &["20212223--270000----2A2B------00"]),
    (16, 0, 16, [2, 4], 1, 2, 1, &["202122232425262728292A2B2C2D2E2F303132333435363738393A3B3C3D3E3F"]),
    (16, 0, 16, [2, 8], 1, 2, 1, &["202122232425262728292A2B2C2D2E2F--------------------------------303132333435363738393A3B3C3D3E3F"]),
];

fn run_dma_cases(cases: &[Case], reads: bool) {
    let ram = DspRam::new(memory());
    let areas = [(DATA_WORDS as usize * 2, 0u8), (0, 0x80)];
    for (number, &(source, destination, size, step, dword, unit_size, burst_size, results)) in cases.iter().enumerate()
    {
        ram.write_bytes(areas[0].0, &Vec::from_iter(0..0x80));
        ram.memory.write_phys(PAddr(FCRAM_PADDR), &Vec::from_iter(0x80..=0xFF));
        let mut ahbm = Ahbm::default();
        ahbm.channels[0].dma_channels = 1;
        ahbm.channels[0].direction = u16::from(!reads);
        ahbm.channels[0].unit_size = unit_size;
        ahbm.channels[0].burst_size = burst_size;
        let mut dma = Dma::default();
        let (outside, inside) = (0x2000, 0);
        let c = dma.channel();
        c.source = [source, if reads { outside } else { inside }];
        c.destination = [destination, if reads { inside } else { outside }];
        c.size = [size, 1, 1];
        c.step[0] = step;
        [c.source_space, c.destination_space] = if reads { [7, 0] } else { [0, 7] };
        c.dword = dword;
        for (run, result) in results.iter().enumerate() {
            dma.run(&ram, &mut ahbm);
            let (at, base) = areas[usize::from(!reads)];
            let mut found = [0; 0x80];
            if reads {
                ram.read_bytes(at, &mut found);
            } else {
                ram.memory.phys(PAddr(FCRAM_PADDR), 0x80).unwrap().copy_to(0, &mut found);
            }
            let mut wanted: [u8; 0x80] = std::array::from_fn(|i| base + i as u8);
            for (byte, digits) in wanted.iter_mut().zip(result.as_bytes().chunks(2)) {
                if digits != b"--" {
                    *byte = u8::from_str_radix(std::str::from_utf8(digits).unwrap(), 16).unwrap();
                }
            }
            assert_eq!(found, wanted, "case {number}, run {run}");
        }
    }
}
#[test]
fn dma_reads_from_fcram() {
    run_dma_cases(READS, true);
}
#[test]
fn dma_writes_to_fcram() {
    run_dma_cases(WRITES, false);
}

#[test]
fn dma_cannot_leave_memory_or_run_forever() {
    let ram = DspRam::new(memory());
    ram.memory.write_phys(PAddr(VRAM_PADDR), &[0x55; 4]);
    let mut ahbm = Ahbm::default();
    ahbm.channels[0].unit_size = 2;
    let mut dma = Dma::default();
    dma.active = 0xFFFF;
    for (high, space) in [(0xFFFF, 0), (0, 7), (0x1800, 7), (0x2FFF, 7), (0xFFFF, 7)] {
        let c = dma.channel();
        c.source = [0xFFFF, high];
        c.destination = [0xFFFE, high];
        c.size = [4, 3, 2];
        c.step = [[0xFFFF; 2]; 3];
        [c.source_space, c.destination_space] = [space; 2];
        dma.run(&ram, &mut ahbm);
    }
    assert_eq!(ram.memory.phys(PAddr(VRAM_PADDR), 4).unwrap().read(0), Some([0x55u8; 4]));
    // The counter goes from 0xFFFE to 0 and never gets to the size
    let c = dma.channel();
    c.size = [0xFFFF; 3];
    c.dword = 1;
    [c.source_space, c.destination_space] = [0; 2];
    dma.run(&ram, &mut ahbm);
}

// All peripherals, with random accesses

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn word(&mut self) -> u16 {
        self.next() as u16
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn of(&mut self, list: &[u16]) -> u16 {
        list[self.below(list.len() as u64) as usize]
    }
}

#[derive(Default)]
struct Hash(u64);
impl Hash {
    fn add(&mut self, value: impl Into<u64>) {
        self.0 = (self.0 ^ value.into()).wrapping_mul(0x100_0000_01B3);
        self.0 ^= self.0 >> 32;
    }
}

/// Keeps the interrupts away from the core, as the oracle does.
struct Watched<'a>(&'a mut Peripherals, TeakInterrupts);
impl TeakBus for Watched<'_> {
    fn program_read(&self, address: u32) -> u16 {
        self.0.program_read(address)
    }
    fn program_write(&mut self, address: u32, value: u16) {
        self.0.program_write(address, value);
    }
    fn data_read(&mut self, address: u16) -> u16 {
        self.0.data_read(address)
    }
    fn data_write(&mut self, address: u16, value: u16) {
        self.0.data_write(address, value);
    }
    fn tick(&mut self) {
        self.0.tick();
    }
    fn skip(&mut self, max: u64) -> u64 {
        self.0.skip(max)
    }
    fn take_interrupts(&mut self) -> TeakInterrupts {
        let new = self.0.take_interrupts();
        self.1.lines |= new.lines;
        self.1.vectored = new.vectored.or(self.1.vectored);
        TeakInterrupts::default()
    }
}

#[rustfmt::skip]
const KNOWN: &[u16] = &[
    0x01A, 0x020, 0x022, 0x024, 0x026, 0x028, 0x02A, 0x02C, 0x030, 0x032, 0x034, 0x036, 0x038, 0x03A, 0x0C0, 0x0C2,
    0x0C4, 0x0C6, 0x0C8, 0x0CA, 0x0CC, 0x0CE, 0x0D0, 0x0D2, 0x0D4, 0x0D6, 0x0D8, 0x0E0, 0x0E2, 0x0E4, 0x0E6, 0x0E8,
    0x0EA, 0x0EC, 0x0EE, 0x0F0, 0x0F2, 0x10E, 0x110, 0x112, 0x114, 0x116, 0x11A, 0x11E, 0x184, 0x18C, 0x1BE, 0x1C0,
    0x1C8, 0x1D8, 0x1DA, 0x1DC, 0x1DE, 0x200, 0x202, 0x204, 0x206, 0x208, 0x20A, 0x20C, 0x212, 0x214, 0x22A, 0x22C,
    0x24E, 0x250, 0x252, 0x254, 0x2A2, 0x2BE, 0x2C2, 0x2C6, 0x2C6, 0x2C6, 0x2CA, 0x322, 0x33E, 0x342, 0x346, 0x346,
    0x34A,
];
const TIMED: &[u16] = &[0x020, 0x024, 0x026, 0x022, 0x030, 0x034, 0x036, 0x032, 0x2BE, 0x2C6, 0x33E, 0x346];
const FCRAM_WINDOW: usize = 0x20000;

/// `RunSeed` of `oracle.cpp`. With `reload`, a state is saved and loaded into a new DSP now and then.
fn run_seed(seed: u64, reload: bool) -> u64 {
    let mut rng = Rng(seed);
    let mut hash = Hash::default();
    let memory = memory();
    let mut dsp = Peripherals::new(DspRam::new(memory.clone()));
    let mut core = Teak::new();
    for i in 0..0x4000 {
        dsp.program_write(0x20000 + i, rng.word());
    }
    let bytes = Vec::from_iter((0..0x4000).map(|_| rng.next() as u8));
    memory.write_phys(PAddr(FCRAM_PADDR), &bytes);
    dsp.program_write(8, 0x5770);

    fn set(dsp: &mut Peripherals, rng: &mut Rng, address: u16, value: u16) {
        let value = match address {
            0x020 | 0x030 => value & 0xFFEC,
            0x024 | 0x034 => value & if rng.below(2) != 0 { 0xFFFF } else { 0x001F },
            0x026 | 0x036 => value & if rng.below(4) != 0 { 0 } else { 1 },
            0x10E | 0x110 | 0x112 => value & 1,
            0x1BE => value & 7,
            0x1DE => value & 0x3FFF,
            0x2BE | 0x33E => u16::from(!value.is_multiple_of(4)),
            0x2CA | 0x34A => 0,
            _ => value,
        };
        dsp.write_register(address, value);
    }

    for op in 0..600 {
        if reload && op % 50 == 0 {
            dsp.catch_up();
            let mut state = Vec::new();
            dsp.save(&mut StateWriter::new(&mut state, StateMode::SaveState));
            dsp = Peripherals::new(DspRam::new(memory.clone()));
            dsp.load(&mut StateReader::new(&state, StateMode::SaveState)).unwrap();
        }
        let mut raised = TeakInterrupts::default();
        match rng.below(10) {
            0 | 1 => {
                let address = rng.of(KNOWN);
                let value = rng.word();
                set(&mut dsp, &mut rng, address, value);
            }
            2 => {
                let address = rng.below(0x800) as u16;
                let value = rng.word();
                set(&mut dsp, &mut rng, address, value);
            }
            3 => {
                let address = rng.of(TIMED);
                let value = rng.word();
                set(&mut dsp, &mut rng, address, value);
            }
            4 => hash.add(dsp.read_register(rng.of(KNOWN))),
            5 => hash.add(dsp.read_register(rng.below(0x800) as u16)),
            6 => {
                let address = rng.below(0x10000) as u16;
                let value = rng.word();
                let store = rng.below(2) != 0;
                let registers_at = dsp.read_register(0x11E);
                if (u32::from(registers_at)..u32::from(registers_at) + 0x800).contains(&address.into()) {
                } else if store {
                    dsp.data_write(address, value);
                } else {
                    hash.add(dsp.data_read(address));
                }
            }
            7 => {
                let i = rng.below(3) as usize;
                let value = rng.word();
                match rng.below(3) {
                    0 => dsp.send(i, value),
                    1 => {
                        hash.add(dsp.from_dsp.is_ready(i));
                        hash.add(dsp.recv(i));
                    }
                    _ => dsp.set_semaphore(value),
                }
            }
            8 => {
                let channel = rng.below(8) as u16;
                dsp.write_register(0x1BE, channel);
                for i in 0..3 {
                    let bus = 0x0E2 + i * 6;
                    dsp.write_register(bus, rng.word());
                    dsp.write_register(bus + 4, rng.word() & rng.word());
                }
                let mut out = [false; 2];
                for side in 0..2 {
                    out[side as usize] = rng.below(2) != 0;
                    dsp.write_register(0x1C0 + side * 4, rng.below(0x3800) as u16);
                    dsp.write_register(0x1C2 + side * 4, if out[side as usize] { 0x2000 } else { 0 });
                }
                (0..3).for_each(|i| dsp.write_register(0x1C8 + i * 2, rng.below(6) as u16));
                (0..6).for_each(|i| dsp.write_register(0x1CE + i * 2, rng.below(12) as u16));
                let spaces = if out[0] { 7 } else { 0 } | if out[1] { 0x70 } else { 0 };
                dsp.write_register(0x1DA, rng.word() & 0xFF00 | spaces);
                dsp.write_register(0x1DE, 0x40C0);
            }
            _ => {
                dsp.program_write(0, if rng.below(2) != 0 { 0x57F0 } else { 0 });
                let most = if rng.below(4) != 0 { 100 } else { 30000 };
                let mut bus = Watched(&mut dsp, raised);
                core.run(&mut bus, rng.below(most) as u32);
                bus.take_interrupts();
                raised = bus.1;
                dsp.catch_up();
            }
        }
        for [left, right] in dsp.samples.drain(..) {
            hash.add(u32::from(left as u16) | u32::from(right as u16) << 16);
        }
        let mut bus = Watched(&mut dsp, raised);
        bus.take_interrupts();
        hash.add(bus.1.lines);
        hash.add(bus.1.vectored.map_or(u64::MAX, |(address, switch)| u64::from(address) | u64::from(switch) << 32));
    }
    for i in 0..0x800 {
        hash.add(dsp.read_register(i));
    }
    for i in 0..0x40000 {
        hash.add(dsp.program_read(i));
    }
    let mut fcram = vec![0; FCRAM_WINDOW];
    memory.phys(PAddr(FCRAM_PADDR), FCRAM_WINDOW as u32).unwrap().copy_to(0, &mut fcram);
    fcram.into_iter().for_each(|byte| hash.add(byte));
    hash.0
}

#[test]
fn peripherals_do_what_the_cpp_does() {
    for (seed, line) in include_str!("oracle.txt").lines().enumerate() {
        let wanted = u64::from_str_radix(line, 16).unwrap();
        assert_eq!(run_seed(seed as u64, seed % 4 == 0), wanted, "seed {seed}");
    }
}

// The whole DSP

const PIPES: usize = 0x200;
const AUDIO_OUT: DspEvent = DspEvent { kind: DspInterrupt::Pipe, pipe: DspPipe::Audio };
/// Where the firmware below keeps the last command, and how many of them it did not answer. In bytes of data memory.
const LAST_COMMAND: usize = 0x2000;
const NOTICES: usize = 0x2004;

/// A `DSP1` file.
fn component(flags: u8, segments: &[(u8, u32, Vec<u8>)]) -> Vec<u8> {
    let mut file = vec![0; 0x300];
    file[0x100..0x104].copy_from_slice(b"DSP1");
    file[0x10E] = segments.len() as u8;
    file[0x10F] = flags;
    for (i, (memory, target, data)) in segments.iter().enumerate() {
        let entry = 0x120 + i * 0x30;
        for (at, value) in [(0, file.len() as u32), (4, *target), (8, data.len() as u32)] {
            file[entry + at..][..4].copy_from_slice(&value.to_le_bytes());
        }
        file[entry + 15] = *memory;
        file.extend(data);
    }
    file
}
fn words(words: &[u16]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// Firmware of our own. It says that it runs, plays one sample, and then sleeps until an interrupt brings a command. When
/// data was written to a pipe, it says that there is some to read from that pipe. Otherwise it counts.
fn firmware() -> Vec<u8> {
    const fn to(register: u16) -> [u16; 2] {
        [0xD4BC, 0x8000 + register] // mov a0l, [register]
    }
    const fn from(register: u16) -> [u16; 2] {
        [0xD4B8, 0x8000 + register] // mov [register], a0
    }
    const fn set(value: u16) -> [u16; 2] {
        [0x5E1A, value] // mov value, a0l
    }
    const fn and(value: u16) -> [u16; 2] {
        [0x82C0, value]
    }
    const SAVE: [u16; 2] = [0xD4BC, LAST_COMMAND as u16 / 2];
    const LOAD: [u16; 2] = [0xD4B8, LAST_COMMAND as u16 / 2];
    let start = [
        set(1),
        to(0x0C0),
        to(0x0C4),
        to(0x0C8),
        // 0x48: until the last of them was read
        from(0x0D6),
        and(0x0080),
        [0x4182, 0x48], // br 0x48, neq
        set(PIPES as u16 / 2),
        to(0x0C8),
        // Sound
        set(0x1234),
        to(0x2C6),
        set(0x8765),
        to(0x2C6),
        to(0x2BE),
        // int0 for commands
        set(0x4000),
        to(0x206),
        [0x0037, 0xE180], // mov 0xE180, mod3
        [0x57F0, 0],      // idle
    ];
    let handler = [
        set(0x4000),
        to(0x202),
        from(0x0D6),
        and(0x2000),
        [0x4181, 0xA6], // br return, eq
        from(0x0CA),
        SAVE,
        and(0x8000),
        [0x4182, 0xA7], // br end, neq
        LOAD,
        and(0x0001),
        [0x4181, 0xA0], // br count, eq
        LOAD,
        [0x8EC0, 1], // sub 1, a0
        to(0x0C8),
        [0x4180, 0xB0],
        // 0xA0: count
        [0xD4B8, NOTICES as u16 / 2],
        [0x86C0, 1], // add 1, a0
        [0xD4BC, NOTICES as u16 / 2],
    ];
    let mut program = vec![0u16; 0x100];
    program[..2].copy_from_slice(&[0x4180, 0x40]);
    program[6..8].copy_from_slice(&[0x4180, 0x80]);
    program[0x40..][..start.len() * 2].copy_from_slice(start.as_flattened());
    program[0x80..][..handler.len() * 2].copy_from_slice(handler.as_flattened());
    program[0xA6] = 0x45C0; // reti
    program[0xA7..][..5].copy_from_slice(&[0x5E1A, 1, 0xD4BC, 0x80C8, 0x45C0]);
    program[0xB0..][..5].copy_from_slice(&[0x5E1A, 0x8000, 0xD4BC, 0x80CC, 0x45C0]);

    let mut table = Vec::new();
    for slot in 0..8u16 {
        // The last bytes of the buffer are next, so that everything goes around the end.
        let filled = if slot % 2 == 0 { 0x8008 } else { 0x38 };
        table.extend(words(&[0x2000 + slot * 0x80, 0x40, 0x38, filled, slot]));
    }
    let audio: Vec<u8> = (0..0x40).collect();
    component(
        1,
        &[
            (0, 0, words(&program[..0x90])),
            (1, 0x90, words(&program[0x90..])),
            (2, PIPES as u32 / 2, table),
            (2, 0x2200, audio),
            // Unknown memory
            (7, 0, vec![0xFF; 16]),
        ],
    )
}

fn lle(multithreaded: bool) -> DspLle {
    let settings = Settings { output_type: SinkType::Null, ..Settings::default() };
    DspLle::new(memory(), Output::new(&settings, Arc::new(Pacing::default())), multithreaded)
}
fn events(dsp: &mut DspLle) -> Vec<DspEvent> {
    let mut events = Vec::new();
    dsp.take_events(&mut events);
    events
}
fn ticks(dsp: &mut DspLle, count: usize) {
    (0..count).for_each(|_| assert_eq!(dsp.tick(1.0), 32768));
}
fn data_word(dsp: &DspLle, offset: usize) -> u16 {
    dsp.dsp.lock().peripherals.ram.read(DATA_WORDS + offset as u32 / 2)
}
/// Read and write pointer.
fn pointers(dsp: &DspLle, slot: usize) -> [u16; 2] {
    [4, 6].map(|field| data_word(dsp, PIPES + slot * 10 + field))
}

#[test]
fn a_firmware_starts_talks_and_ends() {
    for multithreaded in [false, true] {
        let mut dsp = lle(multithreaded);
        let heard = Arc::new(Mutex::new(Vec::new()));
        let sink = heard.clone();
        dsp.set_recording(Some(Box::new(move |samples| sink.lock().extend_from_slice(samples))));
        dsp.load_component(&firmware());
        assert!(dsp.is_loaded());
        assert_eq!(dsp.worker.is_some(), multithreaded);
        assert_eq!(events(&mut dsp), [], "what comes while it starts is not told");
        assert!((0..3).all(|register| !dsp.recv_ready(register)));

        // Out of the pipe, around its end
        assert_eq!(dsp.pipe_readable(DspPipe::Audio), 0x10);
        assert_eq!(dsp.pipe_read(DspPipe::Audio, 12), Vec::from_iter((0x38..0x40).chain(0..4)));
        assert_eq!((dsp.pipe_readable(DspPipe::Audio), pointers(&dsp, 4)), (4, [0x8004, 0x8008]));
        ticks(&mut dsp, 3);
        assert_eq!((data_word(&dsp, LAST_COMMAND), data_word(&dsp, NOTICES)), (4, 1));
        assert_eq!(events(&mut dsp), []);
        // More than there is
        assert_eq!(dsp.pipe_read(DspPipe::Audio, 100), [4, 5, 6, 7]);
        assert_eq!(dsp.pipe_read(DspPipe::Audio, 1), []);
        assert_eq!(dsp.pipe_read(DspPipe::Audio, 0), []);

        // Into the pipe, and the firmware answers
        let sent = Vec::from_iter(100..130);
        dsp.pipe_write(DspPipe::Audio, &sent);
        ticks(&mut dsp, 3);
        assert_eq!(pointers(&dsp, 5), [0x38, 0x8000 + 22]);
        let mut found = [0; 30];
        let at = (DATA_WORDS as usize + 0x2280) * 2;
        dsp.dsp.lock().peripherals.ram.read_bytes(at + 0x38, &mut found[..8]);
        dsp.dsp.lock().peripherals.ram.read_bytes(at, &mut found[8..]);
        assert_eq!(found[..], sent);
        assert_eq!((data_word(&dsp, LAST_COMMAND), events(&mut dsp)), (5, vec![AUDIO_OUT]));
        // It is full after 34 more, and the rest is lost.
        dsp.pipe_write(DspPipe::Audio, &[1; 40]);
        assert_eq!(pointers(&dsp, 5), [0x38, 0x8038]);
        ticks(&mut dsp, 3);
        assert_eq!(events(&mut dsp), [AUDIO_OUT]);

        // The debug pipe empties itself
        let notices = data_word(&dsp, NOTICES);
        dsp.pipe_write(DspPipe::Debug, &[1]);
        ticks(&mut dsp, 4);
        assert_eq!((pointers(&dsp, 0), events(&mut dsp)), ([0x8008; 2], vec![]));
        assert_eq!((data_word(&dsp, LAST_COMMAND), data_word(&dsp, NOTICES)), (0, notices + 1));

        // A semaphore alone wakes it, but it finds no command
        dsp.set_semaphore(0x4000);
        ticks(&mut dsp, 2);
        assert_eq!(data_word(&dsp, NOTICES), notices + 1);

        dsp.unload_component();
        assert!(!dsp.is_loaded() && dsp.worker.is_none());
        assert_eq!((data_word(&dsp, LAST_COMMAND), events(&mut dsp)), (0x8000, vec![]));
        let heard = std::mem::take(&mut *heard.lock());
        assert_eq!(heard[0], [0x1234, 0x8765u16 as i16]);
        assert!(heard.len() > 40 && heard[1..].iter().all(|sample| *sample == [0; 2]));

        // Once more, as after sleep
        dsp.load_component(&firmware());
        assert!(dsp.is_loaded());
        assert_eq!(data_word(&dsp, NOTICES), 0);
    }
}

#[test]
fn a_slice_makes_four_samples() {
    let mut dsp = lle(false);
    dsp.load_component(&firmware());
    let count = Arc::new(Mutex::new(0));
    let sink = count.clone();
    dsp.set_recording(Some(Box::new(move |samples| *sink.lock() += samples.len())));
    ticks(&mut dsp, 100);
    assert_eq!(*count.lock(), 400);
}

#[test]
fn a_firmware_that_is_broken_is_refused() {
    let segment = |memory: u8, target: u32, size: usize| component(0, &[(memory, target, vec![1; size])]);
    let mut many = firmware();
    many[0x10E] = 11;
    let mut cut = segment(0, 0, 100);
    cut.pop();
    let mut far = segment(0, 0, 100);
    far[0x120..0x124].fill(0xFF);
    for multithreaded in [false, true] {
        let mut dsp = lle(multithreaded);
        for file in [&[][..], &[0; 0x2FF], &many, &cut, &far] {
            dsp.load_component(file);
            assert!(!dsp.is_loaded());
        }
        for (memory, target) in [(0, 0x4_0000), (2, 0x1_FFFF), (0, 0x8000_0000), (2, 0x7FFF_FFFF), (0, u32::MAX)] {
            dsp.load_component(&segment(memory, target, 4));
            assert!(!dsp.is_loaded());
        }
        // None of these may hang or panic without a program
        dsp.unload_component();
        dsp.pipe_write(DspPipe::Audio, &[1]);
        assert_eq!(dsp.pipe_read(DspPipe::Audio, 4), []);
        assert_eq!((dsp.pipe_readable(DspPipe::Binary), dsp.recv(3), dsp.recv_ready(3)), (0, 0, false));
        ticks(&mut dsp, 2);
        // It only sleeps.
        dsp.load_component(&component(1, &[(0, 0, words(&[0x57F0]))]));
        assert!(!dsp.is_loaded() && dsp.worker.is_none());
        dsp.load_component(&firmware());
        assert!(dsp.is_loaded());
    }
}

#[test]
fn a_pipe_that_makes_no_sense_is_left_alone() {
    let mut dsp = lle(false);
    dsp.load_component(&firmware());
    let set = |status: [u16; 4], slot: usize| {
        let at = DATA_WORDS as usize * 2 + PIPES + slot * 10;
        dsp.dsp.lock().peripherals.ram.write_bytes(at, &words(&status));
    };
    for status in [[0xFFFF, 0, 0, 1], [0, 0x10, 0x20, 0x21], [0, 0x10, 0x8010, 0x10], [0, 0xFFFF, 0x7FFF, 0xFFFE]] {
        set(status, 2);
        set(status, 3);
    }
    let mut rng = Rng(1);
    for _ in 0..2000 {
        let status = [rng.word(), rng.word() >> rng.below(16), rng.word(), rng.word()];
        let ram = &dsp.dsp.lock().peripherals.ram;
        for slot in 2..4 {
            ram.write_bytes(DATA_WORDS as usize * 2 + PIPES + slot * 10, &words(&status));
        }
        let read = PipeStatus::load(ram, PIPES as u16 / 2, 2).unwrap().take(ram, PIPES as u16 / 2, 0x100);
        let written = PipeStatus::load(ram, PIPES as u16 / 2, 3).unwrap().put(ram, PIPES as u16 / 2, &[0; 0x100]);
        assert!(read.len() <= 0x100 && written <= 0x100);
        // The table may have been written over.
        ram.write_bytes(DATA_WORDS as usize * 2 + PIPES + 28, &[2]);
        ram.write_bytes(DATA_WORDS as usize * 2 + PIPES + 38, &[3]);
    }
    assert!(dsp.pipe_readable(DspPipe::Debug) <= 0x7FFF);
}

/// Save, go on, go back, go on: the second time is as the first. That is what Run-Ahead does.
#[test]
fn a_state_goes_on_where_it_was_saved() {
    for multithreaded in [false, true] {
        let mut dsp = lle(multithreaded);
        dsp.load_component(&firmware());
        dsp.pipe_write(DspPipe::Audio, &[1, 2, 3]);
        if multithreaded {
            // The slice under way ends before anything is saved
            ticks(&mut dsp, 1);
        }
        dsp.set_run_ahead(false, 1);
        assert!(dsp.worker.is_none());
        let memory = dsp.dsp.lock().peripherals.ram.memory.clone();
        let save = |dsp: &DspLle| {
            let mut state = Vec::new();
            dsp.save(&mut StateWriter::new(&mut state, StateMode::RunAhead));
            let mut ram = vec![0; 0x80000];
            dsp.dsp.lock().peripherals.ram.read_bytes(0, &mut ram);
            (state, ram)
        };
        let run = |dsp: &mut DspLle| {
            dsp.pipe_write(DspPipe::Dma, &[9; 7]);
            ticks(dsp, 5);
            (save(dsp), events(dsp))
        };
        let (state, ram) = save(&dsp);
        let first = run(&mut dsp);
        assert!(!first.1.is_empty());
        memory.write_phys(PAddr(cal3ds_api::regions::DSP_RAM_PADDR), &ram);
        dsp.load(&mut StateReader::new(&state, StateMode::RunAhead)).unwrap();
        assert!(run(&mut dsp) == first);

        dsp.set_run_ahead(false, 0);
        ticks(&mut dsp, 1);
        assert_eq!(dsp.worker.is_some(), multithreaded);
        ticks(&mut dsp, 3);

        for len in [0, 20, state.len() / 2, state.len() - 1] {
            assert!(dsp.load(&mut StateReader::new(&state[..len], StateMode::RunAhead)).is_err());
            assert!(!dsp.is_loaded());
            ticks(&mut dsp, 1);
        }
    }
}

/// While this is off, a state may replace guest memory, and a movie has to go the same way each time.
#[test]
fn no_thread_runs_while_nothing_may_be_ahead() {
    let mut dsp = lle(true);
    dsp.load_component(&firmware());
    dsp.allow_mix_ahead(false);
    assert!(dsp.worker.is_none());
    ticks(&mut dsp, 2);
    dsp.set_run_ahead(false, 0);
    ticks(&mut dsp, 1);
    assert!(dsp.worker.is_none());
    dsp.unload_component();
    dsp.load_component(&firmware());
    assert!(dsp.is_loaded() && dsp.worker.is_none());
    dsp.allow_mix_ahead(true);
    ticks(&mut dsp, 1);
    assert!(dsp.worker.is_some());
}

/// Guest memory is saved after the DSP, so nothing may write it then.
#[test]
fn the_thread_waits_after_a_save() {
    let mut dsp = lle(true);
    // Counts in data memory for ever: add 1, a0; mov a0l, [0x1000]; br 0x20
    let mut program = vec![0u16; 0x30];
    program[..2].copy_from_slice(&[0x4180, 0x18]);
    let start = [0x5E1A, 1, 0xD4BC, 0x80C0, 0xD4BC, 0x80C4, 0xD4BC, 0x80C8];
    program[0x18..0x20].copy_from_slice(&start);
    program[0x20..0x26].copy_from_slice(&[0x86C0, 1, 0xD4BC, 0x1000, 0x4180, 0x20]);
    dsp.load_component(&component(0, &[(0, 0, words(&program))]));
    assert!(dsp.is_loaded());
    ticks(&mut dsp, 1);
    dsp.save(&mut StateWriter::new(&mut Vec::new(), StateMode::SaveState));
    let count = data_word(&dsp, 0x2000);
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert_eq!(data_word(&dsp, 0x2000), count);
    ticks(&mut dsp, 2);
    assert_ne!(data_word(&dsp, 0x2000), count);
}

/// The two sides of the memory of the DSP: the game writes a word while the DSP runs on its thread.
#[test]
fn the_thread_leaves_the_lock_to_others() {
    let mut dsp = lle(true);
    dsp.load_component(&firmware());
    for round in 0..200u32 {
        dsp.pipe_write(DspPipe::Audio, &[round as u8]);
        let mut told = Vec::new();
        for _ in 0..50 {
            dsp.tick(1.0);
            dsp.take_events(&mut told);
            if !told.is_empty() {
                break;
            }
        }
        assert_eq!(told, [AUDIO_OUT], "round {round}");
        // What the firmware would do with the data
        let write = pointers(&dsp, 5)[1];
        let at = DATA_WORDS as usize * 2 + PIPES + 5 * 10 + 4;
        dsp.dsp.lock().peripherals.ram.write_bytes(at, &write.to_le_bytes());
    }
}

/// `DSP LLE Sanity` and `DSP LLE vs HLE` of azahar-rf, as far as the pipes go. The firmware is `rom:/sound/dspaudio.cdc` of
/// Pokemon X and Y: `DSP_FIRMWARE=<file> cargo test -p cal3ds-audio real_firmware -- --ignored`.
#[test]
#[ignore = "needs the firmware of a game"]
fn the_real_firmware_answers_as_hle_does() {
    let file = std::fs::read(std::env::var("DSP_FIRMWARE").unwrap()).unwrap();
    // Decode AAC, initialize; values of Pokemon X
    let mut request = [0u8; 32];
    for (at, value) in [(0, 1), (4, 3), (8, 1), (12, u32::MAX), (16, 1), (24, 1), (28, 0x20u32)] {
        request[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    for multithreaded in [false, true] {
        for (pipe, message) in [(DspPipe::Audio, &[0; 4][..]), (DspPipe::Binary, &request)] {
            let settings = Settings { output_type: SinkType::Null, ..Settings::default() };
            let output = Output::new(&settings, Arc::new(Pacing::default()));
            let mut hle = crate::dsp_hle::DspHle::new(memory(), output);
            hle.pipe_write(pipe, message);
            let mut dsp = lle(multithreaded);
            dsp.load_component(&file);
            assert!(dsp.is_loaded());
            dsp.pipe_write(pipe, message);
            dsp.set_semaphore(0x4000);
            for _ in 0..10000 {
                if dsp.pipe_readable(pipe) != 0 {
                    break;
                }
                dsp.tick(1.0);
            }
            assert_eq!(dsp.pipe_read(pipe, 32), hle.pipe_read(pipe, 32));
        }
    }
}
