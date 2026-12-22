// SPDX-License-Identifier: GPL-3.0-or-later
//! Tests of the Teak core, most of them against the C++ (`oracle.cpp`).

use super::registers::{Registers, sign_extend};
use super::*;
use cal3ds_api::StateMode;
use std::collections::HashMap;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[derive(Clone, Copy, Default)]
struct Hash(u64);
impl Hash {
    fn add(&mut self, value: u64) {
        self.0 = (self.0 ^ value).wrapping_mul(0x100_0000_01B3);
        self.0 ^= self.0 >> 32;
    }
}

const DATA: u32 = 0x8000_0000;

/// Memory as in the oracle: an address has a random value until it is written. All accesses are hashed.
/// A timer raises an interrupt.
#[derive(Default)]
struct TestBus {
    seed: u64,
    log: Hash,
    written: HashMap<u32, u16>,
    interrupts: TeakInterrupts,
    counter: u64,
    period: u64,
    /// 0 to 2: `int0` to `int2`. 3 and 4: vectored, 4 with a context switch.
    line: u64,
    /// Ticks, also skipped ones.
    cycles: u64,
}
impl TestBus {
    fn peek(&self, key: u32) -> u16 {
        self.written.get(&key).copied().unwrap_or_else(|| {
            let v = Rng(self.seed ^ key as u64).next();
            if v >> 62 == 0 { (v % 4) as u16 } else { v as u16 }
        })
    }
    fn signal(&mut self) {
        match self.line {
            line @ 0..3 => self.interrupts.lines |= 1 << line,
            line => self.interrupts.vectored = Some((6, line == 4)),
        }
    }
}
/// `program_read` has to be `&self`, so reads of the program are hashed through this.
struct Logged(std::cell::RefCell<TestBus>);
impl TeakBus for Logged {
    fn program_read(&self, address: u32) -> u16 {
        let mut bus = self.0.borrow_mut();
        bus.log.add(address as u64 | 1 << 32);
        bus.peek(address)
    }
    fn program_write(&mut self, address: u32, value: u16) {
        let bus = self.0.get_mut();
        bus.log.add(address as u64 | (value as u64) << 40 | 2 << 32);
        bus.written.insert(address, value);
    }
    fn data_read(&mut self, address: u16) -> u16 {
        let bus = self.0.get_mut();
        bus.log.add(address as u64 | 3 << 32);
        bus.peek(address as u32 | DATA)
    }
    fn data_write(&mut self, address: u16, value: u16) {
        let bus = self.0.get_mut();
        bus.log.add(address as u64 | (value as u64) << 40 | 4 << 32);
        bus.written.insert(address as u32 | DATA, value);
    }
    fn tick(&mut self) {
        let bus = self.0.get_mut();
        bus.cycles += 1;
        if bus.counter != 0 {
            bus.counter -= 1;
            if bus.counter == 0 {
                bus.counter = bus.period;
                bus.signal();
            }
        }
    }
    fn skip(&mut self, max: u64) -> u64 {
        let bus = self.0.get_mut();
        let skipped = if bus.counter != 0 { max.min(bus.counter - 1) } else { max };
        bus.counter = bus.counter.saturating_sub(skipped);
        bus.cycles += skipped;
        skipped
    }
    fn take_interrupts(&mut self) -> TeakInterrupts {
        std::mem::take(&mut self.0.get_mut().interrupts)
    }
}
impl Logged {
    fn new(bus: TestBus) -> Self {
        Self(bus.into())
    }
    fn bus(&mut self) -> &mut TestBus {
        self.0.get_mut()
    }
}

/// Register contents by what is in them.
#[derive(Clone, Copy)]
enum Kind {
    Bits(u32),
    Word,
    Acc,
    Long,
    Pc,
    Modulus,
    Loops,
    Rare,
    Page,
}
use Kind::*;

