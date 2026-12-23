// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-run-ahead`: consoles that run ahead must end up where one that does not is, bit for bit, if both had
//! the same input in each real frame.

use super::*;
use cal3ds_api::KRef;
use cal3ds_api::host::{Host, HostEvent};
use cal3ds_api::regions::HEAP_VADDR;
use cal3ds_api::settings::{GraphicsApi, InitClock, InitTicks, Settings, SinkType};
use cal3ds_fs::{LoadError, LoadResult};
use cal3ds_hle::loader_api::{AppLoader, FileType, Loaders};
use cal3ds_hle::services;
use cal3ds_kernel::objects::LimitCategory;
use cal3ds_kernel::process::{Segment, VmaState};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::session::{OpenRequest, RunOutcome};
use crate::system::Parts;

const TITLE: u64 = 0x0004_0000_0000_1234;
const ENTRY: VAddr = VAddr(0x10_0000);
const COUNTER: VAddr = VAddr(HEAP_VADDR);

/// Counts, sleeps for a millisecond, and again.
const SLEEPER: [u32; 8] =
    [0xE3A0_4302, 0xE594_1000, 0xE281_1001, 0xE584_1000, 0xE3A0_0601, 0xE3A0_1000, 0xEF00_000A, 0xEAFF_FFF8];
/// The same, but maps a page at 0x09000000 at each 64th count, writes to it, and gives it back 32 counts later.
#[rustfmt::skip]
const MAPPER: [u32; 29] = [
    0xE3A0_5302, 0xE595_1000, 0xE281_1001, 0xE585_1000, 0xE201_603F, 0xE356_0000, 0x0A00_0002, 0xE356_0020, 0x0A00_0009,
    0xEA00_000E,
    0xE3A0_0003, 0xE3A0_1409, 0xE3A0_2000, 0xE3A0_3A01, 0xE3A0_4003, 0xEF00_0001, 0xE3A0_1409, 0xE581_6000, 0xEA00_0005,
    0xE3A0_0001, 0xE3A0_1409, 0xE3A0_2000, 0xE3A0_3A01, 0xE3A0_4000, 0xEF00_0001,
    0xE3A0_0601, 0xE3A0_1000, 0xEF00_000A, 0xEAFF_FFE3,
];

