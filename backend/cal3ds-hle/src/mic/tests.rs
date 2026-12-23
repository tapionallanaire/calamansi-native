// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::services::testing::Rig;
use cal3ds_api::host::{Host, HostEvent, InputState};
use cal3ds_api::settings::InputType;
use cal3ds_api::{Settings, StateMode, VAddr};
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{copy_handles, header, mapped_buffer};
use cal3ds_kernel::objects::Event;
use cal3ds_kernel::process::{RegionId, perm};
use parking_lot::Mutex;
use std::sync::Arc;

/// Hears 1, 2, 3 and so on, `count` of them at a time.
#[derive(Default)]
struct TestHost {
    heard: Mutex<i16>,
    count: usize,
    rates: Mutex<Vec<u32>>,
}
impl Host for TestHost {
    fn input(&self) -> InputState {
        InputState::default()
    }
    fn event(&self, _: HostEvent) {}
    fn microphone(&self, rate: u32, out: &mut [i16]) -> usize {
        self.rates.lock().push(rate);
        let mut heard = self.heard.lock();
        for sample in &mut out[..self.count] {
            *heard += 1;
            *sample = *heard;
        }
        self.count
    }
}

struct Console {
    rig: Rig,
    host: Arc<TestHost>,
    session: KRef,
    memory: KRef,
}

const SIZE: u32 = 0x1000;

impl Console {
    /// The game has shared `size` bytes.
    fn new(count: usize, size: u32) -> Self {
        let mut rig = Rig::new();
        let host = Arc::new(TestHost { count, ..TestHost::default() });
        rig.m.host = host.clone();
        install::<Mic>(&mut rig.m);
        let session = rig.connect("mic:u").unwrap();
        let rw = perm::READ | perm::WRITE;
        let kernel = &mut rig.m.kernel;
        let memory = kernel.create_shared_memory(None, SIZE, rw, rw, VAddr(0), RegionId::Base, "test").unwrap();
        kernel.write_shared(memory.id(), 0, &[0xEE; SIZE as usize]);
        let mut console = Self { rig, host, session, memory };
        console.map(size);
        console
    }
    fn map(&mut self, size: u32) {
        let handle = self.rig.give(&self.memory);
        self.set(1, &[header(1, 1, 2), size, copy_handles(1), handle]);
    }
    fn set(&mut self, id: u16, command: &[u32]) {
        assert_eq!(self.rig.call(&self.session, command)[..2], [header(id, 1, 0), 0]);
    }
    fn get(&mut self, id: u16) -> u32 {
        let reply = self.rig.call(&self.session, &[header(id, 0, 0)]);
        assert_eq!(reply[..2], [header(id, 2, 0), 0]);
        reply[2]
    }
    fn start(&mut self, encoding: u32, rate: u32, start: u32, size: u32, looped: bool) {
        self.set(3, &[header(3, 5, 0), encoding, rate, start, size, looped.into()]);
    }
    fn stop(&mut self) {
        self.set(5, &[header(5, 0, 0)]);
    }
    fn mic<R>(&mut self, f: impl FnOnce(&mut Mic, &mut Machine) -> R) -> R {
        self.rig.m.with::<Mic, _>(f).unwrap()
    }
    /// So many updates, from the last one on.
    fn updates(&mut self, count: usize) {
        for _ in 0..count {
            let left = self.mic(|mic, m| m.timing.time_left(mic.update, 0)).expect("does not sample");
            self.rig.reply_after(cal3ds_kernel::timing::cycles_to_ns(left) as i64 + 10);
        }
    }
    fn read(&self) -> Vec<u8> {
        let mut out = vec![0; SIZE as usize];
        self.rig.m.kernel.read_shared(self.memory.id(), 0, &mut out);
        out
    }
    fn word(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.read()[at..at + 4].try_into().unwrap())
    }
    fn save(&mut self) -> Vec<u8> {
        let mut state = Vec::new();
        let mut w = StateWriter::new(&mut state, StateMode::RunAhead);
        self.rig.m.kernel.save(&mut w);
        self.rig.m.timing.save(&mut w);
        self.mic(|mic, _| mic.save(&mut w));
        state
    }
    fn load(&mut self, state: &[u8]) {
        let mut r = StateReader::new(state, StateMode::RunAhead);
        self.rig.m.kernel.load(&mut r).unwrap();
        self.rig.m.timing.load(&mut r).unwrap();
        self.mic(|mic, m| {
            mic.load(&mut r).unwrap();
            mic.loaded(m);
        });
    }
    /// Another input from now on, for whoever opens one.
    fn choose(&mut self, input_type: InputType) {
        self.rig.m.settings = Arc::new(Settings { input_type, ..Settings::default() });
    }
}

fn halves(bytes: &[u8]) -> Vec<i16> {
    bytes.chunks(2).map(|half| i16::from_le_bytes(half.try_into().unwrap())).collect()
}

