// SPDX-License-Identifier: GPL-3.0-or-later
//! Offsets and numbers are written out here, not taken from the module.

use super::*;
use crate::services::testing::Rig;
use cal3ds_api::host::{Host, HostEvent};
use cal3ds_api::{Settings, StateMode};
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{copy_handles, header};
use cal3ds_kernel::objects::Event;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};

const PAD: i64 = 268_111_856 / 234;

#[derive(Default)]
struct TestHost(Mutex<InputState>);
impl Host for TestHost {
    fn input(&self) -> InputState {
        *self.0.lock()
    }
    fn event(&self, _: HostEvent) {}
}

struct Console {
    rig: Rig,
    host: Arc<TestHost>,
}

impl Console {
    fn new() -> Self {
        let mut rig = Rig::new();
        let host = Arc::new(TestHost::default());
        rig.m.host = host.clone();
        install::<Hid>(&mut rig.m);
        Self { rig, host }
    }
    fn hid<R>(&mut self, f: impl FnOnce(&mut Hid, &mut Machine) -> R) -> R {
        self.rig.m.with::<Hid, _>(f).unwrap()
    }
    fn memory(&mut self) -> Vec<u8> {
        let mut out = vec![0; 0x1000];
        self.hid(|hid, m| m.kernel.read_shared(hid.memory.id(), 0, &mut out));
        out
    }
    /// One pad update with this input.
    fn pad(&mut self, input: InputState) -> Vec<u8> {
        *self.host.0.lock() = input;
        self.hid(|hid, m| hid.restart_pad_updates(m));
        self.memory()
    }
    fn signalled(&mut self, which: impl Fn(&Hid) -> &KRef) -> bool {
        self.hid(|hid, m| {
            let id = which(hid).id();
            let on = m.kernel.get::<Event>(id).unwrap().signalled;
            m.kernel.clear(id);
            on
        })
    }
}

fn u32_at(memory: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(memory[at..at + 4].try_into().unwrap())
}
fn i64_at(memory: &[u8], at: usize) -> i64 {
    i64::from_le_bytes(memory[at..at + 8].try_into().unwrap())
}
fn i16s<const N: usize>(memory: &[u8], at: usize) -> [i16; N] {
    std::array::from_fn(|i| i16::from_le_bytes(memory[at + 2 * i..][..2].try_into().unwrap()))
}
fn held(buttons: u32) -> InputState {
    InputState { buttons, ..InputState::default() }
}

#[test]
fn directions_by_angle_and_radius() {
    let (up, down, left, right) = (
        [true, false, false, false],
        [false, true, false, false],
        [false, false, true, false],
        [false, false, false, true],
    );
    assert_eq!(stick_directions(0, 0), [false; 4]);
    assert_eq!(stick_directions(40, 0), [false; 4]);
    assert_eq!(stick_directions(24, -32), [false; 4]);
    assert_eq!((stick_directions(41, 0), stick_directions(-41, 0)), (right, left));
    assert_eq!((stick_directions(0, 41), stick_directions(0, -41)), (up, down));
    // tan 30 is 0.57735 and tan 60 is 1.73205.
    assert_eq!((stick_directions(100, 57), stick_directions(100, 58)), (right, [true, false, false, true]));
    assert_eq!((stick_directions(-100, -173), stick_directions(-100, -174)), ([false, true, true, false], down));
    assert_eq!(stick_directions(i16::MIN, i16::MIN), [false, true, true, false]);
}

#[test]
fn each_button_has_its_bit() {
    let mut console = Console::new();
    let expected = [
        (button::A, 0),
        (button::B, 1),
        (button::SELECT, 2),
        (button::START, 3),
        (button::RIGHT, 4),
        (button::LEFT, 5),
        (button::UP, 6),
        (button::DOWN, 7),
        (button::R, 8),
        (button::L, 9),
        (button::X, 10),
        (button::Y, 11),
        (button::DEBUG, 12),
        (button::GPIO14, 13),
    ];
    for (host, bit) in expected {
        let memory = console.pad(held(host | button::ZL | button::ZR | button::HOME | button::POWER));
        assert_eq!(u32_at(&memory, 0x1C), 1 << bit);
        assert_eq!(to_host(1 << bit), host);
    }
}

