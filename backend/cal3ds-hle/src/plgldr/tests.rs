// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-d-plgldr`: tests. The C++ has none.

use super::*;
use crate::fs::Fs;
use crate::services::testing::Rig;
use cal3ds_api::{CpuState, KRef, Settings, StateMode};
use cal3ds_kernel::ipc::{COMMAND_WORDS, header, mapped_buffer};
use cal3ds_kernel::process::{Segment, VmaState, perm};
use std::path::PathBuf;

const TITLE: u64 = 0x0004_0000_0005_3F00;
const LUMA: &str = "luma/plugins/default.3gx";
const CURRENT_PROCESS: u32 = 0xFFFF_8001;
const BX_LR: u32 = 0xE12F_FF1E;

struct Console {
    rig: Rig,
    folder: PathBuf,
    plugins: KRef,
}
impl Drop for Console {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}
impl Console {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("cal3ds-plgldr-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("user/sdmc")).unwrap();
        let mut console = Self::on(&folder);
        console.context(|context| context.enabled = true);
        console
    }
    /// A new console with the same SD card.
    fn on(folder: &std::path::Path) -> Self {
        let mut rig = Rig::new();
        rig.m.dirs = UserDirs::new(folder.into());
        cal3ds_kernel::framework::install::<Plgldr>(&mut rig.m);
        cal3ds_kernel::framework::install::<Fs>(&mut rig.m);
        let plugins = rig.connect("plg:ldr").unwrap();
        Self { rig, folder: folder.into(), plugins }
    }
    fn context<R>(&mut self, f: impl FnOnce(&mut PluginContext) -> R) -> R {
        self.rig.m.with::<Plgldr, _>(|plugins, _| f(plugins.context())).unwrap()
    }
    /// A plugin with this version, for the title or for all if that is 0.
    fn add(&self, path: &str, version: u32, title: u32) {
        let mut words = vec![0_u32; 0x94 / 4];
        words[..3].copy_from_slice(&[0x2458_4733, 0x3230_3030, version]);
        // Own function, 2 MiB, for both, private memory.
        words[12] = 1 | 1 << 2 | 2 << 4 | 1 << 8;
        words[22..30].copy_from_slice(&[0x94, 0, 0, 4, 0, 0, 0, 0x94]);
        words[32..34].copy_from_slice(&[u32::from(title != 0), 0x9C]);
        words.extend([BX_LR, 0xE320_F000, title]);
        let path = self.folder.join("user/sdmc").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytemuck::cast_slice(&words)).unwrap();
    }
    fn start(&mut self, program_id: u64) -> ObjId {
        let m = &mut self.rig.m;
        let entry = VAddr(0x10_0000);
        let segment = Segment { offset: 0, addr: entry, size: 0x1000 };
        let segments = [segment, Segment::default(), Segment::default()];
        let code = CodeSet { program_id, segments, entry, memory: vec![0; 0x1000], ..CodeSet::default() };
        let process = m.kernel.create_process(&m.timing, code).id();
        let limit = m.kernel.get::<Process>(self.rig.process).unwrap().resource_limit.clone();
        m.kernel.get_mut::<Process>(process).unwrap().resource_limit = limit;
        m.run_process(process, 48, 0x1000).unwrap();
        process
    }
    /// Starts a title and ends it. The version of the plugin that it got, whether that is the default one, and its path.
    fn plugin_of(&mut self, program_id: u64) -> Option<(u32, bool, String)> {
        let process = self.start(program_id);
        let space = self.rig.m.kernel.get::<Process>(process).unwrap().vm.space.clone();
        let loaded = self.context(|context| context.loaded.then_some(context.is_default_path));
        let plugin = loaded.map(|is_default| {
            let [_, version, _, _, _, in_header] = space.read::<[u32; 6]>(VAddr(plugin_3gx::EXE_ADDRESS));
            assert_eq!(in_header, u32::from(is_default));
            (version, is_default, self.path(0x100))
        });
        self.rig.m.exit_process(process);
        assert!(self.context(|context| !context.loaded));
        plugin
    }
    fn call(&mut self, command: &[u32]) -> [u32; COMMAND_WORDS] {
        self.rig.call(&self.plugins, command)
    }
    /// What `GetPluginPath` writes into a buffer of that size.
    fn path(&mut self, size: u32) -> String {
        let (space, at) = (self.rig.space(), self.rig.memory());
        space.write_block(at, &[b'#'; 0x101]);
        let descriptor = mapped_buffer(size, 2);
        let reply = self.call(&[header(0xA, 0, 2), descriptor, at.0]);
        assert_eq!(reply[..4], [0x000A_0042, 0, descriptor, at.0]);
        let mut bytes = [0; 0x101];
        space.read_block(at, &mut bytes);
        assert_eq!(bytes[size as usize], b'#');
        let bytes = &bytes[..size as usize];
        match bytes.iter().position(|byte| *byte == 0) {
            Some(end) => {
                assert!(bytes[end + 1..].iter().all(|byte| *byte == b'#'));
                text(bytes)
            }
            None => format!("{} without an end", text(bytes)),
        }
    }
    fn choose(&mut self, flags: u32, title: u32, path: &[u8], config: &[u32]) {
        let (space, at) = (self.rig.space(), self.rig.memory());
        space.write_block(at, path);
        space.write_block(at.offset(0x1000), bytemuck::cast_slice(config));
        let (path, config) = (mapped_buffer(path.len() as u32, 1), mapped_buffer(4 * config.len() as u32, 1));
        let reply = self.call(&[header(4, 2, 4), flags, title, path, at.0, config, at.0 + 0x1000]);
        assert_eq!(reply[..2], [0x0004_0040, 0]);
    }
}

