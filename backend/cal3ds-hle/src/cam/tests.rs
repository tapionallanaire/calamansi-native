// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::services::testing::Rig;
use cal3ds_api::host::{Host, HostEvent, InputState};
use cal3ds_api::settings::CameraSettings;
use cal3ds_api::{Settings, StateMode};
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{COMMAND_WORDS, copy_handles, header, static_buffer};
use cal3ds_kernel::objects::Event;
use std::time::Duration;

/// Each pixel has its number, and the first one how many pictures were taken so far.
#[derive(Default)]
struct TestHost {
    pictures: Mutex<Vec<(u8, u32, u32)>>,
    opened: Mutex<Vec<(u8, bool)>>,
    slow: Mutex<Duration>,
}
impl Host for TestHost {
    fn input(&self) -> InputState {
        InputState::default()
    }
    fn event(&self, _: HostEvent) {}
    fn camera_in_use(&self, which: u8, in_use: bool) {
        self.opened.lock().push((which, in_use));
    }
    fn camera(&self, which: u8, width: u32, height: u32, _: OutputFormat) -> Option<Vec<u16>> {
        thread::sleep(*self.slow.lock());
        let mut pictures = self.pictures.lock();
        pictures.push((which, width, height));
        let mut picture: Vec<u16> = (0..(width * height) as u16).collect();
        *picture.first_mut()? = 0x8000 | pictures.len() as u16;
        Some(picture)
    }
}

/// Two milliseconds more than a picture takes at 15 per second.
const FRAME: i64 = 69_000_000;
const GUARD: u16 = 0xAAAA;

struct Console {
    rig: Rig,
    host: Arc<TestHost>,
    session: KRef,
    process: u32,
}
impl Console {
    fn new() -> Self {
        let mut rig = Rig::new();
        let host = Arc::new(TestHost::default());
        rig.m.host = host.clone();
        let camera = CameraSettings { name: "ndk".into(), ..Default::default() };
        rig.m.settings = Arc::new(Settings { cameras: std::array::from_fn(|_| camera.clone()), ..Settings::default() });
        install::<Cam>(&mut rig.m);
        let session = rig.connect("cam:u").unwrap();
        let me = rig.m.kernel.strong(rig.process).unwrap();
        let process = rig.give(&me);
        let mut console = Self { rig, host, session, process };
        console.set(0x39, &[]);
        console
    }
    /// The camera on the right gives pictures of 4 by 4 pixels in RGB565, which go to port 0.
    fn with_camera() -> Self {
        let mut console = Self::new();
        console.set(0x13, &[1]);
        console.set(0x1E, &[1, 4, 4, 0, 0, 639, 479, 1]);
        console.set(0x25, &[1, 1, 1]);
        console
    }
    fn call(&mut self, id: u16, args: &[u32]) -> [u32; COMMAND_WORDS] {
        self.rig.call(&self.session, &[&[header(id, args.len() as u32, 0)], args].concat())
    }
    fn set(&mut self, id: u16, args: &[u32]) {
        assert_eq!(self.call(id, args)[..2], [header(id, 1, 0), 0], "{id:#X}");
    }
    fn get(&mut self, id: u16, args: &[u32]) -> u32 {
        let reply = self.call(id, args);
        assert_eq!(reply[..2], [header(id, 2, 0), 0], "{id:#X}");
        reply[2]
    }
    /// The next picture of port `ports` goes to `at` in memory, and there is room for `size` bytes.
    fn receive(&mut self, ports: u32, at: u32, size: u32) {
        self.rig.space().write_block(self.rig.memory(), &[0xAA; 0x400]);
        let to = self.rig.memory().0 + at;
        let command = [header(7, 4, 2), to, ports, size, 0, copy_handles(1), self.process];
        let reply = self.rig.call(&self.session, &command);
        assert_eq!(reply[..3], [header(7, 1, 2), 0, copy_handles(1)]);
        assert_ne!(reply[3], 0);
    }
    fn is_finished(&mut self, ports: u32) -> bool {
        self.get(8, &[ports]) != 0
    }
    /// As many pixels from the start of memory.
    fn pixels(&self, count: usize) -> Vec<u16> {
        let mut bytes = vec![0; count * 2];
        self.rig.space().read_block(self.rig.memory(), &mut bytes);
        bytes.chunks(2).map(|pixel| u16::from_le_bytes(pixel.try_into().unwrap())).collect()
    }
    fn cam<R>(&mut self, f: impl FnOnce(&mut Cam, &mut Machine) -> R) -> R {
        self.rig.m.with::<Cam, _>(f).unwrap()
    }
    fn signalled(&mut self, event: fn(&PortState) -> &KRef) -> [bool; PORTS] {
        self.cam(|cam, m| {
            let events = cam.ports.each_ref().map(|port| event(port).id());
            events.map(|event| m.kernel.get::<Event>(event).unwrap().signalled)
        })
    }
    fn pictures(&self) -> usize {
        self.host.pictures.lock().len()
    }
    fn save(&mut self) -> Vec<u8> {
        let mut state = Vec::new();
        let mut w = StateWriter::new(&mut state, StateMode::RunAhead);
        self.rig.m.kernel.save(&mut w);
        self.rig.m.timing.save(&mut w);
        self.cam(|cam, _| cam.save(&mut w));
        state
    }
    fn load(&mut self, state: &[u8]) {
        let mut r = StateReader::new(state, StateMode::RunAhead);
        self.rig.m.kernel.load(&mut r).unwrap();
        self.rig.m.timing.load(&mut r).unwrap();
        self.cam(|cam, m| {
            cam.load(&mut r).unwrap();
            cam.loaded(m);
        });
    }
}