fn random(rng: &mut Rng, kind: Kind) -> u64 {
    const EDGES: [u64; 11] = [
        0,
        1,
        !0,
        0x7FFF_FFFF,
        0x8000_0000,
        0xFFFF_FFFF_8000_0000,
        0xFFFF_FF80_0000_0000,
        0x7F_FFFF_FFFF,
        0x8000,
        0xFFFF,
        0x7FFF_8000,
    ];
    let how = rng.next();
    let v = rng.next();
    match (kind, how % 4) {
        (Bits(n), _) => v & ((1 << n) - 1),
        (Word, 0) => v % 4,
        (Word, 1) => 0xFFFF - v % 4,
        (Word, _) => v & 0xFFFF,
        (Acc, 0) => EDGES[(v % 11) as usize],
        (Acc, n) => sign_extend(v, [40, 32, 16][n as usize - 1]),
        (Long, 0) => EDGES[(v % 11) as usize] as u32 as u64,
        (Long, _) => v as u32 as u64,
        (Pc, _) => v & 0x3_FFFF,
        (Modulus, _) => match how % 3 {
            0 => (1 << (v % 10)) - 1,
            1 => v % 8,
            _ => v & 0x1FF,
        },
        (Loops, n) => (v % 5) * (n % 2),
        (Rare, _) => (v & 1) * how.is_multiple_of(8) as u64,
        (Page, n) => (v & 15) * (n == 0) as u64,
    }
}

/// All registers without the shadows of the C++ that are private.
fn visit(r: &mut Registers, mut f: impl FnMut(Kind, u64) -> u64) {
    macro_rules! v {
        ($($place:expr => $kind:expr),+ $(,)?) => { $($place = f($kind, $place as u64) as _;)+ };
    }
    macro_rules! a {
        ($($array:expr => $kind:expr),+ $(,)?) => { $(for x in &mut $array { *x = f($kind, *x as u64) as _; })+ };
    }
    a!(r.acc => Acc, r.acc_shadow => Acc);
    v!(r.pc => Pc);
    a!(r.p => Long);
    for block in &mut r.block_repeat {
        v!(block.start => Pc, block.end => Pc, block.lc => Word);
    }
    v!(r.prpage => Page, r.cpc => Bits(1), r.repc => Word, r.repc_shadow => Word, r.rep => Rare, r.crep => Bits(1));
    v!(r.bcn => Loops, r.lp => Bits(1), r.ccnta => Bits(1), r.sv => Word);
    let x = &mut r.flags;
    v!(x.zero => Bits(1), x.minus => Bits(1), x.normalized => Bits(1), x.overflow => Bits(1), x.extension => Bits(1));
    v!(x.carry0 => Bits(1), x.carry1 => Bits(1), x.limit => Bits(1), x.overflow_latch => Bits(1), x.rn_zero => Bits(1));
    let x = &mut r.modes;
    v!(x.pcmhi => Bits(2), x.sat => Bits(1), x.sata => Bits(1), x.hwm => Bits(2), x.s => Bits(1));
    a!(x.ps => Bits(2));
    v!(x.page => Bits(8), x.stp16 => Bits(1), x.cmd => Bits(1));
    a!(x.m => Bits(1), x.br => Rare, x.im => Bits(1));
    v!(x.imv => Bits(1), x.epi => Rare, x.epj => Rare);
    a!(r.vtr => Word, r.x => Word, r.y => Word, r.pe => Bits(1));
    v!(r.p0h_cbs => Word);
    a!(r.r => Word);
    v!(r.mixp => Word, r.sp => Word);
    v!(r.stepi => Bits(7), r.stepj => Bits(7), r.modi => Modulus, r.modj => Modulus);
    v!(r.stepi0 => Word, r.stepj0 => Word);
    let x = &mut r.bank;
    v!(x.r0 => Word, x.r1 => Word, x.r4 => Word, x.r7 => Word, x.stepi => Bits(7), x.stepj => Bits(7));
    v!(x.modi => Modulus, x.modj => Modulus, x.stepi0 => Word, x.stepj0 => Word);
    for x in &mut r.ar {
        v!(x.rn => Bits(3), x.step => Bits(3), x.offset => Bits(2));
    }
    for x in &mut r.arp {
        v!(x.rni => Bits(2), x.rnj => Bits(2), x.stepi => Bits(3), x.stepj => Bits(3));
        v!(x.offseti => Bits(2), x.offsetj => Bits(2));
    }
    a!(r.ip => Rare);
    v!(r.ipv => Rare);
    a!(r.ic => Bits(1));
    v!(r.nimc => Bits(1), r.ie => Rare);
    a!(r.ou => Bits(1), r.iu => Bits(1), r.ext => Word);
}

