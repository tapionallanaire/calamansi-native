// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-rpc`: a client over the loopback address, and a whole console that answers it.

use super::*;
use cal3ds_api::Settings;
use cal3ds_api::host::{Host, HostEvent, InputState};
use cal3ds_api::settings::{GraphicsApi, SinkType};
use cal3ds_hle::services::LleModules;
use cal3ds_hle::sm::Sm;
use cal3ds_kernel::framework::install;
use cal3ds_kernel::perf::PerfResults;
use packet::VERSION;
use std::fs;
use std::path::PathBuf;

use crate::loader::LOADERS;
use crate::system::Parts;
use crate::{OpenRequest, RunOutcome};

const NONE: [u8; 0] = [];
const CODE: u32 = PROCESS_IMAGE_VADDR;
/// Counts at the start of the second page.
const COUNTER: u32 = CODE + 0x1000;
/// ldr r0, [pc, #8];  loop: ldr r1, [r0];  add r1, r1, #1;  str r1, [r0];  b loop
const PROGRAM: [u32; 6] = [0xE59F_000C, 0xE590_1000, 0xE281_1001, 0xE580_1000, 0xEAFF_FFFB, COUNTER];

struct Silent;
impl Host for Silent {
    fn input(&self) -> InputState {
        InputState::default()
    }
    fn event(&self, _: HostEvent) {}
}

struct Console {
    backend: Backend,
    client: Client,
    folder: PathBuf,
}
impl Drop for Console {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.folder);
    }
}

/// One segment of code and one of data.
fn elf() -> Vec<u8> {
    let mut data = b"\x7FELF\x01\x01\x01".to_vec();
    data.resize(16, 0);
    data.extend([2u16, 40].map(u16::to_le_bytes).concat());
    data.extend([1, CODE, 52, 0, 0].map(u32::to_le_bytes).concat());
    data.extend([52u16, 32, 2, 0, 0, 0].map(u16::to_le_bytes).concat());
    let size = size_of_val(&PROGRAM) as u32;
    data.extend([1, 0x200, CODE, CODE, size, size, 5, 0x1000].map(u32::to_le_bytes).concat());
    data.extend([1, 0x200 + size, COUNTER, COUNTER, 4, 4, 6, 0x1000].map(u32::to_le_bytes).concat());
    data.resize(0x200, 0);
    data.extend(PROGRAM.map(u32::to_le_bytes).concat());
    data.extend([0; 4]);
    data
}

impl Console {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("cal3ds-rpc-{}-{name}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let dump = folder.join("long program name.elf");
        fs::write(&dump, elf()).unwrap();
        let settings = Settings {
            use_cpu_jit: false,
            use_fastinterp: true,
            graphics_api: GraphicsApi::Software,
            output_type: SinkType::Null,
            frame_limit: 0.0,
            is_new_3ds: false,
            ..Settings::default()
        };
        let request = OpenRequest {
            dump,
            game_card: None,
            user_dir: folder.join("user"),
            cache_dir: folder.join("cache"),
            bundled_mods: None,
            settings: Arc::new(settings),
            driver: None,
            start_state: None,
            nce_runner: None,
            room: None,
            movie: None,
        };
        let parts = Parts {
            loaders: LOADERS,
            services: |m, _, _, _| {
                _ = install::<Sm>(m);
                _ = install::<Hid>(m);
                m.ext.insert(LleModules::default());
                Ok(())
            },
            cheats: |_| {},
        };
        let mut backend = Backend::open_with(request, Arc::new(Silent), [None, None], parts).unwrap();
        // Only now, or it would take the usual port, which another test may have. A reset keeps the server with it.
        let settings = Settings::clone(&backend.machine.settings);
        backend.apply_settings(Arc::new(Settings { enable_rpc_server: true, ..settings }));
        let server = RpcServer::listen_on(0, backend.work.clone()).unwrap();
        let client = Client::of(&server);
        backend.rpc = Some(server);
        Self { backend, client, folder }
    }