#[test]
fn a_pause_lets_go_of_the_microphone() {
    let mut console = Console::new(7, 0x800);
    let listens = |console: &mut Console| {
        console.mic(|mic, _| mic.device.as_ref().is_some_and(|(device, _)| device.is_sampling()))
    };
    let pause = |console: &mut Console, on| console.mic(|mic, m| mic.pause(m, on));
    pause(&mut console, true); // nobody listens
    pause(&mut console, false);
    assert!(!listens(&mut console));
    console.start(3, 1, 16, 20, true);
    pause(&mut console, true);
    assert!(!listens(&mut console));
    pause(&mut console, false);
    assert!(listens(&mut console));
}

#[test]
fn the_buffer_goes_round() {
    // Seven samples a time in a buffer of ten, 16 bytes from the start.
    let mut console = Console::new(7, 0x800);
    console.start(3, 1, 16, 20, true);
    assert_eq!(console.get(6), 1);
    console.updates(1);
    let memory = console.read();
    assert_eq!(halves(&memory[16..30]), [1, 2, 3, 4, 5, 6, 7]);
    // The position is counted from the start of the buffer, in the last word of what is shared.
    assert_eq!(console.word(0x7FC), 14);
    console.updates(1);
    assert_eq!(halves(&console.read()[16..36]), [11, 12, 13, 14, 5, 6, 7, 8, 9, 10]);
    assert_eq!(console.word(0x7FC), 8);
    // At the end it is 0 at once.
    console.updates(8);
    assert_eq!((console.word(0x7FC), halves(&console.read()[16..18])), (0, vec![61]));
    let memory = console.read();
    let others = [&memory[..16], &memory[36..0x7FC], &memory[0x800..]];
    assert!(others.iter().all(|part| part.iter().all(|byte| *byte == 0xEE)));

    console.stop();
    assert_eq!(console.get(6), 0);
    let heard = *console.host.heard.lock();
    console.rig.reply_after(20_000_000);
    assert_eq!((*console.host.heard.lock(), console.read()), (heard, memory));
}

#[test]
fn once_through_it_stays_at_the_end() {
    let mut console = Console::new(7, SIZE);
    console.start(3, 1, 4, 20, false);
    console.updates(2);
    let memory = console.read();
    assert_eq!((halves(&memory[4..24]), console.word(0xFFC)), ((1..=10).collect(), 20));
    console.updates(3);
    assert_eq!(console.read(), memory);
    // It still samples, and the event for a full buffer is never signalled.
    assert_eq!(console.get(6), 1);
    let reply = console.rig.call(&console.session, &[header(7, 0, 0)]);
    assert_eq!(reply[..3], [header(7, 1, 2), 0, copy_handles(1)]);
    let event = console.rig.m.kernel.resolve(console.rig.process, reply[3]).unwrap().id();
    assert!(!console.rig.m.kernel.get::<Event>(event).unwrap().signalled);
}

#[test]
fn encodings() {
    for (encoding, first) in [(0, vec![0x80, 0x80]), (1, vec![1, 0x80]), (2, vec![0, 0]), (3, vec![1, 0])] {
        let mut console = Console::new(4, SIZE);
        console.start(encoding, 0, 0, 0x100, true);
        console.updates(1);
        assert_eq!(console.read()[..2], first);
        assert_eq!(console.word(0xFFC), if encoding % 2 == 0 { 4 } else { 8 });
    }
}

#[test]
fn every_15_samples() {
    for (rate, hz) in [(0, 32728), (1, 16364), (2, 10909), (3, 8182)] {
        let mut console = Console::new(1, SIZE);
        console.start(2, rate, 0, 0xF00, false);
        let ten_seconds = 10_000_000_000;
        console.rig.reply_after(ten_seconds / 100);
        let updates = console.host.rates.lock().clone();
        assert!(updates.iter().all(|asked| *asked == hz));
        // A tenth of a second.
        let expected = hz as usize / 15 / 10;
        assert!((expected..=expected + 1).contains(&updates.len()), "{} for {hz} Hz", updates.len());
    }
    let mut console = Console::new(1, SIZE);
    console.start(2, 3, 0, 0xF00, false);
    console.set(4, &[header(4, 1, 0), 0]);
    console.updates(2);
    assert_eq!(*console.host.rates.lock(), [32728, 32728]);
}

#[test]
fn a_buffer_that_does_not_fit() {
    // The last word is not for samples.
    let mut console = Console::new(16, 32);
    console.start(2, 0, 8, 0x1000, true);
    console.updates(1);
    let memory = console.read();
    assert_eq!((memory[7], memory[32], console.word(28)), (0xEE, 0xEE, 16));
    console.updates(1);
    assert_eq!(console.word(28), 12);
    for (shared, start, size) in [(32, 28, 16), (32, 40, 16), (32, 0, 0), (32, u32::MAX, 16), (2, 0, 16), (0, 0, 16)] {
        let mut console = Console::new(16, shared);
        for looped in [false, true] {
            console.start(3, 0, start, size, looped);
            console.updates(3);
        }
        let memory = console.read();
        let position = if shared == 32 { 28..32 } else { 0..0 };
        assert!(memory.iter().enumerate().all(|(at, byte)| position.contains(&at) || *byte == 0xEE));
    }
}