fn randomize(r: &mut Registers, rng: &mut Rng) {
    visit(r, |kind, _| random(rng, kind));
    r.flags_shadow = r.flags;
    r.swap_modes();
    visit(r, |kind, _| random(rng, kind));
    r.lp = (r.bcn != 0) as u16;
    if r.lp != 0 && rng.below(4) == 0 {
        r.innermost().end = r.pc;
    }
}

fn add_state(hash: &mut Hash, mut r: Registers) {
    let mut add = |_, value| {
        hash.add(value);
        value
    };
    visit(&mut r, &mut add);
    r.swap_modes();
    r.flags = r.flags_shadow;
    visit(&mut r, &mut add);
}

/// What a case gives that the C++ refuses.
const REFUSED: u64 = 0xFA17;

fn one_case(op: u16, number: u32) -> (Teak, Logged) {
    let mut rng = Rng((op as u64) << 32 | number as u64);
    let mut bus = TestBus { seed: rng.next(), ..Default::default() };
    let mut teak = Teak::new();
    randomize(&mut teak.registers, &mut rng);
    bus.written.insert(teak.registers.pc | (teak.registers.prpage as u32) << 18, op);
    let signals = rng.next();
    if signals.is_multiple_of(4) {
        bus.interrupts.lines = 1 << (signals / 4 % 3);
    }
    if (signals / 16).is_multiple_of(4) {
        bus.interrupts.vectored = Some(((signals / 64 % 0x4_0000) as u32, signals >> 40 & 1 != 0));
    }
    let mut bus = Logged::new(bus);
    teak.run(&mut bus, 1);
    (teak, bus)
}

/// Lines of the oracle: hash, number of opcodes, refused cases, name.
fn oracle() -> Vec<(u64, usize, u32, &'static str)> {
    include_str!("oracle.txt")
        .lines()
        .map(|line| {
            let mut words = line.split(' ');
            let mut word = || words.next().unwrap();
            (u64::from_str_radix(word(), 16).unwrap(), word().parse().unwrap(), word().parse().unwrap(), word())
        })
        .collect()
}

#[test]
fn every_opcode_does_what_the_cpp_does() {
    let oracle = oracle();
    let instructions = &oracle[..oracle.len() - 1];
    let mut opcodes = vec![Vec::new(); instructions.len()];
    for op in 0..=0xFFFF {
        let id = decoder::decode_table()[op as usize].id();
        opcodes[id.unwrap_or(instructions.len() - 1)].push(op);
    }
    let mut wrong = Vec::new();
    for (id, (&(want, count, want_refused, name), opcodes)) in instructions.iter().zip(&opcodes).enumerate() {
        assert_eq!(opcodes.len(), count, "opcodes of {id} {name}");
        let mut hash = Hash::default();
        let mut refused = 0;
        for &op in opcodes {
            for number in 0..1 + 512 / count as u32 {
                let (teak, mut bus) = one_case(op, number);
                hash.add(if teak.faults != 0 {
                    refused += 1;
                    REFUSED
                } else {
                    let mut hash = bus.bus().log;
                    add_state(&mut hash, teak.registers);
                    hash.0
                });
            }
        }
        if (hash.0, refused) != (want, want_refused) {
            wrong.push(format!("{id} {name} {:04x}, {refused} refused, not {want_refused}", opcodes[0]));
        }
    }
    assert!(wrong.is_empty(), "{} instructions differ:\n{}", wrong.len(), wrong.join("\n"));
}