fn found(version: u32, is_default: bool, path: &str) -> Option<(u32, bool, String)> {
    Some((version, is_default, path.into()))
}

#[test]
fn the_plugin_of_the_title_goes_before_the_default_one() {
    let mut console = Console::new("order");
    let folder = "luma/plugins/0004000000053F00";
    assert_eq!(console.plugin_of(TITLE), None);
    console.add(LUMA, 1, 0);
    assert_eq!(console.plugin_of(TITLE), found(1, true, "/luma/plugins/default.3gx"));

    // One that cannot be loaded is passed over, as is what is no plugin.
    console.add(&format!("{folder}/a.3gx"), 2, 0x1234);
    console.add(&format!("{folder}/a.3gx.old"), 3, 0);
    console.add(&format!("{folder}/aa.3gx/b.3gx"), 4, 0);
    assert_eq!(console.plugin_of(TITLE), found(1, true, "/luma/plugins/default.3gx"));
    console.add(&format!("{folder}/b.3gx"), 5, TITLE as u32);
    console.add(&format!("{folder}/c.3gx"), 6, 0);
    assert_eq!(console.plugin_of(TITLE), found(5, false, "/luma/plugins/0004000000053F00/b.3gx"));

    // Applications, demos and the like get one. Modules and applets do not.
    let high = |high: u64| high << 32 | 0x9999;
    for id in [0x0004_0000, 0x0004_0002, 0x0004_0010, 0x0004_0012] {
        assert_eq!(console.plugin_of(high(id)), found(1, true, "/luma/plugins/default.3gx"), "{id:X}");
    }
    for id in [0x0004_0030, 0x0004_0130, 0x0004_0001, 0x0004_000E, 0] {
        assert_eq!(console.plugin_of(high(id)), None, "{id:X}");
    }
    console.context(|context| context.enabled = false);
    assert_eq!(console.plugin_of(TITLE), None);
}