    /// Runs frames until the reply is there.
    fn ask(&mut self, kind: u32, words: &[u32]) -> Vec<u8> {
        self.client.send(kind, words, &[]);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            let outcome = self.backend.run_frame();
            assert!(matches!(outcome, RunOutcome::Frame | RunOutcome::Paused), "{outcome:?}");
            if let Some(reply) = self.client.try_reply() {
                return reply;
            }
        }
        panic!("no reply to {kind} {words:X?}");
    }
    fn word(&mut self, addr: u32) -> u32 {
        words(&self.ask(1, &[addr, 4]))[0]
    }
}

struct Client {
    socket: UdpSocket,
    id: u32,
    kind: u32,
}
impl Client {
    fn of(server: &RpcServer) -> Self {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.connect(server.link.socket.local_addr().unwrap()).unwrap();
        socket.set_nonblocking(true).unwrap();
        Self { socket, id: 0x1234_0000, kind: 0 }
    }
    fn send(&mut self, kind: u32, words: &[u32], more: &[u8]) {
        (self.id, self.kind) = (self.id + 1, kind);
        let data = [bytemuck::cast_slice(words), more].concat();
        let header = [VERSION, self.id, kind, data.len() as u32].map(u32::to_le_bytes);
        self.socket.send(&[header.as_flattened(), &data].concat()).unwrap();
    }
    /// Checks the header and takes it off.
    fn try_reply(&self) -> Option<Vec<u8>> {
        let mut buffer = vec![0; 1 << 16];
        let size = self.socket.recv(&mut buffer).ok()?;
        assert_eq!(words(&buffer[..16]), [VERSION, self.id, self.kind, size as u32 - 16]);
        Some(buffer[16..size].to_vec())
    }
    fn reply(&self) -> Vec<u8> {
        let start = Instant::now();
        loop {
            match self.try_reply() {
                Some(reply) => return reply,
                None => assert!(start.elapsed() < Duration::from_secs(20), "no reply"),
            }
            thread::yield_now();
        }
    }
}

fn words(data: &[u8]) -> Vec<u32> {
    data.as_chunks().0.iter().map(|word| u32::from_le_bytes(*word)).collect()
}

fn envelope(version: u32, kind: u32) -> Envelope {
    Envelope { version, id: 7, kind, from: (Ipv4Addr::LOCALHOST, 1).into() }
}

#[test]
fn requests_are_checked() {
    let packet = |kind, words: &[u32]| envelope(VERSION, kind).packet(bytemuck::cast_slice(words));
    assert_eq!(packet(1, &[5, 0x8000]), Some(Packet::ReadMemory { addr: 5, len: 0x8000 }));
    assert_eq!(packet(2, &[5, 3, 0x0403_0201]), Some(Packet::WriteMemory { addr: 5, data: vec![1, 2, 3] }));
    assert_eq!(packet(4, &[0, 9]), Some(Packet::GetProcess));
    assert_eq!(packet(4, &[2, 9]), Some(Packet::SetProcess(9)));
    assert_eq!(packet(9, &[3, 0]), Some(Packet::State { load: false, slot: 3 }));
    assert_eq!(packet(10, &[3, 0]), Some(Packet::State { load: true, slot: 3 }));
    let input = InputInfo { buttons: 0x801, power: true, circle_pad: Some([-0x9A, 5]), ..InputInfo::default() };
    assert_eq!(packet(11, &[0x801, 0b1010, 0x0003_0002, 0x0005_FF66]), Some(Packet::SetInput(input)));
    let input = InputInfo { home: true, touch: Some([2, 3]), ..InputInfo::default() };
    assert_eq!(packet(11, &[0, 0b101, 0x0003_0002, 0x0005_FF66]), Some(Packet::SetInput(input)));
    let mut camera = vec![1, 0];
    camera.extend((0..16).map(|number| (number as f32).to_bits()));
    let matrix = std::array::from_fn(|number| number as f32);
    assert_eq!(packet(8, &camera), Some(Packet::FreeCamera { matrix, skip_2d: true }));

    for (kind, data) in [
        (0, &[1, 1][..]),
        (12, &[1, 1]),
        (1, &[1]),
        (1, &[1, 0]),
        (1, &[1, 0x8001]),
        (2, &[1, 0, 0]),
        (2, &[1, 5, 0]),
        (6, &[0, 0]),
        (6, &[0, 0x8001]),
        (8, &camera[..17]),
        (11, &[1, 1, 1]),
    ] {
        assert_eq!(packet(kind, data), None, "{kind} {data:X?}");
    }
    assert_eq!(envelope(1, 3).packet(&[0; 8]), None);
}