/// For a difference: `TEAK_CASE="94c0 0" cargo test ... dump -- --ignored --nocapture`, against
/// `./oracle 94c0 0`.
#[test]
#[ignore = "prints one case"]
fn dump() {
    let case = std::env::var("TEAK_CASE").unwrap();
    let (op, number) = case.split_once(' ').unwrap();
    let (mut teak, mut bus) = one_case(u16::from_str_radix(op, 16).unwrap(), number.parse().unwrap());
    visit(&mut teak.registers, |_, value| {
        println!("{value:x}");
        value
    });
    println!("log {:x}\nfaults {:x}", bus.bus().log.0, teak.faults);
}

/// Jumps, repeats and interrupts over many cycles.
fn one_program(number: u32) -> u64 {
    let mut rng = Rng(0xABCD_EF00_0000_0000 | number as u64);
    let mut bus = TestBus { seed: rng.next(), ..Default::default() };
    let code = &mut bus.written;
    for i in 0..0x1000 {
        code.insert(i, if i % 2 != 0 { 0x0100 } else { 0x4180 });
    }
    for vector in [6, 14, 22] {
        code.insert(vector, 0x77D0);
        code.insert(vector + 1, if !number.is_multiple_of(2) { 0x45C0 } else { 0x45D0 });
    }
    let mut at = 0x100;
    while at < 0x140 {
        let kind = rng.below(20);
        let v = rng.next();
        let pick = |a: u64, b: u64| if !v.is_multiple_of(2) { a } else { b };
        let (op, extra) = match kind {
            0 => (0x0C00 | (v % 4), None),
            1 | 2 => (0x5C00 | (v % 4), Some(at as u64 + 1 + v / 4 % 6)),
            3 => (0x57F0 | (v % 16), None),
            4 => (0x5000 | (v / 16 % 4) << 4 | (v % 16), None),
            5 => (0x4380, None),
            6 => (0x0080 | (v % 32), None),
            7 => (0xC000 | (v % 0x2000), None),
            8 => (0x41C0, Some(0x100 + v % 64)),
            9 => (0x4580 | (v % 16), None),
            10 => (pick(0xD380, 0xD390), None),
            11 => (pick(0x9468, 0x5F48), None),
            12 => (if !v.is_multiple_of(4) { 0 } else { 0xD3C0 }, None),
            _ => (pick(0x67D0, 0x77D0), None),
        };
        code.insert(at, op as u16);
        if let Some(extra) = extra
            && at + 1 < 0x140
        {
            at += 1;
            code.insert(at, extra as u16);
        }
        at += 1;
    }
    bus.period = 1 + rng.below(60);
    bus.counter = bus.period;
    bus.line = rng.below(5);
    let mut bus = Logged::new(bus);

    let mut teak = Teak::new();
    let r = &mut teak.registers;
    r.pc = 0x100;
    r.sp = 0x8000;
    r.ie = 1;
    r.modes.im = [1; 3];
    r.modes.imv = 1;
    r.ic[number as usize % 3] = number.is_multiple_of(2) as u16;
    r.crep = rng.below(2) as u16;
    r.ccnta = rng.below(2) as u16;
    let mut hash = Hash::default();
    for _ in 0..40 {
        teak.run(&mut bus, rng.below(30) as u32);
        if teak.faults != 0 {
            hash.add(REFUSED);
            break;
        }
        hash.add(bus.bus().log.0);
        hash.add(bus.bus().counter);
        add_state(&mut hash, teak.registers);
    }
    hash.0
}