#[test]
fn the_ring_of_the_pad_goes_round() {
    let mut console = Console::new();
    let mut previous = 0;
    let mut resets = [0i64; 2];
    for step in 0..20u32 {
        console.rig.reply_after(100_000);
        let state = step.wrapping_mul(0x9E37) & 0x3FFF;
        let memory = console.pad(held(to_host(state)));
        let index = step as usize % 8;
        if index == 0 {
            resets = [console.rig.m.timing.ticks(), resets[0]];
        }
        assert_eq!([i64_at(&memory, 0), i64_at(&memory, 8)], resets);
        assert_eq!([i64_at(&memory, 0xA8), i64_at(&memory, 0xB0)], resets);
        assert_eq!((u32_at(&memory, 0x10), u32_at(&memory, 0xB8)), (index as u32, index as u32));
        let entry = 0x28 + 16 * index;
        let entry = [0, 4, 8].map(|at| u32_at(&memory, entry + at));
        assert_eq!(entry, [state, state & !previous, previous & !state]);
        previous = state;
    }
    assert_eq!(console.hid(|hid, _| hid.pad()), previous);
    assert!(console.signalled(|hid| &hid.pad_signals[0]) && console.signalled(|hid| &hid.pad_signals[1]));
    assert!(!console.signalled(|hid| &hid.accelerometer.signal) && !console.signalled(|hid| &hid.debug_signal));
}

#[test]
fn the_circle_pad_follows_slowly() {
    let mut console = Console::new();
    let right = InputState { circle: [1.0, -0.5], ..InputState::default() };
    let mut seen = Vec::new();
    for (step, input) in [right, right, right, InputState::default(), InputState::default()].into_iter().enumerate() {
        let memory = console.pad(input);
        seen.push((i16s::<2>(&memory, 0x34 + 16 * step), u32_at(&memory, 0x1C)));
    }
    // 154 and -77 over three samples, cut off after the mean.
    let (right, left_over) = (1 << 28, 1 << 28);
    assert_eq!(
        seen,
        [([51, -25], right), ([102, -51], right), ([154, -77], right), ([102, -51], left_over), ([51, -25], left_over)]
    );
    // Rounded before the mean: 0.0098 * 154 is 1.51.
    let mut console = Console::new();
    for _ in 0..2 {
        console.pad(InputState { circle: [0.0098, -0.0098], ..InputState::default() });
    }
    let memory = console.pad(InputState { circle: [0.0098, -0.0098], ..InputState::default() });
    assert_eq!(i16s::<2>(&memory, 0x34 + 32), [2, -2]);
}

#[test]
fn touch_and_slider() {
    let mut console = Console::new();
    let settings = Settings { factor_3d: 50, ..Settings::default() };
    console.rig.m.settings = Arc::new(settings);
    let memory = console.pad(InputState { touch: Some([319, 7]), ..InputState::default() });
    assert_eq!((i16s(&memory, 0xC8), u32_at(&memory, 0xCC)), ([319, 7], 1));
    assert_eq!(f32::from_bits(u32_at(&memory, 0x18)), 0.5);
    let memory = console.pad(InputState::default());
    assert_eq!((i16s(&memory, 0xD0), u32_at(&memory, 0xD4)), ([0, 0], 0));
    let page = console.rig.m.kernel.memory.shared_page;
    assert_eq!(console.rig.m.mem.phys(page, 0x1000).unwrap().read::<f32>(0x80), Some(0.5));
}

#[test]
fn what_a_script_sets_goes_with_the_player() {
    let mut console = Console::new();
    let script = InputOverride {
        buttons: 0x4002,
        touch: Some([1000, 1000]),
        circle_pad: Some([i16::MAX, i16::MIN]),
        home: true,
        ..InputOverride::default()
    };
    console.hid(|hid, _| hid.set_input_override(script));
    let player = InputState { buttons: button::A, circle: [-1.0, 1.0], ..InputState::default() };
    let memory = console.pad(player);
    assert_eq!(u32_at(&memory, 0x1C) & 0xFFFF, 0x4003);
    assert_eq!(i16s(&memory, 0x34), [51, -51]);
    assert_eq!((i16s(&memory, 0xC8), u32_at(&memory, 0xCC)), ([319, 239], 1));
    // The player's own touch comes first.
    let memory = console.pad(InputState { touch: Some([3, 4]), ..player });
    assert_eq!(i16s(&memory, 0xD0), [3, 4]);
    assert!(console.hid(|hid, _| hid.input_override().home));

    console.hid(|hid, _| hid.set_override(Some(8)));
    let memory = console.pad(InputState::default());
    assert_eq!((u32_at(&memory, 0x1C) & 0xFFFF, u32_at(&memory, 0xDC)), (8, 0));
    console.hid(|hid, _| hid.set_override(None));
    assert_eq!(u32_at(&console.pad(InputState::default()), 0x1C) & 0xFFFF, 0);
}