#[test]
fn a_program_chooses_the_plugin_of_the_next_start() {
    let mut console = Console::new("choice");
    console.add(LUMA, 1, 0);
    console.add("own/x.3gx", 2, 0);
    let config: Vec<u32> = (1..=40).collect();
    // The path ends at the NUL, the configuration at 32 words.
    console.choose(0x101, TITLE as u32, b"/own/x.3gx\0rest", &config);
    let user = console.context(|context| context.user.clone()).unwrap();
    assert_eq!((user.no_flash, user.strategy, user.low_title_id), (true, MemoryStrategy::Mode3, TITLE as u32));
    assert_eq!((&*user.path, &user.config[..]), ("/own/x.3gx", &config[..32]));
    // A short configuration leaves the rest.
    console.choose(0x200, TITLE as u32, b"/own/x.3gx", &[100]);
    let user = console.context(|context| context.user.clone()).unwrap();
    assert_eq!((user.no_flash, user.strategy, &*user.path), (false, MemoryStrategy::None, "/own/x.3gx"));
    assert_eq!(user.config[..3], [100, 2, 3]);

    // Another title leaves it for the right one, but gets the default plugin, which uses up the choice as in the C++.
    assert_eq!(console.plugin_of(TITLE + 0x100), found(1, true, "/luma/plugins/default.3gx"));
    assert!(console.context(|context| context.user.is_none()));
    console.choose(0, TITLE as u32, b"/own/x.3gx", &[]);
    assert_eq!(console.plugin_of(TITLE), found(2, false, "/own/x.3gx"));
    assert_eq!(console.plugin_of(TITLE), found(1, true, "/luma/plugins/default.3gx"));
    // For any title. No path is no choice. One that is not there is not replaced by the default.
    console.choose(0, 0, b"/own/x.3gx", &[]);
    assert_eq!(console.plugin_of(TITLE), found(2, false, "/own/x.3gx"));
    console.choose(0, 0, b"\0", &[]);
    assert_eq!(console.plugin_of(TITLE), found(1, true, "/luma/plugins/default.3gx"));
    console.choose(0, 0, b"/own/y.3gx", &[]);
    assert_eq!(console.plugin_of(TITLE), None);
    // 255 bytes of a path at most.
    console.choose(0, 0, &[b'a'; 0x180], &[]);
    assert_eq!(console.context(|context| context.user.as_ref().unwrap().path.len()), 255);
}

#[test]
fn a_program_cannot_leave_the_sd_card() {
    let mut console = Console::new("escape");
    console.add("../outside.3gx", 1, 0);
    for path in ["/../outside.3gx", "/a/../../outside.3gx", "/..\\outside.3gx", "../outside.3gx"] {
        console.choose(0, 0, path.as_bytes(), &[]);
        assert_eq!(console.plugin_of(TITLE), None, "{path}");
    }
    let dirs = UserDirs::new("/user".into());
    let card = dirs.path(UserPath::Sdmc).to_string_lossy().into_owned();
    assert_eq!(host_path(&dirs, "/a..b/c.3gx"), Some(format!("{card}/a..b/c.3gx")));
    // Absolute paths, and a first character that is more than one byte.
    assert_eq!(host_path(&dirs, "//etc/x"), Some(format!("{card}//etc/x")));
    assert_eq!(host_path(&dirs, "\u{FFFD}x"), Some(format!("{card}/x")));
}

#[test]
fn a_plugin_of_format_3_gets_its_own_data() {
    // Of the header, the data's offset and size, and whether the plugin loads.
    let cases = [(0x9C, 0xA8, 4, true), (0x9C, 0xA8, 5, false), (0x9C, u32::MAX, 2, false), (0x93, 0xA8, 4, false)];
    for (i, (header, offset, size, loads)) in cases.into_iter().enumerate() {
        let mut console = Console::new(&format!("format-3-{i}"));
        console.add(LUMA, 7, 0);
        let path = console.folder.join("user/sdmc").join(LUMA);
        let mut words: Vec<u32> = bytemuck::pod_collect_to_vec(&std::fs::read(&path).unwrap());
        words[1] = 0x3330_3030;
        words[3] = header;
        words.splice(0x94 / 4.., [offset, size, BX_LR, 0xE320_F000, 0]);
        // Code and checksum function have moved. The data comes last.
        (words[22], words[29]) = (0x9C, 0x9C);
        words.push(0x4433_2211);
        std::fs::write(&path, bytemuck::cast_slice(&words)).unwrap();
        let process = console.start(TITLE);
        assert_eq!(console.context(|context| context.loaded), loads, "{i}");
        if !loads {
            continue;
        }
        let kernel = &console.rig.m.kernel;
        let space = kernel.get::<Process>(process).unwrap().vm.space.clone();
        let handle: Handle = space.read(VAddr(plugin_3gx::EXE_ADDRESS + 0x30));
        let session = kernel.resolve(process, handle).unwrap();
        let part = console.rig.m.with::<Fs, _>(|fs, m| fs.session_file(m, session.id())).unwrap().unwrap();
        let mut data = [0; 4];
        part.file.read(part.offset, &mut data).unwrap();
        assert_eq!((part.offset, part.size, data), (0xA8, 4, [0x11, 0x22, 0x33, 0x44]));
    }
}