#[test]
fn programs_run_as_on_the_cpp() {
    let mut hash = Hash::default();
    for number in 0..3000 {
        hash.add(one_program(number));
    }
    assert_eq!(hash.0, oracle().last().unwrap().0);
}

/// `tests/interpreter.cpp` of Teakra, "Cycle accuracy". `int0` comes 7 cycles after the start.
fn cycle_test(entry: u16, cycles: &[u32]) -> Vec<(u64, u64)> {
    let mut bus = TestBus { counter: 7, ..Default::default() };
    let code = &mut bus.written;
    code.insert(0, 0x4180); // br (reset vector)
    code.insert(1, entry);
    code.insert(6, 0x4180); // br 0x2000 (int0 vector)
    code.insert(7, 0x2000);
    for i in 0..16 {
        code.insert(0x1000 + i, 0x67D0); // inc a0
        code.insert(0x2000 + i, 0x77D0); // inc a1
    }
    code.insert(0x1010, 0x57F0); // brr -1
    let mut bus = Logged::new(bus);
    let mut teak = Teak::new();
    teak.registers.ie = 1;
    teak.registers.modes.im[0] = 1;
    let mut result = Vec::new();
    for &cycles in cycles {
        teak.run(&mut bus, cycles);
        result.push((teak.registers.acc[0], teak.registers.acc[1]));
    }
    assert_eq!(bus.bus().cycles, cycles.iter().sum::<u32>() as u64);
    result
}

#[test]
fn interrupts_are_cycle_accurate() {
    // Simple counting, and with an interrupt.
    assert_eq!(cycle_test(0x1000, &[1 + 5]), [(5, 0)]);
    assert_eq!(cycle_test(0x1000, &[1 + 7 + 1 + 3]), [(7, 3)]);
    // Counting, then idle, then the interrupt.
    assert_eq!(cycle_test(0x100D, &[1 + 6, 1 + 1 + 2]), [(3, 0), (3, 2)]);
    assert_eq!(cycle_test(0x100D, &[1 + 7, 3]), [(3, 0), (3, 2)]);
    assert_eq!(cycle_test(0x100D, &[1 + 7 + 1 + 2]), [(3, 2)]);
    // Only idle.
    assert_eq!(cycle_test(0x1010, &[1 + 7 + 1 + 2]), [(0, 2)]);
    assert_eq!(cycle_test(0x1010, &[1 + 7, 1 + 2]), [(0, 0), (0, 2)]);
    assert_eq!(cycle_test(0x1010, &[1 + 6, 1, 1 + 2]), [(0, 0), (0, 0), (0, 2)]);
    assert_eq!(cycle_test(0x1010, &[1 + 6, 1 + 1 + 2]), [(0, 0), (0, 2)]);
}

/// Data writes signal a vectored interrupt with the written value as address, like a trigger register of
/// the interrupt controller.
#[test]
fn a_new_vector_replaces_the_one_that_waits() {
    struct Trigger(Vec<u16>, TeakInterrupts);
    impl TeakBus for Trigger {
        fn program_read(&self, address: u32) -> u16 {
            self.0.get(address as usize).copied().unwrap_or(0)
        }
        fn program_write(&mut self, _: u32, _: u16) {}
        fn data_read(&mut self, _: u16) -> u16 {
            0
        }
        fn data_write(&mut self, _: u16, value: u16) {
            if value >= 0x100 {
                self.1.vectored = Some((value as u32, false));
            }
        }
        fn tick(&mut self) {}
        fn skip(&mut self, max: u64) -> u64 {
            max
        }
        fn take_interrupts(&mut self) -> TeakInterrupts {
            std::mem::take(&mut self.1)
        }
    }
    // push 0x0200
    let mut bus = Trigger(vec![0x5F40, 0x0200], TeakInterrupts { lines: 0, vectored: Some((0x100, true)) });
    let mut teak = Teak::new();
    teak.registers.ie = 1;
    teak.registers.modes.imv = 1;
    teak.registers.repc = 5;
    teak.run(&mut bus, 1);
    assert_eq!((teak.pc(), teak.registers.ipv), (0x200, 0));
    assert!(teak.pending.vectored, "the second signal still waits");
    teak.run(&mut bus, 1);
    assert_eq!((teak.pc(), teak.registers.ipv), (0x201, 1));
}