#[test]
fn the_pad_updates_by_itself_and_restarts_with_a_frame() {
    let mut console = Console::new();
    let left = |c: &mut Console| c.hid(|hid, m| m.timing.time_left(hid.pad_update, 0));
    assert_eq!(left(&mut console), Some(PAD));
    // 234 updates a second. A late event does not shift those after it.
    console.rig.reply_after(1_000_000_000 / 234 * 5 + 10_000);
    assert_eq!(u32_at(&console.memory(), 0x10), 4);
    let start = console.rig.m.timing.ticks();
    assert!(left(&mut console).unwrap() < PAD);
    let hook = console.rig.m.hooks.frame_begin.unwrap();
    hook(&mut console.rig.m);
    assert_eq!((u32_at(&console.memory(), 0x10), left(&mut console)), (5, Some(PAD)));
    assert_eq!(console.rig.m.timing.ticks(), start);
    // The old one is gone.
    console.rig.reply_after(4_000_000);
    assert_eq!(u32_at(&console.memory(), 0x10), 5);
}

#[test]
fn a_frozen_input_gives_the_same_memory_again() {
    let mut console = Console::new();
    console.pad(held(button::B));
    *console.host.0.lock() = InputState {
        buttons: button::A | button::ZL | button::HOME,
        circle: [0.3, 0.9],
        touch: Some([5, 6]),
        ..InputState::default()
    };
    let before = console.memory();
    let sample = console.hid(|hid, m| hid.sample(m));
    assert_eq!(console.memory(), before);
    assert_eq!((sample.buttons, sample.touch), (button::A | button::ZL, Some([5, 6])));
    // It is still there for `apt`.
    assert_ne!(console.hid(|hid, m| hid.read_host(m, button::HOME).buttons) & button::HOME, 0);

    let mut state = Vec::new();
    console.hid(|hid, _| hid.save(&mut StateWriter::new(&mut state, StateMode::RunAhead)));
    let objects = console.hid(|hid, _| {
        let mut objects = Vec::new();
        let [a, b] = &hid.pad_signals;
        for object in [&hid.memory, a, b, &hid.accelerometer.signal, &hid.gyroscope.signal, &hid.debug_signal] {
            let index = object.id().index as usize;
            objects.resize(objects.len().max(index + 1), None);
            objects[index] = Some(object.clone());
        }
        objects
    });
    let mut runs = Vec::new();
    for noise in [button::X, button::Y] {
        console.hid(|hid, m| {
            let mut reader = StateReader::new(&state, StateMode::RunAhead);
            reader.set_objects(objects.clone());
            hid.load(&mut reader).unwrap();
            m.kernel.write_shared(hid.memory.id(), 0, &before);
            hid.freeze(Some(sample));
        });
        for _ in 0..3 {
            console.pad(held(noise));
        }
        runs.push(console.memory());
    }
    // The same as if the player had held it.
    console.hid(|hid, m| {
        let mut reader = StateReader::new(&state, StateMode::RunAhead);
        reader.set_objects(objects.clone());
        hid.load(&mut reader).unwrap();
        m.kernel.write_shared(hid.memory.id(), 0, &before);
        hid.freeze(None);
        (hid.missed_buttons, hid.missed_touch) = (0, None);
    });
    for _ in 0..3 {
        console.pad(sample);
    }
    runs.push(console.memory());
    assert_eq!(u32_at(&runs[0], 0x1C) & 0xFFFF, 1);
    assert!(runs[0] == runs[1] && runs[0] == runs[2]);
}

#[test]
fn a_damaged_state_is_refused() {
    let mut console = Console::new();
    let mut state = Vec::new();
    console.hid(|hid, _| {
        hid.next_pad = 8;
        hid.save(&mut StateWriter::new(&mut state, StateMode::SaveState));
        let mut objects = vec![None; 4096];
        let [a, b] = hid.pad_signals.clone();
        let (accelerometer, gyroscope) = (hid.accelerometer.signal.clone(), hid.gyroscope.signal.clone());
        for object in [hid.memory.clone(), a, b, accelerometer, gyroscope, hid.debug_signal.clone()] {
            let index = object.id().index as usize;
            objects[index] = Some(object);
        }
        let mut reader = StateReader::new(&state, StateMode::SaveState);
        reader.set_objects(objects);
        assert!(matches!(hid.load(&mut reader), Err(StateError::Invalid(_))));
    });
}

