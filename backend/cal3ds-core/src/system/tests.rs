// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-system`: whole consoles that run small programs, with the real kernel, software renderer and DSP, and
//! the scheduler with processors that follow a script.

use super::*;
use cal3ds_api::dsp::{DspEvent, DspPipe, DspPort, Record, StereoFrame};
use cal3ds_api::gpu::{FramebufferInfo, GpuWait, GxCommand, RaisedInterrupt, RasterizerHooks, ResetReason};
use cal3ds_api::host::InputState;
use cal3ds_api::regions::{HEAP_VADDR, PAGE_SIZE};
use cal3ds_api::settings::{GraphicsApi, InitClock, InitTicks, LatencyMode, SinkType};
use cal3ds_api::{Halt, KRef, State, StateError, VAddr};
use cal3ds_cpu::interface::RunContext;
use cal3ds_fs::LoadResult;
use cal3ds_hle::ac::Ac;
use cal3ds_hle::loader_api::FileType;
use cal3ds_hle::sm::Sm;
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::header;
use cal3ds_kernel::objects::{LimitCategory, NewThread};
use cal3ds_kernel::process::{CodeSet, Segment, VmaState, perm};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::save_state::{list, path};

const TITLE: u64 = 0x0004_0000_0000_1234;
const ENTRY: VAddr = VAddr(0x10_0000);
const COUNTER: VAddr = VAddr(HEAP_VADDR);

/// mov r4, #0x08000000;  loop: ldr r1, [r4];  add r1, r1, #1;  str r1, [r4]
const COUNT: [u32; 4] = [0xE3A0_4302, 0xE594_1000, 0xE281_1001, 0xE584_1000];
/// Counts, sleeps for a millisecond, and again.
const SLEEPER: [u32; 8] = [COUNT[0], COUNT[1], COUNT[2], COUNT[3], 0xE3A0_0601, 0xE3A0_1000, 0xEF00_000A, 0xEAFF_FFF8];
/// Never sleeps.
const SPINNER: [u32; 5] = [COUNT[0], COUNT[1], COUNT[2], COUNT[3], 0xEAFF_FFFB];
/// Counts once, then `udf`, then counts for ever.
const CRASHER: [u32; 6] = [COUNT[0], COUNT[1], COUNT[2], COUNT[3], 0xE7F0_00F0, 0xEAFF_FFFA];
/// svcBreak(USER), then like the spinner.
const BREAKER: [u32; 7] = [0xE3A0_0002, 0xEF00_003C, COUNT[0], COUNT[1], COUNT[2], COUNT[3], 0xEAFF_FFFB];
/// Reads from an address with nothing there, then like the spinner.
const STRAY: [u32; 7] = [0xE3A0_2000, 0xE592_1000, COUNT[0], COUNT[1], COUNT[2], COUNT[3], 0xEAFF_FFFB];
/// Finds `ac:u` through `srv:`, asks it for the Wi-Fi status, and keeps the reply. See `guest_program` in `cal3ds-hle`.
#[rustfmt::skip]
const ASKER: [u32; 29] = [
    0xE28F_1044, 0xEF00_002D, 0xE1A0_4001, 0xEE1D_5F70, 0xE285_5080, 0xE28F_0038, 0xE890_004F, 0xE885_004F, 0xE1A0_0004,
    0xFA00_000F, 0xE595_700C, 0xE3A0_080D, 0xE585_0000, 0xE1A0_0007, 0xFA00_000A, 0xE895_0007, 0xE3A0_3302, 0xE883_0007,
    0xEF00_0009, 0x3A76_7273, 0x0000_0000, 0x0005_0100, 0x753A_6361, 0x0000_0000, 0x0000_0004, 0x0000_0000, 0xDF32_B500,
    0xD100_2800, 0xDE00_BD00,
];

/// What a loader leaves in the machine for the services, beside the process.
struct Registered;

/// The file is the program.
struct Program {
    path: PathBuf,
}
impl AppLoader for Program {
    fn file_type(&self) -> FileType {
        FileType::Elf
    }
    fn path(&self) -> &Path {
        &self.path
    }
    fn program_id(&mut self) -> LoadResult<u64> {
        Ok(TITLE)
    }
    fn load(&mut self, m: &mut Machine) -> LoadResult<KRef> {
        m.ext.insert(Registered);
        let mut memory = fs::read(&self.path).map_err(|_| LoadError::Error)?;
        memory.resize(PAGE_SIZE as usize, 0);
        let segment = Segment { offset: 0, addr: ENTRY, size: PAGE_SIZE };
        let segments = [segment, Segment::default(), Segment::default()];
        let code = CodeSet { name: "game".into(), program_id: TITLE, segments, entry: ENTRY, memory };
        let process = m.kernel.create_process(&m.timing, code);
        let limit = m.kernel.limit(LimitCategory::Application).and_then(|limit| m.kernel.strong(limit));
        m.kernel.get_mut::<Process>(process.id()).unwrap().resource_limit = limit;
        m.run_process(process.id(), 48, PAGE_SIZE).unwrap();
        let rw = perm::READ | perm::WRITE;
        m.kernel.heap_allocate(process.id(), COUNTER, 4 * PAGE_SIZE, rw, VmaState::Private, false).unwrap();
        Ok(process)
    }
}