#[test]
fn wrong_datagrams() {
    let server = RpcServer::listen_on(0, Arc::default()).unwrap();
    assert!(server.link.socket.local_addr().unwrap().ip().is_loopback());
    let mut client = Client::of(&server);
    // Without a reply: too short, and another size than the header says.
    client.socket.send(&[2; 15]).unwrap();
    client.socket.send(&[[2u32, 1, 3, 9].map(u32::to_le_bytes).as_flattened(), &[0; 8]].concat()).unwrap();
    // Too long.
    client.socket.send(&vec![0; HEADER_SIZE + MAX_DATA + 1]).unwrap();
    // An empty one, for a type there is not, and it goes on.
    client.send(99, &[0, 0], &[]);
    assert_eq!(client.reply(), NONE);
    client.send(3, &[1, 2], &vec![7; MAX_DATA - 8]);
    let (envelope, packet) = server.requests.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!((envelope.id, packet), (client.id, Packet::ProcessList { start: 1, max: 2 }));
    assert!(server.requests.try_recv().is_err());
}

#[test]
fn memory_and_processes() {
    let mut console = Console::new("memory");
    let list = console.ask(3, &[0, 0x7FFF_FFFF]);
    let id = words(&list)[1];
    // Name and title are cut and filled with zeroes; an ELF has no title id.
    assert_eq!(list, [&[1, 0, 0, 0], &id.to_le_bytes()[..], &[0; 8], b"long pro"].concat());
    // The sum of both is too large for 32 bits.
    assert_eq!(console.ask(3, &[1, u32::MAX]), [0; 4]);
    assert_eq!(console.ask(3, &[0, 0]), [0; 4]);

    assert_eq!(console.ask(4, &[0, 0]), [0xFF; 4]);
    // The one that runs is read.
    assert_eq!(words(&console.ask(1, &[CODE, 24])), PROGRAM);
    assert_eq!(console.ask(4, &[1, id]), NONE);
    assert_eq!(console.ask(4, &[0, 0]), id.to_le_bytes());
    let count = console.word(COUNTER);
    assert!(console.word(COUNTER) > count);
    // Where nothing is mapped there are zeroes, up to the largest size.
    let page = console.ask(1, &[CODE + 0xF00, 0x8000]);
    assert_eq!((page.len(), &page[0x2100..]), (0x8000, &[0; 0x5F00][..]));

    // Code that has run: it now counts down.
    assert_eq!(console.ask(2, &[CODE + 8, 4, 0xE241_1001]), NONE);
    assert_eq!(console.word(CODE + 8), 0xE241_1001);
    let count = console.word(COUNTER);
    assert!((console.word(COUNTER).wrapping_sub(count) as i32) < 0);
    // Outside of the regions nothing is written, and nobody is told.
    assert_eq!(console.ask(2, &[0x1FF8_0000, 4, 1]), NONE);

    assert_eq!(console.ask(4, &[1, 0x999]), NONE);
    assert_eq!(console.ask(1, &[CODE, 4]), NONE);
    assert_eq!(console.ask(2, &[CODE, 4, 0]), NONE);
    // A reset ends the choice.
    console.backend.reset().unwrap();
    assert_eq!(console.ask(4, &[0, 0]), [0xFF; 4]);
    assert_eq!(words(&console.ask(1, &[CODE, 24])), PROGRAM);
}

#[test]
fn regions_that_may_be_written() {
    for addr in [0x10_0000, 0x400_0000, 0x800_0000, 0x1000_0000, 0x1400_0000, 0x1C00_0000, 0x1E80_0000, 0x1EC0_0000] {
        assert!(may_write(addr), "{addr:#X}");
    }
    for addr in [0, 0xF_FFFF, 0x400_0001, 0x1000_0001, 0x1C00_0001, 0x1EC0_0001, 0x1F00_0000, 0x3000_0000] {
        assert!(!may_write(addr), "{addr:#X}");
    }
}