#[test]
fn a_short_press_is_seen_by_who_wants_it() {
    let mut console = Console::new();
    // The host forgets both after the first read, which is that of the accelerometer.
    *console.host.0.lock() =
        InputState { buttons: button::A | button::ZL, touch: Some([8, 9]), ..InputState::default() };
    console.hid(|hid, m| hid.update_accelerometer(m, 0));
    let memory = console.pad(InputState::default());
    assert_eq!((u32_at(&memory, 0x1C), i16s(&memory, 0xC8)), (1, [8, 9]));
    let memory = console.pad(InputState::default());
    assert_eq!((u32_at(&memory, 0x1C), u32_at(&memory, 0xD4)), (0, 0));
    let mut ir = || console.hid(|hid, m| hid.read_host(m, button::ZL | button::ZR).buttons);
    assert_eq!((ir(), ir()), (button::ZL, 0));
}

#[test]
fn motion_in_the_units_of_the_console() {
    let mut console = Console::new();
    console.rig.m.pacing.last_frame_time_scale.set(2.0);
    *console.host.0.lock() =
        InputState { accel: [0.5, -1.0, 0.0999], gyro: [10.0, -20.5, f32::NAN], ..InputState::default() };
    for _ in 0..9 {
        console.hid(|hid, m| hid.update_accelerometer(m, 0));
    }
    let ticks = console.rig.m.timing.ticks();
    let memory = console.memory();
    assert_eq!((u32_at(&memory, 0x118), i64_at(&memory, 0x108), i64_at(&memory, 0x110)), (0, ticks, ticks));
    for entry in 0..8 {
        assert_eq!(i16s(&memory, 0x128 + 6 * entry), [256, -512, 51]);
    }
    assert_eq!(i16s(&memory, 0x120), [-512, -102, -1024]);
    assert!(console.signalled(|hid| &hid.accelerometer.signal));

    for _ in 0..32 {
        console.hid(|hid, m| hid.update_gyroscope(m, 0));
    }
    let memory = console.memory();
    // 10 * 14.375 * 2, and 589.375 cut off.
    assert_eq!((u32_at(&memory, 0x168), i16s(&memory, 0x178 + 6 * 31)), (31, [287, -589, 0]));
    assert_eq!(i16s(&memory, 0x170), [287, 0, 589]);
    assert!(console.signalled(|hid| &hid.gyroscope.signal) && memory[0x238..].iter().all(|byte| *byte == 0));
}

#[test]
fn commands() {
    let mut console = Console::new();
    console.rig.m.settings = Arc::new(Settings { volume: 0.5, ..Settings::default() });
    for service in ["hid:USER", "hid:SPVR"] {
        let session = console.rig.connect(service).unwrap();
        let mut call = |id: u16| console.rig.call(&session, &[header(id, 0, 0)]);
        let reply = call(0x0A);
        assert_eq!(reply[..3], [header(0x0A, 1, 7), 0, copy_handles(6)]);
        assert_eq!(call(0x15)[..3], [header(0x15, 2, 0), 0, 14.375f32.to_bits()]);
        // 0, 6700 and -6700 three times, in halfwords.
        let words = [0x1A2C_0000, 0x0000_E5D4, 0xE5D4_1A2C, 0x1A2C_0000, 0x0000_E5D4];
        let reply = call(0x16);
        assert_eq!((reply[0], reply[1], &reply[2..6]), (header(0x16, 6, 0), 0, &words[..4]));
        assert_eq!(reply[6], 0xE5D4);
        assert_eq!(call(0x17)[..3], [header(0x17, 2, 0), 0, 31]);

        let handles: Vec<_> = reply_handles(&mut console, &session);
        let wanted = console.hid(|hid, _| {
            let [a, b] = hid.pad_signals.clone();
            [
                hid.memory.clone(),
                a,
                b,
                hid.accelerometer.signal.clone(),
                hid.gyroscope.signal.clone(),
                hid.debug_signal.clone(),
            ]
            .map(|object| object.id())
        });
        assert_eq!(handles, wanted);
    }
}
fn reply_handles(console: &mut Console, session: &KRef) -> Vec<cal3ds_api::ObjId> {
    let reply = console.rig.call(session, &[header(0x0A, 0, 0)]);
    let process = console.rig.process;
    reply[3..9].iter().map(|handle| console.rig.m.kernel.resolve(process, *handle).unwrap().id()).collect()
}