#[test]
fn samples_go_on_after_the_memory_is_unmapped() {
    let mut console = Console::new(4, SIZE);
    console.start(3, 0, 0, 0x100, true);
    console.set(2, &[header(2, 0, 0)]);
    console.updates(1);
    assert_eq!(console.word(0xFFC), 8);
    // A handle that is no memory changes nothing.
    let event = console.rig.m.kernel.create_event(Reset::OneShot, "no memory");
    let handle = console.rig.give(&event);
    console.set(1, &[header(1, 1, 2), 0x40, copy_handles(1), handle]);
    console.updates(1);
    assert_eq!(console.word(0xFFC), 16);
}

#[test]
fn without_shared_memory() {
    let mut rig = Rig::new();
    install::<Mic>(&mut rig.m);
    let session = rig.connect("mic:u").unwrap();
    rig.m.settings = Arc::new(Settings { input_type: InputType::Static, ..Settings::default() });
    assert_eq!(rig.call(&session, &[header(3, 5, 0), 0, 0, 0, 0x100, 1])[1], 0);
    let reply = rig.reply_after(10_000_000);
    assert_eq!(reply[1], 0);
}

#[test]
fn settings_come_back() {
    let mut console = Console::new(1, SIZE);
    assert_eq!([0x09, 0x0B, 0x0E].map(|id| console.get(id)), [0, 0, 0]);
    console.set(0x08, &[header(0x08, 1, 0), 0x1234_5699]);
    console.set(0x0A, &[header(0x0A, 1, 0), 1]);
    console.set(0x0D, &[header(0x0D, 1, 0), 1]);
    console.set(0x0F, &[header(0x0F, 1, 0), 1]);
    console.set(0x10, &[header(0x10, 1, 0), 0x0B02_0000]);
    let state = console.save();
    console.set(0x08, &[header(0x08, 1, 0), 0]);
    console.set(0x0A, &[header(0x0A, 1, 0), 0]);
    console.set(0x0D, &[header(0x0D, 1, 0), 0]);
    console.load(&state);
    assert_eq!([0x09, 0x0B, 0x0E].map(|id| console.get(id)), [0x99, 1, 1]);
    assert!(console.mic(|mic, _| mic.allow_shell_closed));

    let filter = console.rig.memory().0;
    let command = [header(0x0C, 1, 2), 0x20, mapped_buffer(0x20, 1), filter];
    let reply = console.rig.call(&console.session, &command);
    assert_eq!(reply[..4], [header(0x0C, 1, 2), 0, mapped_buffer(0x20, 1), filter]);
}

#[test]
fn another_input_while_the_game_samples() {
    let mut console = Console::new(4, SIZE);
    console.start(0, 0, 0, 0x100, true);
    console.updates(1);
    console.choose(InputType::Static);
    console.updates(1);
    assert_eq!(console.word(0xFFC), 8);
    console.mic(|mic, m| mic.reload(m));
    // At the next update: the noise has 16 bytes.
    console.updates(1);
    assert_eq!((console.word(0xFFC), &console.read()[8..12]), (24, &[0xFC, 0xFF, 0xFF, 0xFF][..]));
    console.choose(InputType::Null);
    console.mic(|mic, m| mic.reload(m));
    console.updates(2);
    assert_eq!((console.word(0xFFC), console.get(6)), (24, 1));
}

#[test]
fn a_rollback_keeps_the_open_microphone() {
    let mut console = Console::new(4, SIZE);
    let silent = console.save();
    console.start(3, 0, 0, 0x100, true);
    console.updates(2);
    let sampling = console.save();
    let is_open = |console: &mut Console| {
        console.mic(|mic, _| mic.device.as_ref().is_some_and(|(device, _)| device.is_sampling()))
    };
    // An input that is opened from here on makes noise.
    console.choose(InputType::Static);

    console.updates(3);
    console.load(&sampling);
    assert_eq!(console.mic(|mic, _| mic.position), 16);
    console.updates(1);
    assert_eq!((console.word(0xFFC), halves(&console.read()[16..24])), (24, vec![21, 22, 23, 24]));

    // Other rate and format since then: the device goes back to what the state has.
    console.set(4, &[header(4, 1, 0), 3]);
    console.load(&sampling);
    console.updates(1);
    assert_eq!(console.host.rates.lock().last(), Some(&32728));
    console.start(0, 2, 0, 0x100, true);
    console.load(&sampling);
    console.updates(1);
    assert_eq!((halves(&console.read()[16..24]), console.word(0xFFC)), (vec![29, 30, 31, 32], 24));

    // Stopped since then, and not started yet.
    console.stop();
    assert!(!is_open(&mut console));
    console.load(&sampling);
    assert!(is_open(&mut console) && console.get(6) == 1);
    console.load(&silent);
    assert!(!is_open(&mut console) && console.get(6) == 0);

    // A new session has no device yet.
    console.mic(|mic, _| mic.device = None);
    console.load(&sampling);
    assert!(is_open(&mut console));
    console.updates(1);
    assert_eq!(console.word(0xFFC), 16 + 32);
}