#[test]
fn the_path_is_written_like_strncpy() {
    let mut console = Console::new("path");
    assert_eq!(console.path(0x20), "/");
    let sdmc = console.rig.m.dirs.path(UserPath::Sdmc);
    console.context(|context| context.path = format!("{}\\a\\b.3gx", sdmc.to_string_lossy()));
    assert_eq!(console.path(0x20), "/a/b.3gx");
    assert_eq!(console.path(10), "/a/b.3gx");
    assert_eq!(console.path(9), "/a/b.3gx");
    assert_eq!(console.path(8), "/a/b.3gx without an end");
    assert_eq!(console.path(3), "/a/ without an end");
}

#[test]
fn the_user_can_keep_programs_from_switching_it() {
    let mut console = Console::new("switch");
    console.rig.m.settings = Settings { plugin_loader_enabled: true, ..Settings::default() }.into();
    let is_on = |console: &mut Console| {
        let reply = console.call(&[header(2, 0, 0)]);
        assert_eq!(reply[..2], [0x0002_0080, 0]);
        assert_eq!(reply[2] == 1, console.rig.m.settings.plugin_loader_enabled);
        reply[2]
    };
    let set = |console: &mut Console, value| console.call(&[header(3, 1, 0), value])[..2].to_vec();
    assert_eq!(is_on(&mut console), 1);
    // Only 1 is on.
    assert_eq!((set(&mut console, 2), is_on(&mut console)), (vec![0x0003_0040, 0], 0));
    assert_eq!((set(&mut console, 1), is_on(&mut console)), (vec![0x0003_0040, 0], 1));
    console.context(|context| context.allow_game_change = false);
    assert_eq!((set(&mut console, 0), is_on(&mut console)), (vec![0x0003_0040, 0xD900_1BEA], 1));
    assert_eq!((set(&mut console, 1), is_on(&mut console)), (vec![0x0003_0040, 0], 1));
}

#[test]
fn the_other_commands_answer() {
    let mut console = Console::new("others");
    assert_eq!(console.call(&[header(8, 0, 0)])[..3], [0x0008_0080, 0, 0x0100_0300]);
    assert_eq!(console.call(&[header(9, 0, 0)])[..2], [0x0009_0040, 0xE0E0_1BF4]);
    let at = console.rig.memory().0;
    let text = mapped_buffer(0x10, 1);
    assert_eq!(console.call(&[header(7, 1, 4), 5, text, at, text, at])[..2], [0x0007_0040, 0]);
    // There is one session.
    assert!(console.rig.connect("plg:ldr").is_err());
}

#[test]
fn the_end_of_the_process_gives_the_memory_back() {
    let mut console = Console::new("memory");
    console.add(LUMA, 1, 0);
    let used = |console: &mut Console| {
        [RegionId::Application, RegionId::System].map(|id| console.rig.m.kernel.region_mut(id).used)
    };
    let before = used(&mut console);
    for (mode3, region) in [(false, 1), (true, 0)] {
        if mode3 {
            console.choose(0x100, 0, b"/luma/plugins/default.3gx", &[]);
        }
        let process = console.start(TITLE);
        let other = console.start(TITLE);
        assert!(used(&mut console)[region] >= before[region] + 0x20_0000);
        assert!(console.rig.m.mem.plugin_framebuffer().is_some());
        console.rig.m.exit_process(other);
        assert!(console.context(|context| context.loaded));
        console.rig.m.exit_process(process);
        assert_eq!(used(&mut console), before);
        assert_eq!(console.rig.m.mem.plugin_framebuffer(), None);
        let left = console.context(|context| (context.loaded, context.process_id, context.memory_block));
        assert_eq!(left, (false, u32::MAX, (0, 0)));
    }
}