#[test]
fn a_sensor_runs_while_somebody_wants_it() {
    let mut console = Console::new();
    let session = console.rig.connect("hid:USER").unwrap();
    // Ten updates in 100 ms: the tenth is at 9, which is 1 in a ring of 8.
    for (on, off, index, tenth) in [(0x11, 0x12, 0x118, 1), (0x13, 0x14, 0x168, 9)] {
        let call = |console: &mut Console, id| {
            assert_eq!(console.rig.call(&session, &[header(id, 0, 0)])[..2], [header(id, 1, 0), 0]);
        };
        call(&mut console, on);
        call(&mut console, on);
        console.rig.reply_after(100_000_000);
        let memory = console.memory();
        assert_eq!(u32_at(&memory, index), tenth);
        call(&mut console, off);
        console.rig.reply_after(12_000_000);
        let running = console.memory();
        assert_ne!(running[index..index + 4], memory[index..index + 4]);
        call(&mut console, off);
        console.rig.reply_after(50_000_000);
        assert_eq!(console.memory()[index..index + 4], running[index..index + 4]);
        // Once too often, then on again: the count has to come to 1.
        call(&mut console, off);
        call(&mut console, on);
        console.rig.reply_after(50_000_000);
        assert_eq!(console.memory()[index..index + 4], running[index..index + 4]);
    }
}

/// The console at the other end. Answers `HIDUSER_` methods with `answer`: a result and buffer 0.
fn artic_server(answer: fn(&str) -> (u32, Vec<u8>)) -> (String, UdpSocket) {
    let [control, handler] = [0; 2].map(|_| TcpListener::bind("127.0.0.1:0").unwrap());
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = control.local_addr().unwrap().to_string();
    let (port, udp_port) = (handler.local_addr().unwrap().port(), udp.local_addr().unwrap().port());
    std::thread::spawn(move || {
        let mut control = control.accept().unwrap().0;
        let mut calls: Option<TcpStream> = None;
        let mut request = [0; 0x28];
        while control.read_exact(&mut request).is_ok() {
            let name = String::from_utf8(request[4..0x24].iter().copied().take_while(|b| *b != 0).collect()).unwrap();
            let text = match &name[..] {
                "$VERSION" => "2".into(),
                "$MAXSIZE" => "4096".into(),
                "$MAXPARAM" => "6".into(),
                "$PORTS" => port.to_string(),
                "$READY" => "1".into(),
                "$PING" | "$STOP" => String::new(),
                _ => {
                    let (result, data) = match &name[..] {
                        "#ArticController" => (0, i32::from(udp_port).to_le_bytes().to_vec()),
                        _ => answer(&name),
                    };
                    let mut reply = request[..4].to_vec();
                    let size = if data.is_empty() { 0 } else { data.len() as u32 + 8 };
                    [0, result, size].iter().for_each(|word| reply.extend(word.to_le_bytes()));
                    reply.resize(0x20, 0);
                    if size != 0 {
                        [0, data.len() as u32].iter().for_each(|word| reply.extend(word.to_le_bytes()));
                        reply.extend(data);
                    }
                    let calls = calls.get_or_insert_with(|| handler.accept().unwrap().0);
                    calls.write_all(&reply).unwrap();
                    continue;
                }
            };
            let mut reply = request[..4].to_vec();
            reply.extend(text.as_bytes());
            reply.resize(0x20, 0);
            control.write_all(&reply).unwrap();
        }
    });
    (address, udp)
}