#[test]
fn input_is_held() {
    let mut console = Console::new("input");
    let held = |console: &mut Console| console.backend.machine.with::<Hid, _>(|hid, _| hid.input_override()).unwrap();
    assert_eq!(console.ask(11, &[0x803, 0b1111, 0x00EF_013F, 0x0005_FF66]), NONE);
    let input = InputOverride {
        buttons: 0x803,
        home: true,
        power: true,
        touch: Some([319, 239]),
        circle_pad: Some([-0x9A, 5]),
    };
    console.backend.run_frame();
    assert_eq!(held(&mut console), input);
    assert_eq!(console.ask(11, &[0; 4]), NONE);
    assert_eq!(held(&mut console), InputOverride::default());
    // The software renderer has no use for a camera, but the client gets its reply.
    assert_eq!(console.ask(8, &[0; 18]), NONE);
}

#[test]
fn figures() {
    let mut console = Console::new("figures");
    let number = |data: &[u8], index: usize| f64::from_le_bytes(data.as_chunks().0[index]);
    // The host never asked for any.
    assert_eq!(console.ask(7, &[0, 0]), [0; 0x54]);
    let fresh = console.ask(7, &[1, 0]);
    assert_eq!(fresh.len(), 0x54);
    assert!(number(&fresh, 0) > 0.0 && number(&fresh, 2) > 0.0 && number(&fresh, 8) > 0.0);
    // Now they are the last ones, and stay.
    assert_eq!(console.ask(7, &[0, 0]), fresh);
    assert_eq!(console.ask(7, &[2, 0]), NONE);

    let results = PerfResults { system_fps: 1.0, artic_transmitted: 10.0, artic_events: 11, ..PerfResults::default() };
    let data = perf_info(&results);
    assert_eq!((number(&data, 0), number(&data, 9), &data[80..]), (1.0, 10.0, &[11, 0, 0, 0][..]));
}

#[test]
fn states() {
    let mut console = Console::new("states");
    assert_eq!(console.ask(9, &[11, 0]), [0; 4]);
    assert_eq!(console.ask(9, &[10, 0]), [1, 0, 0, 0]);
    let file = crate::save_state::path(&console.backend.machine.dirs, 0, None, 10);
    for _ in 0..500 {
        if file.exists() {
            break;
        }
        console.backend.run_frame();
    }
    assert!(file.exists());
    let saved = console.word(COUNTER);
    for _ in 0..30 {
        console.backend.run_frame();
    }
    let later = console.word(COUNTER);
    assert!(later > saved);
    assert_eq!(console.ask(10, &[10, 0]), [1, 0, 0, 0]);
    console.backend.run_frame();
    assert!(console.word(COUNTER) < later);
}

/// What is asked for after a state happens after it, also where the script does not wait for the reply.
#[test]
fn requests_wait_for_the_state() {
    let mut console = Console::new("order");
    let mut other = Client::of(console.backend.rpc.as_ref().unwrap());
    let marker = COUNTER + 0x100;
    let mut state_then_write = |console: &mut Console, kind: u32, value: u32| {
        other.send(kind, &[1, 0], &[]);
        console.ask(2, &[marker, 4, value]);
        assert_eq!(other.reply(), [1, 0, 0, 0]);
        assert_eq!(console.word(marker), value);
    };
    console.ask(2, &[marker, 4, 1]);
    state_then_write(&mut console, 9, 2);
    // The load does not take the write back.
    state_then_write(&mut console, 10, 3);
    // The write after the save is not in the state.
    assert_eq!(console.ask(10, &[1, 0]), [1, 0, 0, 0]);
    assert_eq!(console.word(marker), 1);

    // One after the other, not one instead of the other.
    other.send(9, &[2, 0], &[]);
    assert_eq!(console.ask(10, &[2, 0]), [1, 0, 0, 0]);
    assert_eq!(other.reply(), [1, 0, 0, 0]);
    assert!(crate::save_state::path(&console.backend.machine.dirs, 0, None, 2).exists());
}

