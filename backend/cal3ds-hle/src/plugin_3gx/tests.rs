// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::plgldr::LoadParameters;
use crate::services::testing::Rig;
use cal3ds_api::{CpuState, Halt, SvcExit};
use cal3ds_cpu::fast_exec_arm::FastInterpreter;
use cal3ds_cpu::ref_exec::RefInterpreter;
use cal3ds_cpu::{CpuCore, CpuEnv, ExclusiveMonitor, RunContext};
use std::path::PathBuf;

const ENTRY: VAddr = VAddr(0x10_0000);
const BX_LR: u32 = 0xE12F_FF1E;
const TITLE: u32 = 0x5_3F00;

/// A plugin that writes 0x55 to 0x08000000. Its checksum function gives its third argument plus the length that it is
/// asked to look at.
struct File {
    words: Vec<u32>,
}
impl File {
    fn new() -> Self {
        let mut words = vec![0; HEADER_WORDS];
        words[..3].copy_from_slice(&[0x2458_4733, 0x3230_3030, 7]);
        // Own function, 2 MiB, for both, private memory.
        words[12] = 1 | 1 << 2 | 2 << 4 | 1 << 8;
        words[14..18].copy_from_slice(&[0x100, 0x200, 0x300, 0x400]);
        let mut add = |data: &[u32]| {
            let at = words.len() as u32 * 4;
            words.extend_from_slice(data);
            at
        };
        // mov r1, #0x08000000; mov r2, #0x55; str r2, [r1]; bx lr
        let code = add(&[0xE3A0_1302, 0xE3A0_2055, 0xE581_2000, BX_LR]);
        let rodata = add(&[0x1111_1111]);
        let data = add(&[0x2222_2222, 0x3333_3333]);
        // sub r0, r1, r0; ldr r1, [r2, #8]; add r0, r0, r1; bx lr
        let function = add(&[0xE041_0000, 0xE592_1008, 0xE080_0001, BX_LR, NOP]);
        let titles = add(&[1, TITLE]);
        let name = add(&[0x656D_614E, 0x5858_5800]);
        words[13] = 0x300 + 28;
        words[6..8].copy_from_slice(&[8, name]);
        words[22..30].copy_from_slice(&[code, rodata, data, 16, 4, 8, 0x1000, function]);
        words[32..34].copy_from_slice(&[2, titles]);
        Self { words }
    }
    fn with(mut self, change: impl FnOnce(&mut [u32])) -> Self {
        change(&mut self.words);
        self
    }
    fn bytes(&self) -> &[u8] {
        bytemuck::cast_slice(&self.words)
    }
}