#[test]
fn a_console_as_controller() {
    let (address, udp) = artic_server(|_| (0, Vec::new()));
    let client = Client::connect(&address, artic::Callbacks::default()).unwrap();
    let mut console = Console::new();
    console.hid(|hid, m| hid.use_artic_client(m, &client));
    let controller = console.hid(|hid, _| hid.controller.clone()).unwrap();
    let (_, to) = udp.recv_from(&mut [0; 4]).unwrap();
    let send = |data: ControllerData| {
        udp.send_to(bytemuck::bytes_of(&data), to).unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while controller.stream.last_packet() != bytemuck::bytes_of(&data) || !controller.stream.is_ready() {
            assert!(std::time::Instant::now() < end, "the packet does not arrive");
            std::thread::sleep(Duration::from_millis(1));
        }
        controller.data().unwrap()
    };
    let first = ControllerData {
        index: 5,
        // A, ZL, touch, a bit that no key has, and a direction that does not fit the position.
        pad: 1 | 1 << 14 | 1 << 20 | 1 << 24 | 1 << 31,
        circle_pad: [100, -7],
        touch: [11, 12],
        c_stick: [-90, 1],
        accelerometer: [1, 2, 3],
        gyroscope: [4, 5, 6],
    };
    assert_eq!(send(first), first);

    let memory = console.pad(held(button::B));
    assert_eq!((u32_at(&memory, 0x1C), i16s(&memory, 0x34)), (0x8000_0001, [100, -7]));
    assert_eq!((i16s(&memory, 0xC8), u32_at(&memory, 0xCC)), ([11, 12], 1));
    console.hid(|hid, m| {
        hid.update_accelerometer(m, 0);
        hid.update_gyroscope(m, 0);
    });
    let memory = console.memory();
    assert_eq!((i16s(&memory, 0x128), i16s(&memory, 0x178)), ([1, 2, 3], [4, 5, 6]));

    let sample = console.hid(|hid, m| hid.sample(m));
    assert_eq!((sample.buttons, sample.touch), (button::A | button::ZL, Some([11, 12])));
    assert_eq!(sample.circle.map(|axis| (axis * 154.0).round()), [100.0, -7.0]);
    assert_eq!(sample.c_stick.map(|axis| (axis * 156.0) as i16), [-90, 1]);

    // An older packet that comes late is left out. The number may wrap.
    assert_eq!(send(ControllerData { index: 4, ..first }), first);
    let far = ControllerData { index: 0x7000_0000, ..first };
    let near_end = ControllerData { index: 0xE000_0000, ..first };
    let wrapped = ControllerData { index: 2, touch: [0, 0], ..first };
    for data in [far, near_end, wrapped] {
        assert_eq!(send(data), data);
    }
    client.stop();
}

#[test]
fn the_console_answers_the_sensor_commands() {
    fn answer(method: &str) -> (u32, Vec<u8>) {
        match method {
            "HIDUSER_EnableAccelerometer" => (0xD900_1234, Vec::new()),
            "HIDUSER_DisableAccelerometer" | "HIDUSER_EnableGyroscope" | "HIDUSER_DisableGyroscope" => (0, Vec::new()),
            "HIDUSER_GetGyroRawToDpsCoef" => (0, 2.5f32.to_le_bytes().to_vec()),
            // Two bytes too few.
            "HIDUSER_GetGyroCalibrateParam" => (0, vec![1; 16]),
            method => panic!("{method}"),
        }
    }
    let (address, _udp) = artic_server(answer);
    let client = Client::connect(&address, artic::Callbacks::default()).unwrap();
    let mut console = Console::new();
    console.hid(|hid, m| hid.use_artic_client(m, &client));
    let session = console.rig.connect("hid:USER").unwrap();
    let mut call = |id: u16| console.rig.call(&session, &[header(id, 0, 0)]);
    assert_eq!(call(0x11)[..2], [header(0x11, 1, 0), 0xD900_1234]);
    assert_eq!([0x12, 0x13, 0x14].map(|id| call(id)[1]), [0; 3]);
    assert_eq!(call(0x15)[1..3], [0, 2.5f32.to_bits()]);
    assert_eq!(call(0x16)[..7], [header(0x16, 6, 0), u32::MAX, 0, 0, 0, 0, 0]);
    client.stop();
    assert_eq!(call(0x15)[..3], [header(0x15, 2, 0), u32::MAX, 0]);
    assert_eq!(call(0x13)[..2], [header(0x13, 1, 0), u32::MAX]);
    // Enabled all the same.
    assert_eq!(console.hid(|hid, _| hid.gyroscope.enabled), 1);
}

#[test]
fn numbers_of_a_console_survive_the_input_of_a_host() {
    for axis in i16::MIN..=i16::MAX {
        let data = ControllerData { circle_pad: [axis, 0], c_stick: [0, axis], ..ControllerData::default() };
        let input = data.input();
        assert_eq!((input.circle[0] * 154.0).round(), f32::from(axis));
        assert_eq!((input.c_stick[1] * 156.0).trunc(), f32::from(axis));
    }
}