#[test]
fn screenshots() {
    let mut console = Console::new("screenshots");
    let failed = |result: ScreenshotResult| result.info(0, 0, 0);
    assert_eq!(console.ask(5, &[11, 0]), failed(ScreenshotResult::InvalidArgument));
    assert_eq!(console.ask(5, &[1, 4]), failed(ScreenshotResult::InvalidArgument));
    // Nothing taken yet.
    assert_eq!(console.ask(6, &[0, 100]), NONE);

    let raw = console.ask(5, &[2, screenshot_flag::RAW_RGB]);
    assert_eq!(words(&raw), [0, 800, 960, 800 * 960 * 3]);
    let mut pixels = Vec::new();
    while pixels.len() < 800 * 960 * 3 {
        let piece = console.ask(6, &[pixels.len() as u32, 0x8000]);
        assert!(!piece.is_empty());
        pixels.extend(piece);
    }
    assert_eq!(pixels.len(), 800 * 960 * 3);
    assert_eq!(console.ask(6, &[800 * 960 * 3, 1]), NONE);

    let png = console.ask(5, &[0, 0]);
    let [0, 400, 480, size] = words(&png)[..] else { panic!("{png:?}") };
    let data = console.ask(6, &[0, 0x8000]);
    assert_eq!(data.len(), size.min(0x8000) as usize);
    let mut reader = png::Decoder::new(io::Cursor::new(data)).read_info().unwrap();
    let mut decoded = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut decoded).unwrap();
    assert_eq!((reader.info().color_type, decoded.len()), (png::ColorType::Rgb, 400 * 480 * 3));

    // One at a time, and it is not read half done.
    console.backend.rpc.as_ref().unwrap().link.picture.lock().pending = true;
    assert_eq!(console.ask(5, &[1, 0]), failed(ScreenshotResult::Busy));
    assert_eq!(console.ask(6, &[0, 100]), NONE);
}

#[test]
fn a_picture_loses_its_alpha() {
    let mut server = RpcServer::listen_on(0, Arc::default()).unwrap();
    let mut client = Client::of(&server);
    client.send(5, &[0, 0], &[]);
    let (envelope, _) = server.requests.recv_timeout(Duration::from_secs(5)).unwrap();
    let (sender, picture) = channel();
    let send = |width| sender.send(Screenshot { width, height: 2, rgba: vec![1, 2, 3, 255, 4, 5, 6, 0] }).unwrap();
    send(1);
    server.link.finish_screenshot(&envelope, &picture, true);
    assert_eq!(client.reply(), ScreenshotResult::Success.info(1, 2, 6));
    assert_eq!(server.link.picture.lock().data, [1, 2, 3, 4, 5, 6]);
    // No picture can be that wide with so few pixels.
    send(3);
    server.link.finish_screenshot(&envelope, &picture, false);
    assert_eq!(client.reply(), ScreenshotResult::EncodeFailed.info(0, 0, 0));

    // It does not wait for its picture once the server closes, and answers before that is over.
    server.link.picture.lock().pending = true;
    let link = server.link.clone();
    server.encoder = Some(thread::spawn(move || link.finish_screenshot(&envelope, &picture, false)));
    let start = Instant::now();
    drop(server);
    assert!(start.elapsed() < SCREENSHOT_PATIENCE / 2);
    assert_eq!(client.reply(), ScreenshotResult::Timeout.info(0, 0, 0));
}

#[test]
fn a_script_does_not_wait_a_frame_for_each_reply() {
    let mut console = Console::new("speed");
    let mut client = Client::of(console.backend.rpc.as_ref().unwrap());
    let script = thread::spawn(move || {
        for _ in 0..200 {
            client.send(1, &[CODE, 4], &[]);
            assert_eq!(words(&client.reply()), PROGRAM[..1]);
        }
    });
    let mut frames = 0;
    while !script.is_finished() {
        assert_eq!(console.backend.run_frame(), RunOutcome::Frame);
        frames += 1;
    }
    script.join().unwrap();
    assert!(frames < 150, "{frames}");
}