/// The file is the program.
struct Program(PathBuf);
impl AppLoader for Program {
    fn file_type(&self) -> FileType {
        FileType::Elf
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn program_id(&mut self) -> LoadResult<u64> {
        Ok(TITLE)
    }
    fn load(&mut self, m: &mut Machine) -> LoadResult<KRef> {
        let mut memory = fs::read(&self.0).map_err(|_| LoadError::Error)?;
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
struct Player(Mutex<InputState>);
impl Host for Player {
    fn input(&self) -> InputState {
        *self.0.lock()
    }
    fn event(&self, _: HostEvent) {}
}

const PARTS: Parts = Parts {
    loaders: Loaders { open: |path, _, _| Ok(Box::new(Program(path.into()))) },
    services: services::init,
    cheats: |_| {},
};

struct Console {
    backend: Backend,
    player: Arc<Player>,
    folder: PathBuf,
}
impl Drop for Console {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.folder);
    }
}

fn settings(run_ahead_frames: u32) -> Settings {
    Settings {
        use_cpu_jit: cfg!(target_arch = "aarch64"),
        graphics_api: GraphicsApi::Software,
        output_type: SinkType::Null,
        frame_limit: 0.0,
        is_new_3ds: false,
        init_ticks_type: InitTicks::Fixed,
        init_clock: InitClock::FixedTime,
        run_ahead_frames: run_ahead_frames as _,
        ..Settings::default()
    }
}

impl Console {
    fn new(name: &str, program: &[u32], run_ahead_frames: u32) -> Self {
        let folder = std::env::temp_dir().join(format!("cal3ds-run-ahead-{}-{name}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let dump = folder.join("program");
        fs::write(&dump, bytemuck::cast_slice(program)).unwrap();
        let player = Arc::new(Player::default());
        let request = OpenRequest {
            dump,
            game_card: None,
            user_dir: folder.join("user"),
            cache_dir: folder.join("cache"),
            bundled_mods: None,
            settings: Arc::new(settings(run_ahead_frames)),
            driver: None,
            start_state: None,
            nce_runner: None,
            room: None,
            movie: None,
        };
        let backend = Backend::open_with(request, player.clone(), [None, None], PARTS).unwrap();
        Self { backend, player, folder }
    }
    fn ticks(&self) -> i64 {
        self.backend.machine.timing.global_ticks()
    }
    fn frame(&mut self, input: InputState) {
        *self.player.0.lock() = input;
        // Goes by the clock of the host otherwise, and the DSP by it.
        self.backend.machine.pacing.stable_frame_time_scale.set(1.0);
        assert_eq!(self.backend.run_frame(), RunOutcome::Frame);
    }
    fn count(&self) -> u32 {
        self.backend.machine.kernel.all::<Process>().next().unwrap().1.vm.space.read(COUNTER)
    }
    fn state(&mut self) -> Vec<u8> {
        let mut state = Vec::new();
        self.backend.write_state(StateMode::SaveState, &mut state);
        state
    }
}

/// Changes often, seldom, in each frame, and not at all.
fn input(frame: usize) -> InputState {
    let step = match frame {
        0..30 => 0,
        30..80 => frame / 7,
        80..100 => frame,
        100..130 => 99,
        _ => frame / 3,
    };
    InputState {
        buttons: (step % 4) as u32,
        circle: [(step % 5) as f32 / 5.0, 0.0],
        touch: (step % 3 == 1).then_some([step as u16, 40]),
        ..InputState::default()
    }
}

/// What each real frame saw, by the time it began.
fn play(console: &mut Console, frames: usize) -> HashMap<i64, InputState> {
    let mut seen = HashMap::new();
    let mut frozen = InputState::default();
    for frame in 0..frames {
        let phase = console.backend.run_ahead.phase;
        // What is played again is noted again.
        seen.insert(console.ticks(), if phase == Phase::Idle { input(frame) } else { frozen });
        console.frame(input(frame));
        if phase != Phase::Priming {
            frozen = input(frame);
        }
    }
    seen
}

fn compare_with_real_frames(name: &str, program: &[u32], depth: u32, frames: usize) -> crate::run_ahead_policy::Stats {
    let mut ahead = Console::new(&format!("{name}-{depth}"), program, depth);
    let seen = play(&mut ahead, frames);
    ahead.backend.run_ahead_disengage();

    // With the same files: a new console makes up a number for itself.
    let mut real = Console::new(&format!("{name}-{depth}"), program, depth);
    // It stops at the same places, but does not run ahead.
    real.backend.has_lle_dsp = true;
    while real.ticks() < ahead.ticks() {
        real.frame(seen[&real.ticks()]);
        assert!(!real.backend.run_ahead.is_active());
    }
    assert_eq!((real.ticks(), real.count()), (ahead.ticks(), ahead.count()));
    if ahead.backend.machine.settings.use_cpu_jit {
        let mut blocks = Vec::new();
        ahead.backend.cores[0].cpu.dump_block_locations(0, &mut blocks).unwrap();
        assert!(!blocks.is_empty(), "translated code ran");
    }
    let (real, ahead_state) = (real.state(), ahead.state());
    assert_eq!(real.len(), ahead_state.len());
    let different = real.iter().zip(&ahead_state).position(|(a, b)| a != b);
    assert_eq!(different, None, "the place of the first difference");
    ahead.backend.run_ahead.policy.stats()
}

#[test]
fn one_frame_ahead_changes_nothing() {
    let stats = compare_with_real_frames("one", &SLEEPER, 1, 200);
    assert!(stats.committed > 40 && stats.rolled_back > 15 && stats.aborted == 0, "{stats:?}");
}

#[test]
fn two_frames_ahead_change_nothing() {
    let stats = compare_with_real_frames("two", &SLEEPER, 2, 250);
    assert!(stats.committed > 40 && stats.rolled_back > 15 && stats.deferred > 0, "{stats:?}");
}

/// Memory is mapped in the middle of frames that are taken back.
#[test]
fn a_changed_memory_map_is_taken_back() {
    for depth in [1, 2] {
        let stats = compare_with_real_frames("maps", &MAPPER, depth, 200);
        assert!(stats.committed > 10 && stats.aborted > 3, "{stats:?}");
    }
}

/// Code that is not what was translated any more: of restored pages, and of areas that were not there.
#[test]
fn stale_code_is_found() {
    let mut console = Console::new("stale", &SLEEPER, 0);
    console.frame(InputState::default());
    let m = &mut console.backend.machine;
    let (id, process) = m.kernel.all::<Process>().next().unwrap();
    let code = process.vm.find(ENTRY).unwrap().backing.unwrap();
    let data = process.vm.find(COUNTER).unwrap().backing.unwrap();
    let areas: Vec<Vma> = process.vm.areas().copied().collect();
    let checkpoint = [Areas { process: id, changes: process.vm.changes(), areas: areas.clone() }];
    let mut pages = [code, data];
    pages.sort_by_key(|page| page.0);
    assert_eq!(restore_areas(m, &checkpoint, &pages), [(ENTRY, PAGE_SIZE)]);

    let new = VAddr(0x20_0000);
    let process = m.kernel.get_mut::<Process>(id).unwrap();
    process.vm.map(new, data, PAGE_SIZE, perm::READ | perm::EXECUTE, VmaState::Code).unwrap();
    assert_eq!(restore_areas(m, &checkpoint, &[]), [(new, PAGE_SIZE)]);
    let process = m.kernel.get::<Process>(id).unwrap();
    assert!(process.vm.areas().copied().eq(areas) && !process.vm.space.is_mapped(new, PAGE_SIZE));
}

#[test]
fn work_of_the_host_pauses_it() {
    let mut console = Console::new("async", &SLEEPER, 1);
    (0..20).for_each(|_| console.frame(InputState::default()));
    assert_eq!((console.backend.run_ahead.phase, console.backend.run_ahead.depth()), (Phase::Running, 1));
    let time = console.ticks();
    console.backend.machine.kernel.async_pending = 1;
    console.player.0.lock().buttons = 1;
    console.backend.run_ahead_boundary();
    assert_eq!(console.ticks(), time, "what is under way stays");
    let run_ahead = &console.backend.run_ahead;
    assert_eq!((run_ahead.phase, run_ahead.audio_depth, run_ahead.async_disengages), (Phase::Idle, 1, 1));
    console.backend.machine.kernel.async_pending = 0;
    (0..20).for_each(|_| console.frame(InputState::default()));
    assert!(console.backend.run_ahead.is_active());
}

#[test]
fn switched_off_it_leaves_nothing_behind() {
    let mut console = Console::new("off", &SLEEPER, 2);
    (0..20).for_each(|_| console.frame(InputState::default()));
    assert!(console.backend.run_ahead.is_active() && console.backend.run_ahead.holds_memory());
    console.backend.apply_settings(Arc::new(settings(0)));
    assert!(!console.backend.run_ahead.is_active());
    console.frame(InputState::default());
    let run_ahead = &console.backend.run_ahead;
    assert!(!run_ahead.holds_memory() && !run_ahead.cores_know && run_ahead.audio_depth == 0);
    assert!(!console.backend.uses_run_ahead());
    assert!(console.backend.machine.ext.get::<HiddenFrames>().is_none());

    // And again.
    console.backend.apply_settings(Arc::new(settings(1)));
    (0..20).for_each(|_| console.frame(InputState::default()));
    assert!(console.backend.run_ahead.is_active());
}

/// A checkpoint that cannot be loaded costs the progress of the title, not the session.
#[test]
fn a_broken_checkpoint_starts_the_title_again() {
    let mut console = Console::new("broken", &SLEEPER, 1);
    (0..20).for_each(|_| console.frame(InputState::default()));
    let before = console.count();
    console.backend.run_ahead.checkpoints[0].state.truncate(100);
    console.frame(InputState { buttons: 1, ..InputState::default() });
    assert!(!console.backend.run_ahead.is_active() && console.count() < before);
    (0..20).for_each(|_| console.frame(InputState::default()));
    assert!(console.backend.run_ahead.is_active() && console.count() > 0);
}