struct Loaded {
    rig: Rig,
    context: PluginContext,
    path: PathBuf,
    result: LoadResult<()>,
}
impl Drop for Loaded {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
fn load_with(name: &str, file: &File, prepare: impl FnOnce(&mut Rig, &mut PluginContext)) -> Loaded {
    let path = std::env::temp_dir().join(format!("cal3ds-plugin-{}-{name}.3gx", std::process::id()));
    std::fs::write(&path, file.bytes()).unwrap();
    let mut context = PluginContext {
        enabled: true,
        allow_game_change: true,
        loaded: false,
        is_default_path: true,
        path: path.to_string_lossy().into(),
        process_id: u32::MAX,
        memory_block: (0, 0),
        user: None,
        event: 0,
        reply: 0,
        memory_changed: 0,
        exe_load_checksum: 0,
        exe_load_function: None,
        exe_load_args: [0; 4],
    };
    let mut rig = Rig::new();
    let code = rig.m.kernel.get::<Process>(rig.process).unwrap().code_set.id();
    rig.m.kernel.get_mut::<CodeSet>(code).unwrap().program_id = 0x0004_0000_0000_0000 | u64::from(TITLE);
    prepare(&mut rig, &mut context);
    let result = load(&mut rig.m, &mut context, rig.process);
    Loaded { rig, context, path, result }
}
fn user(strategy: MemoryStrategy) -> Option<LoadParameters> {
    let config = std::array::from_fn(|i| i as u32 + 1);
    Some(LoadParameters { no_flash: true, strategy, low_title_id: 0, path: String::new(), config })
}

#[test]
fn the_plugin_is_in_memory_as_the_console_has_it() {
    let loaded = load_with("maps", &File::new(), |_, _| ());
    assert_eq!(loaded.result, Ok(()));
    let (m, space) = (&loaded.rig.m, loaded.rig.space());
    let exe_size = 0x2000;
    let heap_size = 0x20_0000 - 0x3000;
    let header: Vec<u32> = space.read::<[u32; 64]>(VAddr(EXE_ADDRESS)).into();
    let start = [0, 7, HEAP_ADDRESS, heap_size, exe_size, 1, 0x06FF_FFFC, 0x06FF_FFF8];
    assert_eq!((&header[..8], &header[8..]), (&start[..], &[0; 56][..]));
    let sections = [0xE3A0_1302, 0xE3A0_2055, 0xE581_2000, BX_LR, 0x1111_1111, 0x2222_2222, 0x3333_3333, 0];
    assert_eq!(space.read::<[u32; 8]>(VAddr(EXE_ADDRESS + 0x100)), sections);
    assert_eq!(space.read::<[u32; 2]>(ENTRY), [0xE51F_F004, 0x06FF_F000]);

    // The block is the start of the system region.
    let vm = &m.kernel.get::<Process>(loaded.rig.process).unwrap().vm;
    let (offset, size) = loaded.context.memory_block;
    assert_eq!((offset, size), (0x0400_0000, 0x20_0000));
    for (at, len, inside) in
        [(EXE_ADDRESS, exe_size, 0), (BOOTLOADER_ADDRESS, 0x1000, exe_size), (HEAP_ADDRESS, heap_size, 0x3000)]
    {
        let area = vm.find(VAddr(at)).unwrap();
        assert_eq!((area.permissions, area.state), (perm::ALL, VmaState::Private));
        assert_eq!(
            vm.backing_blocks(VAddr(at), len).unwrap(),
            [(cal3ds_api::PAddr(FCRAM_PADDR + offset + inside), len)]
        );
    }
    assert_eq!(m.mem.plugin_framebuffer(), Some(cal3ds_api::PAddr(FCRAM_PADDR + offset + 0x3000)));
    let context = &loaded.context;
    assert_eq!((context.loaded, context.event, context.reply), (true, 0x06FF_FFFC, 0x06FF_FFF8));
    assert_eq!(context.process_id, m.kernel.get::<Process>(loaded.rig.process).unwrap().id);
}

#[test]
fn a_game_can_ask_for_application_memory_and_give_parameters() {
    let file = File::new().with(|words| words[12] = 1 | 2 << 2 | 1 << 4);
    let loaded = load_with("mode3", &file, |rig, context| {
        assert_eq!(rig.m.kernel.reported_app_memory(), 0x0400_0000);
        context.user = user(MemoryStrategy::Mode3);
    });
    assert_eq!(loaded.result, Ok(()));
    let kernel = &loaded.rig.m.kernel;
    assert_eq!(kernel.reported_app_memory(), 0x0400_0000 - 0xA0_0000);
    let (offset, size) = loaded.context.memory_block;
    assert!(size == 0xA0_0000 && offset + size <= 0x0400_0000);
    let config: [u32; 32] = loaded.rig.space().read(VAddr(EXE_ADDRESS + 0x80));
    assert_eq!((config[0], config[31]), (1, 32));
    assert!(loaded.context.user.is_none());
    let area = kernel.get::<Process>(loaded.rig.process).unwrap().vm.find(VAddr(EXE_ADDRESS)).unwrap();
    assert_eq!(area.state, VmaState::Shared);
}

#[test]
fn what_does_not_fit_is_refused_and_changes_nothing() {
    fn refused(name: &str, file: File, prepare: fn(&mut Rig, &mut PluginContext)) -> LoadError {
        let mut before = None;
        let mut loaded = load_with(name, &file, |rig, context| {
            prepare(rig, context);
            let used = [RegionId::Application, RegionId::System].map(|id| rig.m.kernel.region_mut(id).used);
            let areas: Vec<_> = rig.m.kernel.get::<Process>(rig.process).unwrap().vm.areas().copied().collect();
            before = Some((used, areas, rig.space().read::<[u32; 2]>(ENTRY)));
        });
        let rig = &mut loaded.rig;
        let used = [RegionId::Application, RegionId::System].map(|id| rig.m.kernel.region_mut(id).used);
        let areas: Vec<_> = rig.m.kernel.get::<Process>(rig.process).unwrap().vm.areas().copied().collect();
        assert_eq!(Some((used, areas, rig.space().read(ENTRY))), before, "{name}");
        assert!(!loaded.context.loaded);
        loaded.result.unwrap_err()
    }
    let bad =
        |name, change: fn(&mut [u32])| assert_eq!(refused(name, File::new().with(change), |_, _| ()), LoadError::Error);
    bad("magic", |words| words[1] += 1);
    bad("console", |words| words[12] &= !0x30);
    bad("title", |words| *words.last_chunk_mut::<4>().unwrap() = [1, 2, 0, 0]);
    bad("titles", |words| words[32] = u32::MAX);
    bad("section", |words| words[22] = u32::MAX);
    bad("size", |words| words[27] = 0x1000);
    bad("function", |words| words[12] &= !1);
    bad("bss", |words| words[28] = 0x1F_E000);
    bad("huge-bss", |words| words[28] = u32::MAX);
    let short = File { words: File::new().words[..HEADER_WORDS - 1].into() };
    assert_eq!(refused("short", short, |_, _| ()), LoadError::Error);
    assert_eq!(refused("missing", File::new(), |_, context| context.path.push('x')), LoadError::Error);

    let homebrew = |rig: &mut Rig, _: &mut PluginContext| {
        rig.space().write(ENTRY, 0xEA00_0006_u32);
        rig.space().write(ENTRY.offset(32), 0xE1A0_400E_u32);
    };
    assert_eq!(refused("homebrew", File::new(), homebrew), LoadError::Error);
    assert_eq!(load_with("allowed", &File::new().with(|words| words[12] |= 1 << 9), homebrew).result, Ok(()));

    let full = |rig: &mut Rig, _: &mut PluginContext| {
        while rig.m.kernel.region_mut(RegionId::System).allocate_linear_any(0x10_0000).is_some() {}
    };
    assert_eq!(refused("full", File::new(), full), LoadError::MemoryAllocationFailed);
    // The last of the three addresses is taken.
    let taken = |rig: &mut Rig, _: &mut PluginContext| {
        let at = VAddr(HEAP_ADDRESS + 0x1000);
        rig.m.kernel.heap_allocate(rig.process, at, 0x1000, perm::READ, VmaState::Private, true).unwrap();
    };
    assert_eq!(refused("taken", File::new(), taken), LoadError::Error);
    let long = |_: &mut Rig, context: &mut PluginContext| context.exe_load_function = Some(vec![NOP; 33]);
    assert_eq!(refused("long", File::new(), long), LoadError::Error);
}

/// Answers every SVC and keeps their numbers.
struct Env {
    calls: Vec<u32>,
    ticks: u64,
}
impl CpuEnv for Env {
    fn svc(&mut self, _: &mut CpuState, number: u32) -> SvcExit {
        self.calls.push(number & 0xFF);
        SvcExit::Stop
    }
    fn ticks_left(&self) -> u64 {
        self.ticks
    }
    fn add_ticks(&mut self, ticks: u64) {
        self.ticks = self.ticks.saturating_sub(ticks);
    }
}

/// Runs the game until it exits. Returns the SVCs, and the registers at the end.
fn run(cpu: &mut dyn CpuCore, rig: &Rig) -> (Vec<u32>, CpuState) {
    let space = rig.space();
    let monitor = ExclusiveMonitor::new(1);
    let mut env = Env { calls: Vec::new(), ticks: 10_000 };
    let mut state = CpuState::default();
    state.ctx.r = std::array::from_fn(|i| 0x100 + i as u32);
    (state.ctx.r[13], state.ctx.r[15]) = (rig.memory().0 + 0x1000, ENTRY.0);
    state.ctx.cpsr = 0x6000_0010;
    while !matches!(env.calls.last(), Some(3 | 9)) {
        let halt = cpu.run(&mut state, &mut RunContext { core: 0, space: &space, monitor: &monitor, env: &mut env });
        assert_eq!(halt, Halt::Reschedule, "at {:X}", state.ctx.r[15]);
        if env.calls.last() == Some(&0x94) {
            cpu.clear_code();
        }
    }
    (env.calls, state)
}

#[test]
fn the_bootloader_runs_the_plugin_and_then_the_game() {
    // mov r7, r3; add r7, r7, #1; svc 9
    const GAME: [u32; 3] = [0xE1A0_7003, 0xE287_7001, 0xEF00_0009];
    let cpus: [fn() -> Box<dyn CpuCore>; 2] = [|| Box::new(RefInterpreter::new()), || Box::new(FastInterpreter::new())];
    for (i, cpu) in cpus.into_iter().enumerate() {
        let prepare = |rig: &mut Rig, context: &mut PluginContext| {
            rig.space().write(ENTRY, GAME);
            context.user = user(MemoryStrategy::Swap);
        };
        let loaded = load_with(&format!("runs{i}"), &File::new(), prepare);
        assert_eq!(loaded.result, Ok(()));
        let space = loaded.rig.space();
        assert_eq!(space.read::<[u32; 3]>(ENTRY)[0], 0xE51F_F004);
        let (calls, state) = run(&mut *cpu(), &loaded.rig);
        // All memory executable, code changed, and the game's own.
        assert_eq!(calls, [0xB3, 0x94, 9]);
        assert_eq!(space.read::<u32>(loaded.rig.memory()), 0x55);
        assert_eq!(space.read::<u32>(VAddr(LAUNCH_STATUS_ADDRESS)), 1);
        assert_eq!(space.read::<[u32; 3]>(ENTRY), GAME);
        // The game finds the registers it was started with.
        let mut expected: [u32; 13] = std::array::from_fn(|i| 0x100 + i as u32);
        expected[7] = 0x104;
        assert_eq!(state.ctx.r[..13], expected);
        assert_eq!((state.ctx.r[13], state.ctx.cpsr >> 28), (loaded.rig.memory().0 + 0x1000, 6));

        // With a plugin that is not as its checksum says, the process ends.
        let file = File::new().with(|words| words[13] += 1);
        let loaded = load_with(&format!("sum{i}"), &file, prepare);
        assert_eq!(run(&mut *cpu(), &loaded.rig).0, [3]);
        assert_eq!(loaded.rig.space().read::<u32>(VAddr(LAUNCH_STATUS_ADDRESS)), 0);
    }
}

#[test]
fn a_function_of_the_loader_goes_first() {
    let loaded = load_with("function", &File::new(), |_, context| {
        context.exe_load_function = Some(vec![BX_LR; 32]);
        context.exe_load_args = [1, 2, 3, 0xDEAD_0004];
    });
    assert_eq!(loaded.result, Ok(()));
    let words: [u32; 103] = loaded.rig.space().read(VAddr(BOOTLOADER_ADDRESS));
    assert_eq!(words[61..65], [1, 2, 3, 0xDEAD_0004]);
    assert_eq!(words[71..], [BX_LR; 32]);
    let large = vec![0; MAX_SECTION as usize + 1];
    assert_eq!(section(&large, 1, MAX_SECTION).map(<[u8]>::len), Some(MAX_SECTION as usize));
    assert_eq!(section(&large, 0, MAX_SECTION + 1), None);
    // Text and lists that are not there, and a function that the end of the file ends.
    assert_eq!(text(b"name\0rest", 0, 4), "");
    assert_eq!(text(b"_name\0rest", 1, 9), "name");
    assert_eq!(text(b"_name", 1, 4), "nam");
    assert_eq!(text(b"_name", 1, 5), "");
    let mut file = File::new();
    file.words.truncate(file.words.len() - 4);
    file.words[32] = 0;
    let end = file.words.len() as u32 * 4;
    file.words[29] = end - 8;
    assert_eq!(Plugin::parse(file.bytes(), 0, false).map(|plugin| plugin.function), Ok(vec![BX_LR]));
}