#[derive(Default)]
struct Listener(Mutex<Vec<String>>, Mutex<Vec<[u8; 4]>>);
impl Host for Listener {
    fn input(&self) -> InputState {
        InputState::default()
    }
    fn event(&self, event: HostEvent) {
        self.0.lock().push(match event {
            HostEvent::InfoLed(color) => return self.1.lock().push(color),
            HostEvent::Message(text) => format!("message: {text}"),
            HostEvent::StateDone { error: Some(text) } => format!("state: {text}"),
            HostEvent::GuestError { text, .. } => format!("error: {text}"),
            HostEvent::Exited => "exited".into(),
            HostEvent::MovieOver => "movie: over".into(),
            HostEvent::Refresh(rate) => format!("rate: {rate}"),
            HostEvent::ShaderCacheCrash { title_id } => format!("shaders: {title_id:X}"),
            _ => return,
        });
    }
}

const TEST_PARTS: Parts = Parts {
    loaders: Loaders { open: |path, _, _| Ok(Box::new(Program { path: path.into() })) },
    services: |m, _, _, _| {
        _ = install::<Sm>(m);
        _ = install::<Ac>(m);
        m.ext.insert(LleModules::default());
        Ok(())
    },
    cheats: |_| {},
};

struct Console {
    backend: Backend,
    host: Arc<Listener>,
    folder: PathBuf,
}
impl Drop for Console {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.folder);
    }
}

fn settings() -> Settings {
    Settings {
        use_cpu_jit: false,
        graphics_api: GraphicsApi::Software,
        output_type: SinkType::Null,
        frame_limit: 0.0,
        // The clock of the DSP would follow the speed of the host.
        enable_realtime_audio: false,
        is_new_3ds: false,
        init_ticks_type: InitTicks::Fixed,
        init_clock: InitClock::FixedTime,
        ..Settings::default()
    }
}