#[test]
fn the_plugin_hears_of_changed_memory() {
    let mut console = Console::new("event");
    console.add(LUMA, 1, 0);
    let m = &mut console.rig.m;
    m.kernel.reschedule(&mut m.timing, 0, &mut CpuState::default());
    let process = console.start(TITLE);
    let (at, space) = (console.rig.memory(), console.rig.space());
    let mut handle = || {
        let mut cpu = CpuState::default();
        // ControlProcess, PROCESSOP_GET_ON_MEMORY_CHANGE_EVENT
        cpu.ctx.r[..4].copy_from_slice(&[CURRENT_PROCESS, 2, at.0, 0]);
        console.rig.m.svc(0, &mut cpu, 0xB3);
        assert_eq!(cpu.ctx.r[0], 0);
        space.read::<u32>(at)
    };
    let first = handle();
    assert_ne!(first, 0);
    assert_eq!(handle(), first);

    let m = &mut console.rig.m;
    let event = m.kernel.resolve_as::<Event>(console.rig.process, first).unwrap().id();
    let is_signalled = |m: &Machine| m.kernel.get::<Event>(event).unwrap().signalled;
    m.kernel.clear(event);
    m.pass_on_memory_changes();
    assert!(!is_signalled(m));
    let change = |m: &mut Machine, page: u32| {
        let at = at.offset(0x10_0000 + page * 0x1000);
        m.kernel.heap_allocate(process, at, 0x1000, perm::READ, VmaState::Private, false).unwrap();
        m.pass_on_memory_changes();
    };
    change(m, 0);
    assert!(is_signalled(m));
    // Not without the plugin.
    m.kernel.clear(event);
    m.with::<Plgldr, _>(|plugins, _| plugins.context().loaded = false);
    change(m, 1);
    assert!(!is_signalled(m));
}

#[test]
fn a_reset_keeps_the_context_and_the_plugin_loads_again() {
    let mut console = Console::new("reset");
    console.add(LUMA, 1, 0);
    console.add("own/x.3gx", 2, 0);
    console.start(TITLE);
    console.choose(0, TITLE as u32, b"/own/x.3gx", &[7]);
    // The title runs on until the console is gone.
    let context = console.context(|context| context.clone());
    assert!(context.loaded);
    let folder = std::mem::take(&mut console.folder);
    drop(console);

    let mut console = Console::on(&folder);
    console.context(|new| *new = context);
    assert_eq!(console.plugin_of(TITLE), found(2, false, "/own/x.3gx"));
    assert_eq!(console.rig.m.mem.plugin_framebuffer(), None);
}

#[test]
fn a_state_has_the_whole_context() {
    let full = PluginContext {
        enabled: false,
        allow_game_change: false,
        loaded: true,
        is_default_path: true,
        path: "/x/\u{E9}.3gx".into(),
        process_id: 5,
        memory_block: (0x400_0000, 0x20_0000),
        user: Some(LoadParameters {
            no_flash: true,
            strategy: MemoryStrategy::Mode3,
            low_title_id: 6,
            path: "/y".into(),
            config: std::array::from_fn(|i| i as u32),
        }),
        event: 7,
        reply: 8,
        memory_changed: 9,
        exe_load_checksum: 10,
        exe_load_function: Some(vec![11, 12]),
        exe_load_args: [13, 14, 15, 16],
    };
    for context in [full, PluginContext::default()] {
        let expected = format!("{context:?}");
        let mut state = Vec::new();
        Plgldr { context }.save(&mut StateWriter::new(&mut state, StateMode::SaveState));
        let mut loaded = Plgldr { context: PluginContext::default() };
        loaded.load(&mut StateReader::new(&state, StateMode::SaveState)).unwrap();
        assert_eq!(format!("{:?}", loaded.context), expected);
    }
}