#[test]
fn a_broken_program_does_not_stop_the_emulator() {
    for number in 0..200 {
        let mut rng = Rng(number);
        let mut bus =
            Logged::new(TestBus { seed: rng.next(), counter: 9, period: 9, line: number % 5, ..Default::default() });
        let mut teak = Teak::new();
        randomize(&mut teak.registers, &mut rng);
        teak.run(&mut bus, 2000);
        assert_eq!(bus.bus().cycles, 2000);
        assert!(teak.registers.is_valid());
    }
}

/// A state file can hold values that the core itself never makes.
#[test]
fn any_registers_that_pass_the_check_are_safe() {
    for number in 0..300 {
        let mut rng = Rng(number << 32);
        let mut teak = Teak::new();
        for word in bytemuck::cast_slice_mut::<_, u16>(std::slice::from_mut(&mut teak.registers)) {
            *word = rng.next() as u16;
        }
        let r = &mut teak.registers;
        r.bcn %= 5;
        r.lp = (r.bcn != 0) as u16;
        for block in &mut r.block_repeat {
            block.end &= 0x3_FFFF;
            block.lc &= 0xFFFF;
        }
        assert!(r.is_valid());
        let mut bus =
            Logged::new(TestBus { seed: rng.next(), counter: 9, period: 9, line: number % 5, ..Default::default() });
        teak.run(&mut bus, 1000);
        assert!(teak.registers.is_valid());
    }
}

#[test]
fn a_state_goes_on_where_it_was_saved() {
    let mut bus = Logged::new(TestBus { seed: 3, counter: 5, period: 5, ..Default::default() });
    let mut teak = Teak::new();
    randomize(&mut teak.registers, &mut Rng(1));
    teak.pending = Pending { lines: 5, vectored: true, address: 0x1234, switches_context: true };
    let mut data = Vec::new();
    teak.save(&mut StateWriter::new(&mut data, StateMode::SaveState));

    let mut copy = Teak::new();
    copy.load(&mut StateReader::new(&data, StateMode::SaveState)).unwrap();
    let mut copy_bus = Logged::new(TestBus { seed: 3, counter: 5, period: 5, ..Default::default() });
    teak.run(&mut bus, 300);
    copy.run(&mut copy_bus, 300);
    assert!(teak.registers == copy.registers);
    assert_eq!(bus.bus().log.0, copy_bus.bus().log.0);

    assert_eq!(copy.load(&mut StateReader::new(&data[..40], StateMode::SaveState)), Err(StateError::Truncated));
    teak.registers.bcn = 9;
    data.clear();
    teak.save(&mut StateWriter::new(&mut data, StateMode::SaveState));
    let result = copy.load(&mut StateReader::new(&data, StateMode::SaveState));
    assert!(matches!(result, Err(StateError::Invalid(_))));
}

#[test]
fn reset_restores_the_registers() {
    let mut teak = Teak::new();
    randomize(&mut teak.registers, &mut Rng(2));
    teak.reset();
    assert!(teak.registers == Registers::default());
    // `programs_run_as_on_the_cpp` compares the rest.
    let r = &teak.registers;
    assert_eq!([r.mod0(), r.mod1(), r.mod2(), r.mod3()], [0x0006, 0x2000, 0, 0xE000]);
    assert_eq!([r.ar(0), r.ar(1)], [0x1 << 5 | 4 | 1 << 3 | 4 << 10, 5 << 5 | 2 << 8 | 3 | 6 << 10 | 2 << 13]);
}