impl Console {
    fn new(name: &str, program: &[u32]) -> Self {
        Self::with(name, program, settings())
    }
    fn with(name: &str, program: &[u32], settings: Settings) -> Self {
        Self::with_movie(name, program, settings, None)
    }
    fn with_movie(name: &str, program: &[u32], settings: Settings, movie: Option<MovieRequest>) -> Self {
        let folder = std::env::temp_dir().join(format!("cal3ds-core-{}-{name}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let dump = folder.join("program");
        fs::write(&dump, bytemuck::cast_slice(program)).unwrap();
        let host = Arc::new(Listener::default());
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
            movie,
        };
        let backend = Backend::open_with(request, host.clone(), [None, None], TEST_PARTS).unwrap();
        Self { backend, host, folder }
    }
    fn frames(&mut self, count: usize) {
        for _ in 0..count {
            assert_eq!(self.backend.run_frame(), RunOutcome::Frame, "{:?}", self.heard());
        }
    }
    fn words<const N: usize>(&self) -> [u32; N] {
        let kernel = &self.backend.machine.kernel;
        let process = kernel.process_on(0).unwrap();
        kernel.get::<Process>(process).unwrap().vm.space.read(COUNTER)
    }
    fn count(&self) -> u32 {
        self.words::<1>()[0]
    }
    fn state(&mut self) -> Vec<u8> {
        let mut state = Vec::new();
        self.backend.write_state(StateMode::SaveState, &mut state);
        state
    }
    fn heard(&self) -> Vec<String> {
        std::mem::take(&mut self.host.0.lock())
    }
    fn send(&self, command: HostCommand) {
        self.backend.handle().send(command);
    }
    fn slot_file(&self, slot: u32) -> PathBuf {
        path(&self.backend.machine.dirs, TITLE, None, slot)
    }
}

#[test]
fn a_movie_starts_with_the_title() {
    let folder = std::env::temp_dir().join(format!("cal3ds-core-{}-movies", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join("a.ctm");
    let request = |record_as| Some(MovieRequest { path: path.clone(), record_as, read_only: true });
    let clock = |settings: Settings, movie| Console::with_movie("movie", &SLEEPER, settings, movie);

    let mut console = clock(Settings { init_time: 86_400, ..settings() }, request(Some("me".into())));
    console.frames(2);
    let ticks = console.backend.machine.timing.global_ticks();
    let (mut pad, mut circle) = (1, (2, 3));
    console.backend.machine.ext.get_mut::<Movie>().unwrap().handle_pad(&mut pad, &mut circle);
    // Slots of a movie have its number in their names.
    console.send(HostCommand::SaveState(1));
    console.frames(1);
    assert!(!console.slot_file(1).exists());
    let id = console.backend.machine.ext.get::<Movie>().unwrap().id();
    assert!(self::path(&console.backend.machine.dirs, TITLE, id, 1).exists());
    // Its end writes it, or that of the session.
    assert!(!path.exists());
    console.send(HostCommand::StopMovie);
    console.send(HostCommand::StopMovie);
    console.send(HostCommand::SaveState(2));
    console.frames(1);
    assert_eq!(console.heard(), ["movie: over"]);
    let movie = Movie::metadata(&path).unwrap();
    assert_eq!((movie.program_id, &*movie.author, movie.inputs), (TITLE, "me", 1));
    assert!(console.slot_file(2).exists());
    drop(console);

    // Its clock counts, not that of the settings.
    let mut console = clock(Settings { init_ticks_override: 5_000_000, ..settings() }, request(None));
    console.frames(2);
    assert_eq!(console.backend.machine.timing.global_ticks(), ticks);
    (pad, circle) = (0, (0, 0));
    console.backend.machine.ext.get_mut::<Movie>().unwrap().handle_pad(&mut pad, &mut circle);
    assert_eq!((pad, circle, console.heard()), (1, (2, 3), vec!["movie: over".into()]));
    drop(console);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_program_runs_in_frames() {
    let mut console = Console::new("frames", &SLEEPER);
    let start = console.backend.machine.timing.global_ticks();
    console.frames(3);
    let passed = console.backend.machine.timing.global_ticks() - start;
    assert!((3 * 4_481_136..3 * 4_481_136 + 2_000_000).contains(&passed), "{passed}");
    // One each millisecond, and a frame has 16.7.
    assert!((45..=51).contains(&console.count()), "{}", console.count());
    assert!(console.backend.perf().system_fps > 0.0);
}

#[test]
fn a_program_talks_to_a_service() {
    for use_fastinterp in [false, true] {
        let name = format!("asker{use_fastinterp}");
        let mut console = Console::with(&name, &ASKER, Settings { use_fastinterp, ..settings() });
        console.frames(4);
        assert_eq!(console.words(), [header(0xD, 2, 0), 0, 1]);
    }
}

#[test]
fn both_models_have_their_cores() {
    for (is_new_3ds, cores, mode) in [(false, 2, MemoryMode::Prod), (true, 4, MemoryMode::NewProd)] {
        let mut console = Console::with(&format!("model{cores}"), &SLEEPER, Settings { is_new_3ds, ..settings() });
        console.frames(2);
        assert_eq!(console.backend.cores.len(), cores);
        assert_eq!(console.backend.machine.kernel.memory.mode, mode);
        // The model stays until a reset.
        console.send(HostCommand::Settings(Arc::new(Settings { is_new_3ds: !is_new_3ds, ..settings() })));
        console.frames(1);
        assert_eq!(console.backend.cores.len(), cores);
        assert_eq!(console.backend.machine.settings.is_new_3ds, is_new_3ds);
        console.send(HostCommand::Reset);
        console.frames(2);
        assert_eq!(console.backend.cores.len(), 6 - cores);
        assert_eq!(console.backend.machine.kernel.memory.mode.is_new_3ds(), !is_new_3ds);
        assert_eq!(console.backend.machine.settings.is_new_3ds, !is_new_3ds);
        assert!(console.count() > 0);
    }
}

#[test]
fn a_reset_to_another_model_leaves_nothing_behind() {
    let new_3ds = || Settings { is_new_3ds: true, ..settings() };
    let mut fresh = Console::with("model-fresh", &SLEEPER, new_3ds());
    let mut console = Console::with("model-back", &SLEEPER, new_3ds());
    console.frames(3);
    // The last byte that only a New 3DS has.
    let last = PAddr(cal3ds_api::regions::FCRAM_N3DS_PADDR_END - 1);
    console.backend.machine.mem.write_phys(last, &[7]);
    for settings in [settings(), new_3ds()] {
        console.backend.apply_settings(Arc::new(settings));
        console.backend.reset().unwrap();
        console.backend.machine.kernel.ipc.records.clear();
    }
    assert!(console.state() == fresh.state());
}

#[test]
fn a_state_of_the_other_model_loads() {
    for is_new_3ds in [false, true] {
        let model = |is_new_3ds| Settings { is_new_3ds, ..settings() };
        let mut old = Console::with(&format!("model-from-{is_new_3ds}"), &SLEEPER, model(is_new_3ds));
        old.frames(6);
        old.backend.save_slot(1).unwrap();
        let count = old.count();

        let mut console = Console::with(&format!("model-to-{is_new_3ds}"), &SLEEPER, model(!is_new_3ds));
        console.frames(2);
        fs::create_dir_all(console.slot_file(1).parent().unwrap()).unwrap();
        fs::copy(old.slot_file(1), console.slot_file(1)).unwrap();
        assert!(matches!(&console.backend.states()[..], [state] if state.slot == 1 && state.loads));
        // The app keeps its handle, and with it the GPU.
        let handle = console.backend.handle();
        console.backend.load_slot(1).unwrap();
        assert!(Arc::ptr_eq(handle.gpu(), console.backend.handle().gpu()));
        assert_eq!(console.count(), count);
        assert_eq!(console.backend.cores.len(), if is_new_3ds { 4 } else { 2 });
        // What a program is told, and what stays when the settings change in between.
        console.backend.apply_settings(Arc::new(model(!is_new_3ds)));
        assert_eq!(console.backend.machine.settings.is_new_3ds, is_new_3ds);
        old.backend.load_slot(1).unwrap();
        old.frames(4);
        console.frames(4);
        assert!(console.count() > count);
        assert!(old.state() == console.state());

        // A damaged one is found out before the console goes.
        let cut = console.state();
        console.backend.reset().unwrap();
        assert_eq!(console.backend.cores.len(), if is_new_3ds { 2 } else { 4 });
        console.frames(3);
        let count = console.count();
        let result = console.backend.read_state(StateMode::SaveState, &cut[..cut.len() - 1]);
        assert_eq!(result, Err(StateError::Truncated));
        assert_eq!(console.count(), count);
        assert_eq!(console.heard(), [""; 0]);
    }
}

#[test]
fn the_room_hears_that_the_title_ended() {
    use cal3ds_net::room::{Room, RoomInfo, RoomOptions};
    use cal3ds_net::room_member::JoinOptions;
    let info = RoomInfo { name: "Room".into(), member_slots: 4, ..Default::default() };
    let room = Room::create(RoomOptions { info, bind_address: "127.0.0.1".into(), ..Default::default() }).unwrap();
    let member = RoomMember::new();
    member.join(JoinOptions { nickname: "Anna".into(), port: room.info().port, ..Default::default() });
    let plays = |id| {
        let end = Instant::now() + Duration::from_secs(20);
        while !room.members().first().is_some_and(|member| member.game.id == id) {
            assert!(Instant::now() < end, "the room never heard of {id:X}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let play = || {
        member.send_game(&GameInfo { name: "Game".into(), id: TITLE });
        plays(TITLE);
    };
    let mut console = Console::new("room", &SLEEPER);
    console.backend.setup.room = Some(member.clone());
    play();
    // The next title may have no name, so nobody would say that this one is over.
    console.backend.reset().unwrap();
    plays(0);
    play();
    drop(console);
    plays(0);
}

#[test]
fn the_led_does_not_outlive_the_title() {
    let mut console = Console::new("led", &SLEEPER);
    let host = console.host.clone();
    let is_dark = || host.1.lock().drain(..).next_back() == Some([0, 0, 0, 0xFF]);
    host.event(HostEvent::InfoLed([0xFF; 4]));
    console.backend.reset().unwrap();
    assert!(is_dark());
    host.event(HostEvent::InfoLed([0xFF; 4]));
    drop(console);
    assert!(is_dark());
}

#[test]
fn a_shader_cache_that_crashed_is_a_question() {
    let mut console = Console::new("shader-crash", &SLEEPER);
    console.frames(1);
    console.backend.machine.ext.insert(ShaderCacheCrash { title_id: TITLE });
    assert_eq!(console.backend.run_frame(), RunOutcome::Fault);
    assert_eq!(console.heard(), [format!("shaders: {TITLE:X}")]);
    // The user goes on, and is asked once.
    let count = console.count();
    console.frames(2);
    assert!(console.count() > count && console.heard().is_empty());
}

#[test]
fn a_request_breaks_off_the_wait_for_a_frame() {
    for latency_mode in [LatencyMode::Standard, LatencyMode::LowLatency] {
        let settings = Settings { frame_limit: 100.0, latency_mode, ..settings() };
        let mut console = Console::with(&format!("wait-{latency_mode:?}"), &SLEEPER, settings);
        // As with a listener, which the test has none of.
        let (work, waits) = (console.backend.work.clone(), Arc::new(Mutex::new(Vec::new())));
        let (waiting, noted) = (work.clone(), waits.clone());
        console.backend.limiter.set_wait_callback(Some(Box::new(move |deadline| {
            waiting.wait_for_rest(deadline);
            noted.lock().push((deadline, Instant::now() < deadline));
        })));
        let mut broke_off = 0;
        // On a busy computer the console may be late for a while, and then it does not wait.
        for _ in 0..2_000 {
            if broke_off == 5 {
                break;
            }
            work.notify();
            console.frames(1);
            // The renderer sees nothing of it.
            assert!(console.backend.machine.pacing.emulated_us.load(Relaxed) > 10_000);
            let waits = std::mem::take(&mut *waits.lock());
            if let Some(&(deadline, true)) = waits.first() {
                // The frame took its time all the same, and not twice.
                assert!(Instant::now() >= deadline && waits.len() == 1, "{waits:?}");
                assert!(console.backend.limiter.last_interval().0 > Duration::from_millis(10));
                broke_off += 1;
            }
        }
        assert_eq!(broke_off, 5);
    }
}

#[test]
fn work_is_pending_once() {
    let work = Arc::new(PendingWork::default());
    let soon = || Instant::now() + Duration::from_millis(5);
    assert!(!work.wait_until(soon()));
    work.notify();
    work.notify();
    assert!(work.wait_until(soon()) && !work.wait_until(soon()));
    let other = work.clone();
    let thread = std::thread::spawn(move || other.wait_until(Instant::now() + Duration::from_secs(60)));
    work.notify();
    assert!(thread.join().unwrap());
}

#[test]
fn a_state_brings_everything_back() {
    let mut console = Console::new("round-trip", &SPINNER);
    console.frames(5);
    let state = console.state();
    let count = console.count();
    let mut again = || {
        console.backend.read_state(StateMode::SaveState, &state).unwrap();
        assert_eq!(console.count(), count);
        console.frames(5);
        assert!(console.count() > count);
        console.state()
    };
    let (first, second) = (again(), again());
    assert!(first == second, "the same state went on in two ways");
    assert!(first != state);
    assert_eq!(console.heard(), [""; 0]);
}

#[test]
fn a_state_goes_into_a_fresh_console() {
    let mut old = Console::new("from", &SLEEPER);
    old.frames(6);
    let state = old.state();
    let mut new = Console::new("to", &SLEEPER);
    new.backend.read_state(StateMode::SaveState, &state).unwrap();
    old.backend.read_state(StateMode::SaveState, &state).unwrap();
    old.frames(4);
    new.frames(4);
    assert_eq!(old.count(), new.count());
    assert!(old.state() == new.state());
}

#[test]
fn a_state_of_another_memory_mode_makes_its_console() {
    let mut console = Console::new("other-mode", &SLEEPER);
    console.frames(6);
    let (state, count) = (console.state(), console.count());
    console.backend.machine.ext.insert(Chainload { memory_mode: Some(MemoryMode::Dev1), ..Chainload::default() });
    console.frames(2);
    assert_eq!(console.backend.machine.kernel.memory.mode, MemoryMode::Dev1);
    let mut again = || {
        console.backend.read_state(StateMode::SaveState, &state).unwrap();
        assert_eq!(console.backend.machine.kernel.memory.mode, MemoryMode::Prod);
        assert_eq!(console.count(), count);
        // Or the title would be without its RomFS.
        assert!(console.backend.machine.ext.get::<Registered>().is_some());
        console.frames(4);
        assert!(console.count() > count);
        console.state()
    };
    // The first time in a new console, the second in the same.
    let (first, second) = (again(), again());
    assert!(first == second);
    assert_eq!(console.heard(), [""; 0]);
}

#[test]
fn slots() {
    let mut console = Console::new("slots", &SLEEPER);
    console.frames(3);
    let saved = console.count();
    console.send(HostCommand::SaveState(2));
    console.frames(5);
    assert!(console.count() > saved);
    let states = list(&console.backend.machine.dirs, TITLE, None);
    assert!(matches!(&states[..], [state] if state.slot == 2 && state.loads && !state.build.is_empty()), "{states:?}");
    assert!(states[0].time.elapsed().unwrap() < Duration::from_secs(600));
    assert!(console.slot_file(2).ends_with("0004000000001234.02.cst"));

    console.backend.load_slot(2).unwrap();
    assert_eq!(console.count(), saved);
    assert_eq!(console.heard(), [""; 0]);
    console.send(HostCommand::LoadState(3));
    console.frames(1);
    assert_eq!(console.heard(), ["state: Load of slot 3 failed: there is no state in this slot"]);
}

#[test]
fn bad_files_leave_the_title_alone() {
    let mut console = Console::new("bad-files", &SLEEPER);
    console.frames(3);
    console.backend.save_slot(0).unwrap();
    let good = fs::read(console.slot_file(0)).unwrap();
    console.frames(3);
    let (count, ticks) = (console.count(), console.backend.machine.timing.global_ticks());

    let changed = |at: usize| {
        let mut file = good.clone();
        file[at] ^= 0x55;
        file
    };
    let cases = [
        ("cut", good[..good.len() - 9].to_vec(), true),
        ("only a header", good[..256].to_vec(), true),
        ("no whole header", good[..100].to_vec(), false),
        ("damaged", changed(good.len() / 2), true),
        ("checksum", changed(good.len() - 1), true),
        ("no zstd", changed(256), true),
        ("another format", changed(0), true),
        ("another version", changed(4), true),
        ("another title", changed(8), true),
    ];
    for (name, file, is_listed) in cases {
        fs::write(console.slot_file(0), file).unwrap();
        assert!(console.backend.load_slot(0).is_err(), "{name}");
        assert_eq!((console.count(), console.backend.machine.timing.global_ticks()), (count, ticks), "{name}");
        let states = list(&console.backend.machine.dirs, TITLE, None);
        assert_eq!(states.len(), usize::from(is_listed), "{name}");
        if name.starts_with("another") {
            assert!(!states[0].loads, "{name}");
        }
    }
    fs::write(console.slot_file(0), &good).unwrap();
    console.backend.load_slot(0).unwrap();
    console.frames(3);
    assert_eq!(console.count(), count);
}

#[test]
fn a_state_that_fails_in_the_middle_starts_the_title_again() {
    let mut console = Console::new("middle", &SLEEPER);
    console.frames(20);
    let (mut state, before) = (console.state(), console.count());
    assert!(console.backend.read_state(StateMode::SaveState, &state[..state.len() - 1]) == Err(StateError::Truncated));
    assert_eq!(console.count(), before);
    // The tag of the DSP comes after kernel and services.
    let at = state.windows(4).position(|tag| tag == b"DSPh").unwrap();
    state[at] = b'?';
    assert!(console.backend.read_state(StateMode::SaveState, &state).is_err());
    console.frames(2);
    assert!((1..before).contains(&console.count()));
}

#[test]
fn a_state_waits_for_work_in_flight() {
    let mut console = Console::new("in-flight", &SLEEPER);
    console.frames(1);
    // A real count is made again with each slice, so nothing runs here.
    console.backend.machine.kernel.async_pending = 1;
    console.backend.handle_command(HostCommand::SaveState(1));
    console.backend.handle_command(HostCommand::SaveState(2));
    console.backend.handle_pending_state();
    assert_eq!(console.heard(), ["state: A pending save state operation has not finished yet"]);
    assert!(!console.slot_file(1).exists());
    // A pause does not count, since nothing ends in it.
    console.backend.pending_state.as_mut().unwrap().2 -= STATE_PATIENCE;
    console.backend.pause(true);
    console.backend.handle_pending_state();
    console.backend.pause(false);
    console.backend.handle_pending_state();
    assert!(console.backend.pending_state.is_some() && console.heard().is_empty());
    // It has waited too long.
    console.backend.pending_state.as_mut().unwrap().2 -= STATE_PATIENCE;
    console.backend.handle_pending_state();
    let expected = "state: Cannot perform save state operation due to pending async operations";
    assert_eq!(console.heard(), [expected]);
    assert!(console.backend.pending_state.is_none());

    console.backend.handle_command(HostCommand::SaveState(1));
    console.backend.handle_pending_state();
    assert!(!console.slot_file(1).exists());
    console.backend.machine.kernel.async_pending = 0;
    console.backend.handle_pending_state();
    assert!(console.slot_file(1).exists() && !console.slot_file(2).exists());
}

#[test]
fn a_reset_starts_over() {
    let mut console = Console::new("reset", &SLEEPER);
    let fresh = console.state();
    console.frames(10);
    let before = console.count();
    console.backend.machine.kernel.ipc.recording = true;
    console.send(HostCommand::Reset);
    console.frames(1);
    assert!((1..before).contains(&console.count()));
    assert!(console.backend.machine.kernel.ipc.recording);

    // Nothing of the title before is left, in memory or in the GPU.
    console.backend.reset().unwrap();
    assert!(console.state() == fresh);

    // Another program asks for a title.
    let next = console.folder.join("next");
    fs::write(&next, bytemuck::cast_slice(&ASKER)).unwrap();
    console.backend.machine.ext.insert(Chainload { path: next.clone(), ..Chainload::default() });
    console.frames(5);
    assert_eq!(console.words(), [header(0xD, 2, 0), 0, 1]);

    fs::remove_file(next).unwrap();
    console.send(HostCommand::Reset);
    assert_eq!(console.backend.run_frame(), RunOutcome::Exited);
    assert_eq!(console.heard(), ["error: the game file is not there"]);
}

#[test]
fn pause_and_stop() {
    let mut console = Console::new("pause", &SLEEPER);
    console.frames(2);
    let count = console.count();
    console.send(HostCommand::Pause(true));
    for _ in 0..3 {
        assert_eq!(console.backend.run_frame(), RunOutcome::Paused);
    }
    // A state can be saved meanwhile.
    console.send(HostCommand::SaveState(4));
    assert_eq!(console.backend.run_frame(), RunOutcome::Paused);
    assert!(console.count() == count && console.slot_file(4).exists());
    console.send(HostCommand::Pause(false));
    console.frames(2);
    assert!(console.count() > count);

    console.backend.machine.ext.insert(ShutdownRequest);
    assert_eq!(console.backend.run_frame(), RunOutcome::Exited);
    assert_eq!(console.backend.run_frame(), RunOutcome::Exited);
    assert_eq!(console.heard(), ["exited"]);
    let mut console = Console::new("stop", &SLEEPER);
    console.send(HostCommand::Stop);
    assert_eq!(console.backend.run_frame(), RunOutcome::Exited);
}

/// The mod that asked for more is not there any more.
#[test]
fn the_display_goes_back_to_60() {
    let mut console = Console::new("rate", &SLEEPER);
    console.frames(2);
    assert!(console.heard().is_empty());
    console.backend.machine.ext.get::<Arc<cal3ds_video::gpu::Gpu>>().unwrap().set_refresh_multiplier(2);
    console.frames(3);
    assert_eq!(console.heard(), ["rate: 60"]);
}

#[test]
fn faults_are_reported() {
    let cases = [
        ("crash", &CRASHER[..], "Undefined Instruction", 1),
        ("break", &BREAKER[..], "Reason: USER", 0),
        ("stray", &STRAY[..], "Unmapped Read", 0),
    ];
    for (name, program, text, count) in cases {
        let enable_exception_handler = true;
        let mut console = Console::with(name, program, Settings { enable_exception_handler, ..settings() });
        assert_eq!(console.backend.run_frame(), RunOutcome::Fault, "{name}");
        let heard = console.heard();
        assert!(matches!(&heard[..], [error] if error.contains(text) && error.contains("Process: game")), "{heard:?}");
        // The interpreter runs the block to its end after a bad access.
        assert!(console.count() == count || name == "stray" && console.count() == 1, "{name}");
        // If the user does not want to hear of it, the program goes on.
        console.backend.exceptions.ignore = true;
        console.frames(2);
        assert!(console.count() > 1000 && console.heard().is_empty(), "{name}");
    }
    // Without the handler an access is only logged.
    let mut console = Console::new("stray-off", &STRAY);
    console.frames(1);
    assert!(console.count() > 1000);
    // A handler that comes while the title runs.
    console.backend.apply_settings(Arc::new(Settings { enable_exception_handler: true, ..settings() }));
    console.backend.cores[0].state.ctx.r[15] = ENTRY.0;
    let thread = console.backend.machine.kernel.thread_on(0);
    assert!(thread.is_some());
    assert_eq!(console.backend.run_frame(), RunOutcome::Fault);
}

#[test]
fn a_program_chooses_the_speed() {
    let mut console = Console::new("speed", &SLEEPER);
    console.backend.machine.frame_limit_override = Some(12_345.0);
    console.frames(1);
    assert_eq!(console.backend.machine.settings.frame_limit, 12_345.0);
    console.send(HostCommand::Settings(Arc::new(settings())));
    console.frames(1);
    assert_eq!(console.backend.machine.settings.frame_limit, 12_345.0);
    console.send(HostCommand::Settings(Arc::new(Settings { frame_limit: 54_321.0, ..settings() })));
    console.frames(1);
    assert_eq!(console.backend.machine.settings.frame_limit, 54_321.0);
}

/// Runs as many ticks as its script says, or all it is given.
struct Scripted {
    log: Arc<Mutex<Vec<(usize, u64)>>>,
    script: Vec<u64>,
}
impl CpuCore for Scripted {
    fn run(&mut self, _: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        let given = cx.env.ticks_left();
        self.log.lock().push((cx.core, given));
        let before = cx.env.kernel_facts().unwrap();
        assert!(before.thread_id != 0 && before.handle_epoch.is_some() && before.clock_scale == 1.0);
        let ran = if self.script.is_empty() { given } else { self.script.remove(0) };
        cx.env.add_ticks(ran);
        assert_eq!(cx.env.kernel_facts().unwrap().ticks, before.ticks + ran);
        Halt::SliceEnd
    }
    fn step(&mut self, _: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        self.log.lock().push((cx.core, 1));
        cx.env.add_ticks(1);
        Halt::SliceEnd
    }
    fn invalidate_code(&mut self, _: VAddr, _: u32) {}
    fn clear_code(&mut self) {}
}

/// Core 0 runs as `first` says, and core 1 as `second` says, or has nothing to run.
fn scripted(name: &str, first: &[u64], second: Option<&[u64]>) -> (Console, Arc<Mutex<Vec<(usize, u64)>>>) {
    let mut console = Console::new(name, &SPINNER);
    let log = Arc::new(Mutex::new(Vec::new()));
    let scripts = [first, second.unwrap_or_default()];
    for (core, script) in console.backend.cores.iter_mut().zip(scripts) {
        core.cpu = Box::new(Scripted { log: log.clone(), script: script.to_vec() });
    }
    if second.is_some() {
        let m = &mut console.backend.machine;
        let owner = m.kernel.process_on(0).unwrap();
        let (name, stack_top) = ("second".into(), COUNTER.offset(0x1000));
        let new = NewThread { name, entry: ENTRY, priority: 48, arg: 0, processor: 1, stack_top, owner, ready: true };
        m.kernel.create_thread(&mut m.timing, new).unwrap();
    }
    (console, log)
}

fn ticks(console: &Console) -> [i64; 2] {
    let timing = &console.backend.machine.timing;
    [0, 1].map(|core| timing.ticks_of(core))
}

#[test]
fn a_core_that_gives_up_early_shortens_the_round() {
    let (mut console, log) = scripted("early", &[1000], Some(&[]));
    let [start, _] = ticks(&console);
    assert!(console.backend.run_slice(false));
    let slice = cal3ds_kernel::timing::MAX_SLICE as u64;
    assert_eq!(*log.lock(), [(0, slice), (1, 1000)]);
    assert_eq!(ticks(&console), [start + 1000; 2]);

    // One without a thread waits that long and no longer.
    let (mut console, log) = scripted("early-idle", &[700], None);
    let [start, _] = ticks(&console);
    console.backend.run_slice(false);
    assert_eq!(*log.lock(), [(0, slice)]);
    assert_eq!(ticks(&console), [start + 700; 2]);
}

#[test]
fn a_core_that_is_behind_catches_up_alone() {
    let (mut console, log) = scripted("behind", &[1000], Some(&[400]));
    let [start, _] = ticks(&console);
    console.backend.run_slice(false);
    assert_eq!(ticks(&console), [start + 1000, start + 400]);
    log.lock().clear();
    console.backend.run_slice(false);
    assert_eq!(*log.lock(), [(1, 600)]);
    assert_eq!(ticks(&console), [start + 1000; 2]);

    // A few ticks do not count.
    let (mut console, log) = scripted("slack", &[1000], Some(&[950]));
    console.backend.run_slice(false);
    log.lock().clear();
    console.backend.run_slice(false);
    assert_eq!(log.lock().iter().map(|(core, _)| *core).collect::<Vec<_>>(), [0, 1]);
}

#[test]
fn an_event_does_not_cut_a_round_below_the_least() {
    for (least, first) in [(0, 500), (2000, 2000)] {
        let (mut console, log) = scripted("least", &[], Some(&[]));
        console.backend.rounds.least = least;
        let m = &mut console.backend.machine;
        let event = m.register_event("test", |_, _, _| {});
        m.timing.schedule(500, event, 0, Some(1));
        console.backend.run_slice(false);
        assert_eq!(*log.lock(), [(0, first), (1, 500)]);
    }
}

#[test]
fn an_idle_core_that_is_behind_stops_at_its_event() {
    let (mut console, log) = scripted("idle-behind", &[], None);
    console.backend.run_slice(false);
    log.lock().clear();
    let m = &mut console.backend.machine;
    let event = m.register_event("test", |m, _, _| m.ext.insert(m.timing.ticks_of(1)));
    // Core 0 is ahead by itself.
    m.run_events(0);
    m.run_events(1);
    m.timing.begin_slice(0, 5000);
    m.timing.add_instructions(5000);
    let start = m.timing.ticks_of(1);
    m.timing.schedule(2000, event, 0, Some(1));
    console.backend.run_slice(false);
    assert_eq!(ticks(&console), [start + 5000, start + 2000]);
    assert!(log.lock().is_empty());
    console.backend.run_slice(false);
    assert_eq!(console.backend.machine.ext.get::<i64>(), Some(&(start + 2000)));
    assert_eq!(ticks(&console), [start + 5000; 2]);
}

#[test]
fn single_steps() {
    let (mut console, log) = scripted("steps", &[], Some(&[]));
    console.backend.run_slice(true);
    assert_eq!(*log.lock(), [(0, 1), (1, 1)]);
}

/// Notes when the DSP was asked.
struct Metronome(Arc<Mutex<Vec<f64>>>);
#[rustfmt::skip]
impl State for Metronome {
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> { Ok(()) }
}
#[rustfmt::skip]
impl DspPort for Metronome {
    fn load_component(&mut self, _: &[u8]) {}
    fn unload_component(&mut self) {}
    fn recv_ready(&self, _: u32) -> bool { false }
    fn recv(&mut self, _: u32) -> u16 { 0 }
    fn set_semaphore(&mut self, _: u16) {}
    fn pipe_read(&mut self, _: DspPipe, _: usize) -> Vec<u8> { Vec::new() }
    fn pipe_readable(&self, _: DspPipe) -> usize { 0 }
    fn pipe_write(&mut self, _: DspPipe, _: &[u8]) {}
    fn tick(&mut self, scale: f64) -> i64 { self.0.lock().push(scale); 1_000_000 }
    fn take_events(&mut self, _: &mut Vec<DspEvent>) {}
    fn output_csnd_frame(&mut self, _: &StereoFrame) {}
    fn set_run_ahead(&mut self, _: bool, _: u32) {}
    fn allow_mix_ahead(&mut self, _: bool) {}
    fn set_recording(&mut self, _: Option<Record>) {}
    fn apply_settings(&mut self, _: &Settings) {}
}

#[test]
fn the_dsp_has_its_clock() {
    let mut console = Console::new("dsp", &SLEEPER);
    let ticks = Arc::new(Mutex::new(Vec::new()));
    console.backend.machine.dsp = Box::new(Metronome(ticks.clone()));
    console.backend.machine.pacing.stable_frame_time_scale.set(0.5);
    console.frames(1);
    // At 1310720 and then each million, in 4481136 cycles.
    assert_eq!(ticks.lock().len(), 4);
    assert!(ticks.lock().iter().all(|scale| *scale == 0.5 || *scale == 1.0));
    console.frames(9);
    // Late ticks do not add up.
    assert_eq!(ticks.lock().len(), 1 + (10 * 4_481_136 - 1_310_720) / 1_000_000);
}

/// Has work until somebody waits for it.
#[derive(Default)]
struct Busy {
    pending: AtomicBool,
    vblanks: Mutex<Vec<i64>>,
}
#[rustfmt::skip]
impl RasterizerHooks for Busy {
    fn flush(&self, _: PAddr, _: u32) {}
    fn invalidate(&self, _: PAddr, _: u32) {}
    fn flush_and_invalidate(&self, _: PAddr, _: u32) {}
    fn has_pending(&self) -> bool { self.pending.load(Relaxed) }
    fn wait_idle(&self, why: GpuWait) { assert_eq!(why, GpuWait::NothingToRun); self.pending.store(false, Relaxed) }
    fn note_access(&self, _: GpuWait) {}
    fn note_game_access(&self, _: PAddr, _: u32, _: bool) {}
    fn read_reg(&self, _: VAddr) -> u32 { 0 }
    fn write_reg(&self, _: VAddr, _: u32) {}
}
#[rustfmt::skip]
impl GpuPort for Busy {
    fn submit(&self, _: i64, _: &GxCommand) -> KResult { Ok(()) }
    fn set_buffer_swap(&self, _: u32, _: &FramebufferInfo) {}
    fn set_color_fill(&self, _: u32) {}
    fn vblank(&self, now: i64) { self.vblanks.lock().push(now) }
    fn end_frame(&self) {}
    fn completes_early(&self) -> bool { false }
    fn take_interrupts(&self, _: &mut Vec<RaisedInterrupt>) {}
    fn switch_disk_resources(&self, _: u64) {}
    fn disk_resources_load_crashed(&self) -> bool { false }
    fn apply_settings(&self, _: &Arc<Settings>, _: u64) {}
    fn reset_heuristics(&self, _: ResetReason) {}
    fn set_window(&self, _: Display, _: Option<NativeWindow>) {}
    fn resize(&self, _: Display, _: u32, _: u32, _: bool) {}
    fn set_visible(&self, _: Display, _: bool) {}
    fn redraw(&self) {}
    fn screenshot(&self) -> Option<Screenshot> { None }
    fn set_free_camera(&self, _: &[f32; 16], _: bool) {}
    fn last_gpu_time(&self) -> Option<u64> { None }
    fn want_gpu_time(&self, _: bool) {}
    fn set_run_ahead_suppressed(&self, _: bool) {}
    fn invalidate_run_ahead_pages(&self, _: &[PAddr]) {}
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&self, _: &mut StateReader<'_>) -> Result<(), StateError> { Ok(()) }
    fn sync_next_vblank(&self, _: i64) {}
}

#[test]
fn time_waits_for_the_gpu_if_nothing_can_run() {
    let mut console = Console::new("gpu", &SLEEPER);
    let gpu = Arc::new(Busy::default());
    console.backend.machine.gpu = gpu.clone();
    let start = ticks(&console)[0];
    // Until the program sleeps.
    while console.backend.machine.kernel.thread_on(0).is_some() || console.count() == 0 {
        console.backend.run_slice(false);
    }
    gpu.pending.store(true, Relaxed);
    let before = console.backend.machine.timing.global_ticks();
    console.backend.run_slice(false);
    if gpu.has_pending() {
        // That one brought the cores to the same time.
        console.backend.run_slice(false);
    }
    assert!(!gpu.has_pending());
    assert_eq!(console.backend.machine.timing.global_ticks(), before);
    console.frames(4);
    assert!(console.backend.machine.timing.global_ticks() > before);
    // They come at their time, however late they are run.
    assert_eq!(*gpu.vblanks.lock(), [1, 2, 3, 4].map(|frame| start + frame * 4_481_136));
}

#[test]
fn a_checkpoint_of_run_ahead_rolls_back() {
    let mut console = Console::new("checkpoint", &SLEEPER);
    console.frames(3);
    let (mut checkpoint, count) = (Vec::new(), console.count());
    console.backend.write_state(StateMode::RunAhead, &mut checkpoint);
    assert!(checkpoint.len() < 1 << 20);
    let thread = console.backend.machine.kernel.threads().next().unwrap().0;
    let time = console.backend.machine.timing.global_ticks();
    console.frames(2);
    let ran = console.count() - count;
    console.backend.read_state(StateMode::RunAhead, &checkpoint).unwrap();
    assert_eq!(console.backend.machine.timing.global_ticks(), time);
    assert!(console.backend.machine.kernel.threads().any(|(id, _)| id == thread));
    // RAM comes back in another way, so the program counts on.
    console.frames(2);
    assert_eq!(console.count(), count + 2 * ran);
}