#[test]
fn a_picture_lands_in_the_memory_of_the_game() {
    let mut console = Console::with_camera();
    console.set(1, &[1]);
    assert_eq!((console.get(3, &[1]), console.get(3, &[2]), console.get(3, &[3]), console.get(3, &[0])), (1, 0, 0, 1));
    console.receive(1, 0, 32);
    console.rig.reply_after(60_000_000);
    assert!(!console.is_finished(1));
    assert_eq!(console.pixels(1), [GUARD]);
    assert_eq!(console.signalled(|port| &port.completion), [false; 2]);
    console.rig.reply_after(10_000_000);
    assert!(console.is_finished(1));
    assert_eq!(console.signalled(|port| &port.completion), [true, false]);
    let picture = console.pixels(17);
    assert_eq!(picture[0], 0x8001);
    assert_eq!(picture[1..], [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, GUARD]);

    // The next request takes the signal back. There is less room than the picture needs, then more.
    console.receive(1, 0, 7);
    assert_eq!(console.signalled(|port| &port.completion), [false; 2]);
    console.rig.reply_after(FRAME);
    assert_eq!(console.pixels(5), [0x8002, 1, 2, 0xAA00 | 3, GUARD]);
    console.receive(1, 0, 100);
    console.rig.reply_after(FRAME);
    assert_eq!(console.pixels(17)[14..], [14, 15, GUARD]);
}

#[test]
fn the_event_waits_for_a_slow_camera() {
    let mut console = Console::with_camera();
    *console.host.slow.lock() = Duration::from_millis(100);
    console.set(1, &[1]);
    console.receive(1, 0, 32);
    console.rig.reply_after(FRAME);
    assert_eq!(console.pixels(2), [0x8001, 1]);
}

#[test]
fn a_request_before_the_start_waits_for_it() {
    let mut console = Console::with_camera();
    console.receive(1, 0, 32);
    console.rig.reply_after(2 * FRAME);
    assert!(!console.is_finished(1));
    assert_eq!(console.pictures(), 0);
    // A port without a camera does not start, and says nothing.
    console.set(1, &[3]);
    assert_eq!((console.get(3, &[1]), console.get(3, &[2])), (1, 0));
    console.rig.reply_after(FRAME);
    assert!(console.is_finished(1));
    assert_eq!(console.pixels(1), [0x8001]);
}

#[test]
fn stopping_drops_the_picture() {
    let mut console = Console::with_camera();
    for stop in [(2, 1), (0x13, 0), (0x13, 2)] {
        console.set(0x13, &[1]);
        console.set(1, &[1]);
        console.receive(1, 0, 32);
        console.set(stop.0, &[stop.1]);
        assert_eq!(console.get(3, &[1]), 0);
        assert!(console.is_finished(1));
        console.rig.reply_after(2 * FRAME);
        assert_eq!(console.pixels(1), [GUARD], "{stop:?}");
        assert_eq!(console.signalled(|port| &port.completion), [false; 2]);
    }
    // `DriverFinalize` closes all three.
    console.host.opened.lock().clear();
    console.set(0x3A, &[]);
    assert_eq!(*console.host.opened.lock(), [(0, false), (1, false), (2, false)]);
}

#[test]
fn both_eyes_at_once() {
    let mut console = Console::with_camera();
    console.set(0x13, &[0b101]);
    console.set(0x1E, &[0b100, 2, 2, 0, 0, 639, 479, 1]);
    console.set(0x25, &[0b100, 1, 1]);
    console.set(0x20, &[0b100, 8]);
    console.set(1, &[3]);
    console.receive(1, 0x100, 32);
    console.receive(2, 0, 8);
    // That at 30 pictures per second is there first.
    console.rig.reply_after(35_000_000);
    assert!(console.is_finished(2) && !console.is_finished(1));
    assert_eq!(console.pixels(5)[1..], [1, 2, 3, GUARD]);
    console.rig.reply_after(35_000_000);
    assert_eq!(console.pixels(0x90)[0x81..], [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
    let mut pictures = console.host.pictures.lock().clone();
    pictures.sort();
    assert_eq!(pictures, [(0, 4, 4), (2, 2, 2)]);
}

#[test]
fn a_part_of_the_picture() {
    let mut console = Console::with_camera();
    console.set(1, &[1]);
    let mut part = |trim: [u32; 4], size: u32| {
        console.set(0x10, &[1, trim[0], trim[1], trim[2], trim[3]]);
        assert_eq!(console.call(0x11, &[1])[..6], [header(0x11, 5, 0), 0, trim[0], trim[1], trim[2], trim[3]]);
        console.set(0x0E, &[1, 1]);
        assert_eq!(console.get(0x0F, &[1]), 1);
        console.receive(1, 0, size);
        console.rig.reply_after(FRAME);
        assert!(console.is_finished(1));
        let pixels = console.pixels(20);
        pixels[..pixels.iter().position(|pixel| *pixel == GUARD).unwrap()].to_vec()
    };
    assert_eq!(part([1, 1, 3, 4], 12), [5, 6, 9, 10, 13, 14]);
    // Too little room, too much, and in the middle of a pixel.
    assert_eq!(part([1, 1, 3, 4], 6), [5, 6, 9]);
    assert_eq!(part([1, 1, 3, 4], 100), [5, 6, 9, 10, 13, 14]);
    assert_eq!(part([1, 1, 3, 4], 3), [5, 0xAA06]);
    assert_eq!(part([1, 0, 4, 4], 24), [1, 2, 3, 5, 6, 7, 9, 10, 11, 13, 14, 15]);
    // Nothing, but the game hears that it is through.
    for wrong in [[2, 1, 2, 4], [3, 1, 2, 4], [0, 2, 4, 2], [0, 0, 5, 4], [0, 0, 4, 5]] {
        assert!(part(wrong, 32).is_empty());
    }
    // In the middle of 640 by 480, and of something smaller than the part.
    console.set(0x12, &[3, 512, 384, 640, 480]);
    assert_eq!(console.call(0x11, &[2])[2..6], [64, 48, 576, 432]);
    console.set(0x12, &[1, 7, 10, 4, 5]);
    assert_eq!(console.call(0x11, &[1])[2..6], [0xFFFF, 0xFFFE, 6, 8]);
}

/// The size of the camera counts when the picture is written, that of the picture when it was asked for.
#[test]
fn a_part_of_a_picture_that_is_smaller_by_now() {
    let mut console = Console::with_camera();
    console.set(1, &[1]);
    console.set(0x0E, &[1, 1]);
    console.set(0x10, &[1, 0, 0, 2, 8]);
    console.receive(1, 0, 32);
    console.set(0x1E, &[1, 8, 8, 0, 0, 639, 479, 1]);
    console.rig.reply_after(FRAME);
    assert_eq!(console.pixels(5), [0x8001, 1, 8, 9, GUARD]);
}

#[test]
fn vertical_blanks_of_a_port() {
    let mut console = Console::with_camera();
    console.set(0x13, &[0]);
    let out = console.rig.memory().offset(0x800);
    let timings = |console: &mut Console, ports: u32, count: u32| {
        console.rig.space().write_block(out, &[0xAA; 48]);
        console.rig.receive_static(0, 48, out);
        let reply = console.call(0x2A, &[ports, count]);
        assert_eq!(reply[0], header(0x2A, 1, 2));
        assert_eq!(reply[2], static_buffer(if reply[1] == 0 { 8 * count } else { 0 }, 0));
        (reply[1], console.rig.space().read::<[i64; 6]>(out))
    };
    let guard = i64::from_le_bytes([0xAA; 8]);
    assert_eq!(timings(&mut console, 1, 5), (0, [0, 0, 0, 0, 0, guard]));
    console.set(0x13, &[1]);
    console.rig.reply_after(3 * 67_000_000 + 1_000_000);
    assert_eq!(console.signalled(|port| &port.vsync), [true, false]);
    let (_, times) = timings(&mut console, 1, 5);
    assert!(times[0] > times[1] && times[1] > times[2] && times[2] > 0, "{times:?}");
    assert_eq!((times[0] - times[1] + 500) / 1000, 67);
    assert_eq!(times[3..], [0, 0, guard]);
    console.rig.reply_after(4 * 67_000_000);
    let (_, later) = timings(&mut console, 1, 5);
    assert_eq!(later[4], times[0]);
    assert_eq!(timings(&mut console, 1, 2).1[2], guard);
    for (ports, count) in [(1, 6), (0, 1), (3, 1), (4, 1)] {
        assert_eq!(timings(&mut console, ports, count).0, OUT_OF_RANGE.0);
    }
    // No more of them without a camera.
    console.set(0x13, &[0]);
    console.rig.reply_after(2 * 67_000_000);
    assert_eq!(timings(&mut console, 1, 5).1, later);
}

#[test]
fn selections_that_the_console_refuses() {
    let mut console = Console::new();
    let refuses = |console: &mut Console, id: u16, args: &[u32], normal: u32, translate: u32| {
        let reply = console.call(id, args);
        assert_eq!(reply[..2], [header(id, normal, translate), INVALID_ENUM.0], "{id:#X} {args:?}");
        if translate != 0 {
            assert_eq!(reply[2..4], [copy_handles(1), 0]);
        }
    };
    for (id, args) in [(1, 0), (2, 0), (9, 3), (0xB, 3), (0xE, 1), (0x10, 4), (0x12, 4)] {
        refuses(&mut console, id, &[&[4][..], &vec![1; args]].concat(), 1, 0);
        // None and both are good here.
        console.set(id, &[&[0][..], &vec![1; args]].concat());
        console.set(id, &[&[3][..], &vec![1; args]].concat());
    }
    refuses(&mut console, 3, &[4], 2, 0);
    for ports in [0, 3, 4] {
        for (id, normal) in [(8, 2), (0xC, 2), (0xF, 2), (0x11, 5)] {
            refuses(&mut console, id, &[ports], normal, 0);
        }
        refuses(&mut console, 5, &[ports], 1, 2);
        refuses(&mut console, 6, &[ports], 1, 2);
    }
    let process = console.process;
    let reply = console.rig.call(&console.session, &[header(7, 4, 2), 0, 3, 0, 0, copy_handles(1), process]);
    assert_eq!(reply[..4], [header(7, 1, 2), INVALID_ENUM.0, copy_handles(1), 0]);

    refuses(&mut console, 0x13, &[8], 1, 0);
    refuses(&mut console, 0x13, &[3], 1, 0);
    refuses(&mut console, 0x13, &[7], 1, 0);
    assert!(!console.cam(|cam, _| cam.ports[1].active));
    refuses(&mut console, 0x14, &[1, 3], 1, 0);
    refuses(&mut console, 0x14, &[1, 0], 1, 0);
    refuses(&mut console, 0x20, &[8, 0], 1, 0);
    for id in [0x1D, 0x1F, 0x22, 0x25] {
        refuses(&mut console, id, &[8, 1, 1], 1, 0);
        refuses(&mut console, id, &[1, 1, 4], 1, 0);
        console.set(id, &[0, 1, 0]);
    }
    refuses(&mut console, 0x1E, &[8, 1, 1, 0, 0, 1, 1, 1], 1, 0);
    refuses(&mut console, 0x34, &[0x0801, 0, 0, 0, 0], 1, 0);
    refuses(&mut console, 0x35, &[0x0408, 0, 0, 0, 0, 0, 0], 1, 0);
}

#[test]
fn settings_of_cameras_and_contexts() {
    let mut console = Console::new();
    let contexts = |console: &mut Console| console.cam(|cam, _| cam.cameras.map(|camera| camera.contexts));
    let start = |flip| [DS_LCD, VGA].map(|size| Context { flip, resolution: SIZES[size], ..Context::NEW });
    let mut want = [start(Flip::None), start(Flip::Horizontal), start(Flip::None)];
    assert_eq!(contexts(&mut console), want);

    console.set(0x1D, &[0b110, 3, 0b10]);
    console.set(0x1F, &[0b010, 7, 0b01]);
    console.set(0x22, &[0b001, 2, 0b11]);
    console.set(0x25, &[0b100, 1, 0b01]);
    want[1][1].flip = Flip::Reverse;
    want[2][1].flip = Flip::Reverse;
    want[1][0].resolution = Resolution { width: 400, height: 240, crop_from: (0, 48), crop_to: (639, 431) };
    want[0].iter_mut().for_each(|context| context.effect = Effect::Sepia);
    want[2][0].format = OutputFormat::Rgb565;
    assert_eq!(contexts(&mut console), want);
    // Numbers that stand for nothing.
    for id in [0x1D, 0x1F, 0x22, 0x25] {
        console.set(id, &[7, 8, 3]);
    }
    console.set(0x20, &[7, 13]);
    assert_eq!(contexts(&mut console), want);

    // Camera, context, flip, effect and size; and then with the numbers of the size.
    console.set(0x34, &[0x0102_0201, 3, 0, 0, 0]);
    want[0][1] = Context { flip: Flip::Vertical, effect: Effect::Mono, resolution: SIZES[3], ..want[0][1] };
    console.set(0x35, &[0x0301_0104, 2 << 16 | 1, 4 << 16 | 3, 6 << 16 | 5, 0, 0, 0]);
    want[2][0] = Context {
        flip: Flip::Horizontal,
        effect: Effect::Negative,
        resolution: Resolution::new([1, 2, 3, 4, 5, 6]),
        ..want[2][0]
    };
    assert_eq!(contexts(&mut console), want);
    console.set(0x33, &[0; 11]);

    console.set(0x14, &[0b101, 0b10]);
    assert_eq!(console.cam(|cam, _| cam.cameras.map(|camera| camera.current)), [1, 0, 1]);
    console.set(0x39, &[]);
    assert_eq!(console.cam(|cam, _| cam.cameras.map(|camera| camera.current)), [0; 3]);
}

/// The one that the camera is switched to counts from the next picture on.
#[test]
fn a_camera_switches_its_context() {
    let mut console = Console::with_camera();
    console.set(0x1E, &[1, 2, 2, 0, 0, 639, 479, 2]);
    console.set(0x1D, &[1, 1, 2]);
    console.set(0x25, &[1, 1, 2]);
    console.set(1, &[1]);
    console.set(0x14, &[1, 2]);
    console.receive(1, 0, 8);
    console.rig.reply_after(FRAME);
    assert_eq!(console.pixels(5), [1, 0x8001, 3, 2, GUARD]);
}

/// The loops of the C++, for everything it has an answer for.
#[test]
fn the_most_that_fits_into_a_transfer() {
    let lines = |width: u32, height: u32| {
        let mut lines = (2560 / width).min(height);
        while height % lines != 0 || lines * width * 2 % 256 != 0 {
            lines -= 1;
            if lines == 0 {
                return Err(OUT_OF_RANGE);
            }
        }
        Ok(lines)
    };
    let bytes = |width: u32, height: u32| {
        let mut bytes = 2560;
        while width * height * 2 % bytes != 0 {
            bytes -= 256;
        }
        Ok(bytes)
    };
    for width in 1..=640u16 {
        for height in 1..=480u16 {
            let (w, h) = (u32::from(width), u32::from(height));
            let is_good = w * h * 2 % 256 == 0;
            assert_eq!(max_lines(width, height), if is_good { lines(w, h) } else { Err(OUT_OF_RANGE) }, "{w} {h}");
            assert_eq!(max_bytes(width, height), if is_good { bytes(w, h) } else { Err(OUT_OF_RANGE) }, "{w} {h}");
        }
    }
    // Where the C++ divides by zero.
    assert_eq!([(0, 0), (0, 240), (256, 0), (4096, 16)].map(|(w, h)| max_lines(w, h)), [Err(OUT_OF_RANGE); 4]);

    let mut console = Console::new();
    assert_eq!((console.get(0xA, &[640, 480]), console.get(0xD, &[640, 480])), (4, 2560));
    assert_eq!((console.get(0xA, &[256, 192]), console.get(0xD, &[256, 192])), (8, 2048));
    // A whole number of units, but not in whole lines.
    assert_eq!(console.call(0xA, &[400, 240])[..3], [header(0xA, 2, 0), OUT_OF_RANGE.0, 0]);
    for id in [0xA, 0xD] {
        assert_eq!(console.call(id, &[5, 5])[..2], [header(id, 2, 0), OUT_OF_RANGE.0]);
    }
    assert_eq!(console.get(0xC, &[2]), 256);
    console.set(9, &[2, 4, 640, 480]);
    assert_eq!((console.get(0xC, &[1]), console.get(0xC, &[2])), (256, 5120));
    console.set(0xB, &[3, 512, 640, 480]);
    assert_eq!((console.get(0xC, &[1]), console.get(0xC, &[2])), (512, 512));
}

#[test]
fn values_that_never_change() {
    let mut console = Console::new();
    let reply = console.call(0x2B, &[]);
    assert_eq!(reply[..3], [header(0x2B, 17, 0), 0, 0]);
    let floats: Vec<f32> = reply[3..13].iter().map(|word| f32::from_bits(*word)).collect();
    assert_eq!(floats, [1.001776, 0.008322907, -87.70484, -7.640977, 0.0, 0.0, 64.66875, 64.76067, 250.0, 35.0]);
    assert_eq!(reply[13..18], [480 << 16 | 640, 0, 0, 0, 0]);
    assert_eq!(console.get(0x36, &[]), 0);
    console.set(4, &[1]);
    console.set(0x29, &[1, 2]);
    console.set(0x38, &[0]);
}

#[test]
fn new_settings_change_each_camera_at_its_next_picture() {
    let mut console = Console::with_camera();
    console.set(0x13, &[0b101]);
    console.set(1, &[3]);
    let mut settings = Settings::clone(&console.rig.m.settings);
    settings.cameras[0] = CameraSettings { name: "ndk".into(), flip: 1, ..Default::default() };
    console.rig.m.settings = Arc::new(settings);
    console.host.opened.lock().clear();
    console.cam(|cam, m| cam.reload(m));
    assert!(console.host.opened.lock().is_empty());
    console.receive(1, 0, 32);
    console.rig.reply_after(FRAME);
    assert_eq!(console.pixels(4), [3, 2, 1, 0x8001]);
    // The new one first, so that the host keeps a picture that the user chose.
    assert_eq!(*console.host.opened.lock(), [(0, true), (0, false)]);
    console.receive(2, 0, 32);
    console.receive(1, 0, 32);
    assert_eq!(*console.host.opened.lock(), [(0, true), (0, false), (2, true), (2, false)]);
}

#[test]
fn a_rollback_keeps_the_cameras_and_the_picture_on_its_way() {
    let mut console = Console::with_camera();
    console.set(1, &[1]);
    console.receive(1, 0, 32);
    let receiving = console.save();
    let opened = console.host.opened.lock().clone();
    for _ in 0..3 {
        console.rig.reply_after(1_000_000);
        console.load(&receiving);
    }
    console.rig.reply_after(FRAME);
    assert_eq!(console.pixels(1), [0x8001]);
    assert_eq!(console.pictures(), 1);
    assert!(console.is_finished(1));
    let finished = console.save();

    // It was written after the state: there is another one, at the same time.
    console.load(&receiving);
    assert!(!console.is_finished(1));
    let left = console.cam(|cam, m| m.timing.time_left(cam.completion, 0)).unwrap();
    console.rig.reply_after(FRAME);
    assert!(console.is_finished(1) && left < ms_to_cycles(67));
    assert_eq!((console.pixels(1)[0], console.pictures()), (0x8002, 2));
    assert_eq!(console.cam(|cam, m| m.timing.time_left(cam.completion, 0)), None);

    // It was asked for after the state, so nobody waits for it.
    console.receive(1, 0, 32);
    console.load(&finished);
    console.rig.reply_after(2 * FRAME);
    assert_eq!(console.pixels(1), [GUARD]);
    assert_eq!(*console.host.opened.lock(), opened);
}

#[test]
fn a_state_opens_the_cameras_and_closes_them() {
    let mut console = Console::with_camera();
    console.set(0x20, &[1, 3]);
    console.set(0x0E, &[1, 1]);
    console.set(0x10, &[1, 1, 1, 3, 4]);
    console.set(1, &[1]);
    console.receive(1, 0, 12);
    console.rig.reply_after(1_000_000);
    let state = console.save();
    console.set(0x3A, &[]);
    let closed = console.save();
    console.host.opened.lock().clear();

    // As in a program that was just started.
    console.load(&state);
    assert_eq!(*console.host.opened.lock(), [(0, true), (1, true), (2, true)]);
    assert_eq!(
        console.cam(|cam, _| cam.devices.each_ref().map(|device| device.as_ref().unwrap().started)),
        [true, false, false]
    );
    assert!(console.save() == state, "a state that was loaded is not the same");
    console.rig.reply_after(98_000_000);
    assert!(!console.is_finished(1));
    console.rig.reply_after(2_000_000);
    assert!(console.is_finished(1));
    assert_eq!(console.pixels(7), [5, 6, 9, 10, 13, 14, GUARD]);

    console.receive(1, 0, 12);
    console.host.opened.lock().clear();
    console.load(&closed);
    assert_eq!(*console.host.opened.lock(), [(0, false), (1, false), (2, false)]);
}

/// The C++ goes on with the camera that it has closed.
#[test]
fn the_driver_starts_anew_in_the_middle_of_a_picture() {
    let mut console = Console::with_camera();
    *console.host.slow.lock() = Duration::from_millis(20);
    console.set(1, &[1]);
    console.receive(1, 0, 32);
    console.set(0x39, &[]);
    assert_eq!(console.get(3, &[1]), 0);
    console.rig.reply_after(FRAME);
    assert_eq!(console.pixels(2), [0x8001, 1]);
    assert_eq!(console.signalled(|port| &port.completion), [true, false]);
}

#[test]
fn a_process_that_is_gone_gets_no_picture() {
    let mut console = Console::with_camera();
    console.set(1, &[1]);
    console.receive(1, 0, 32);
    console.cam(|cam, _| cam.ports[0].process = None);
    console.rig.reply_after(FRAME);
    assert_eq!(console.pixels(1), [GUARD]);
    assert!(console.is_finished(1));
}

/// Milliseconds from the request to the picture, by the number that `SetFrameRate` takes.
#[test]
fn a_picture_takes_as_long_as_the_frame_rate_says() {
    let mut console = Console::with_camera();
    console.set(1, &[1]);
    for (rate, ms) in [67, 67, 67, 100, 118, 200, 50, 50, 33, 33, 67, 50, 33].into_iter().enumerate() {
        console.set(0x20, &[1, rate as u32]);
        console.receive(1, 0, 32);
        let left = console.cam(|cam, m| m.timing.time_left(cam.completion, 0)).unwrap();
        // The command itself takes less than a millisecond.
        assert!(left <= ms_to_cycles(ms) && left > ms_to_cycles(ms - 1), "{rate}: {left}");
    }
}

#[test]
fn the_driver_starts_with_ports_as_new() {
    let mut console = Console::with_camera();
    console.set(0x10, &[3, 1, 2, 3, 4]);
    console.set(0x0E, &[3, 1]);
    console.set(0x0B, &[3, 512, 640, 480]);
    console.receive(1, 0, 32);
    console.rig.reply_after(FRAME);
    assert_eq!(console.signalled(|port| &port.vsync), [true, false]);
    console.set(0x39, &[]);
    for port in [1, 2] {
        assert_eq!(console.call(0x11, &[port])[..6], [header(0x11, 5, 0), 0, 0, 0, 0, 0]);
        assert_eq!((console.get(0xF, &[port]), console.get(0xC, &[port])), (0, 256));
    }
    // Neither the request nor the camera of the port is left.
    assert!(console.is_finished(1));
    console.set(1, &[1]);
    console.rig.reply_after(2 * FRAME);
    assert_eq!((console.get(3, &[1]), console.pictures()), (0, 0));
    assert_eq!(console.signalled(|port| &port.vsync), [false; 2]);
}
