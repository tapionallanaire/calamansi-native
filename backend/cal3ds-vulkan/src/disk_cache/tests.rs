// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-shader-disk-cache`: sessions of a game, one after the other, on real files. The compiler only keeps what
//! it is given, but for one test on the GPU of this computer.

use super::load::FileKind;
use super::store::{Contents, Entry};
use super::*;
use crate::device::Device;
use crate::scheduler::tests::{assert_no_misuse, device};
use cal3ds_common::files::{self, OpenMode};
use cal3ds_mem::GuestMemory;
use cal3ds_pica::PicaCore;
use cal3ds_pica::regs::VsOutputAttributes;
use cal3ds_pica::shader_gen::FormatTraits;
use std::mem::offset_of;
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};

const TITLE: u64 = 0x0004_0000_0003_0800;
const END: u32 = 0x22 << 26;
/// `mov o0, v0` and so on, with descriptor 0.
const fn mov(to: u32, from: u32) -> u32 {
    0x13 << 26 | to << 21 | from << 12
}
/// All four components as they are.
const PLAIN: u32 = 0b1111 | 0x1B << 5 | 0x1B << 14 | 0x1B << 23;

struct TestShader {
    hash: u64,
    stage: vk::ShaderStageFlags,
    spirv: Mutex<Option<Vec<u32>>>,
    make: Mutex<Option<MakeSpirv>>,
}
impl TestShader {
    fn code(&self) -> Vec<u32> {
        if let Some(make) = self.make.lock().take() {
            *self.spirv.lock() = make();
        }
        self.spirv.lock().clone().expect("the shader works")
    }
}
#[derive(Default)]
struct TestCompiler {
    compiled: AtomicUsize,
    refuses: AtomicBool,
    jobs: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
}
impl TestCompiler {
    fn work(&self) {
        let jobs = std::mem::take(&mut *self.jobs.lock());
        jobs.into_iter().for_each(|job| job());
    }
}
impl MakeShader<TestShader> for TestCompiler {
    fn compile(&self, hash: u64, stage: vk::ShaderStageFlags, spirv: &[u32]) -> Option<Arc<TestShader>> {
        assert_eq!(spirv[0], 0x0723_0203);
        self.compiled.fetch_add(1, SeqCst);
        let shader = TestShader { hash, stage, spirv: Mutex::new(Some(spirv.to_vec())), make: Mutex::default() };
        (!self.refuses.load(SeqCst)).then(|| Arc::new(shader))
    }
    fn compile_later(&self, hash: u64, stage: vk::ShaderStageFlags, make: MakeSpirv) -> Arc<TestShader> {
        Arc::new(TestShader { hash, stage, spirv: Mutex::default(), make: Mutex::new(Some(make)) })
    }
    fn queue(&self, job: Box<dyn FnOnce() + Send>) {
        self.jobs.lock().push(job);
    }
}

/// A user folder that goes away.
struct Folder(Arc<UserDirs>);
impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("cal3ds-disk-cache-{}-{}", std::process::id(), NEXT.fetch_add(1, SeqCst));
        Self(Arc::new(UserDirs::new(std::env::temp_dir().join(name))))
    }
    fn names(&self) -> Vec<String> {
        let mut names = files::list(&self.0.path(UserPath::Shader).join("vulkan/transferable")).unwrap_or_default();
        names.sort();
        names
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.path(UserPath::User));
    }
}

const PROFILE: Profile = Profile {
    accurate_mul: false,
    clip_planes: true,
    geometry_shader: true,
    custom_border_color: true,
    shader_interlock: false,
    shader_barycentric: false,
    blend_minmax_factor: false,
    logic_op: true,
    disable_spirv_optimizer: false,
    use_spirv_generator: true,
    formats: [FormatTraits {
        transfer: true,
        blit: false,
        attachment: false,
        storage: false,
        needs_conversion: false,
        needs_emulation: false,
        usage: 0,
        aspect: 0,
        format: 0,
    }; 16],
};

/// One run of the game.
struct Session {
    cache: DiskCache<TestShader>,
    compiler: Arc<TestCompiler>,
    stored: Vec<StoredPipeline<TestShader>>,
}
impl Session {
    /// Before it is loaded.
    fn new(folder: &Folder, version: &'static str, profile: Profile) -> Self {
        let mut cache = DiskCache::new(folder.0.clone(), TITLE, profile);
        cache.version = Some(version);
        let compiler = Arc::new(TestCompiler::default());
        cache.connect(compiler.clone());
        Self { cache, compiler, stored: Vec::new() }
    }
    fn start(folder: &Folder, version: &'static str, profile: Profile) -> Self {
        let mut session = Self::new(folder, version, profile);
        session.load();
        session
    }
    fn load(&mut self) {
        self.cache.load_files(&AtomicBool::new(false), &|_, _, _, _| {});
        self.stored = self.cache.take_stored_pipelines();
    }
    fn vertex(&mut self, pica: &mut PicaState) -> Arc<TestShader> {
        match self.cache.vertex_shader(pica, &layout(), false, false) {
            VertexShader::Ready(shader) => shader,
            _ => panic!("no vertex shader"),
        }
    }
    fn compiled(&self) -> usize {
        self.compiler.compiled.swap(0, SeqCst)
    }
}
pub(crate) fn layout() -> VertexLayout {
    let mut layout = VertexLayout::zeroed();
    layout.attribute_count = 1;
    // Location 0, four floats.
    layout.attributes[0] = 3 << 8 | 4 << 11;
    layout
}
/// Draws with lighting. The program copies `v0` to `outputs` outputs.
pub(crate) fn pica(outputs: u32) -> PicaCore {
    let mut core = PicaCore::new(GuestMemory::new(false).unwrap());
    let regs = &mut core.state.regs.internal;
    regs.vs.set_output_mask((1 << outputs) - 1);
    regs.rasterizer.set_vs_output_total(1);
    regs.rasterizer.vs_output_attributes_mut()[0] = VsOutputAttributes([0x0302_0100]);
    regs.lighting.set_disable(false);
    let mut program: Vec<u32> = (0..outputs).map(|output| mov(output, 0)).collect();
    program.push(END);
    core.state.vs.write_program(0, &program);
    core.state.vs.write_swizzles(0, &[PLAIN]);
    core
}
fn pipeline(shaders: [u64; 3]) -> StaticPipelineState {
    StaticPipelineState { shaders, samples: 1, vertex: layout(), ..StaticPipelineState::zeroed() }
}

/// Uses two vertex shaders, two fragment shaders, a geometry shader and three pipelines.
fn play(session: &mut Session) -> Vec<StaticPipelineState> {
    let (mut one, mut two) = (pica(1), pica(2));
    let vertex = [session.vertex(&mut one.state), session.vertex(&mut two.state)];
    let regs = &one.state.regs.internal;
    let (geometry, _) = session.cache.geometry_shader(regs).unwrap();
    let options = [false, true].map(|color_unused| FragmentOptions { color_unused, ..Default::default() });
    let fragment = options.map(|options| session.cache.fragment_shader(regs, &options));
    fragment.iter().for_each(|shader| drop(shader.code()));
    let states = vec![
        pipeline([vertex[0].hash, geometry, fragment[0].hash]),
        pipeline([vertex[1].hash, geometry, fragment[1].hash]),
        pipeline([WIDE_TRIVIAL_VERTEX_SHADER, 0, fragment[1].hash]),
    ];
    for state in &states {
        session.cache.note_pipeline(state);
        assert!(!session.cache.note_pipeline(state));
    }
    states
}
fn stored_states(session: &Session) -> Vec<StaticPipelineState> {
    session.stored.iter().map(|stored| stored.state).collect()
}
/// Without what the writer has not written yet.
fn contents(session: &Session, kind: FileKind) -> Contents {
    session.cache.writer.wait_idle();
    Contents::read(&session.cache.path(kind, false)).unwrap()
}

#[test]
fn a_second_session_makes_nothing() {
    let folder = Folder::new();
    let mut first = Session::start(&folder, "a", PROFILE);
    let states = play(&mut first);
    let code = |session: &mut Session| {
        let mut core = pica(1);
        let vertex = session.vertex(&mut core.state);
        let (id, geometry) = session.cache.geometry_shader(&core.state.regs.internal).unwrap();
        let geometry = geometry.unwrap();
        assert_eq!(geometry.hash, id);
        let fragment = session.cache.fragment_shader(&core.state.regs.internal, &FragmentOptions::default());
        assert_eq!(vertex.stage, vk::ShaderStageFlags::VERTEX);
        assert_eq!(geometry.stage, vk::ShaderStageFlags::GEOMETRY);
        assert_eq!(fragment.stage, vk::ShaderStageFlags::FRAGMENT);
        [vertex, geometry, fragment].map(|shader| (shader.hash, shader.code()))
    };
    let made = code(&mut first);
    drop(first);
    assert_eq!(folder.names(), ["fs", "gs", "pl", "vs"].map(|kind| format!("{TITLE:016X}_{kind}.cal3ds")));

    let mut second = Session::start(&folder, "a", PROFILE);
    // Two vertex shaders, two fragment shaders, one geometry shader and the one that passes vertices on.
    assert_eq!(second.compiled(), 6);
    assert_eq!(stored_states(&second), states);
    let hashes = second.stored[0].shaders.each_ref().map(|shader| shader.as_ref().unwrap().hash);
    assert_eq!(hashes, states[0].shaders);
    assert!(second.stored[2].shaders[1].is_none());
    let before = FileKinds::sizes(&second);
    assert_eq!(play(&mut second), states);
    assert_eq!(code(&mut second), made);
    assert_eq!(second.compiled(), 0);
    assert_eq!(FileKinds::sizes(&second), before);
}
struct FileKinds;
impl FileKinds {
    const ALL: [FileKind; 4] = [FileKind::Vertex, FileKind::Fragment, FileKind::Geometry, FileKind::Pipeline];
    fn sizes(session: &Session) -> [usize; 4] {
        Self::ALL.map(|kind| contents(session, kind).entries.len())
    }
}

/// An update of the app, another driver or another setting.
#[test]
fn shaders_are_made_again_for_another_host_and_pipelines_survive() {
    let folder = Folder::new();
    let mut session = Session::start(&folder, "a", PROFILE);
    let states = play(&mut session);
    let sizes = FileKinds::sizes(&session);
    drop(session);
    for (version, profile) in [("b", PROFILE), ("b", Profile { clip_planes: false, ..PROFILE })] {
        let mut session = Session::start(&folder, version, profile);
        assert_eq!(stored_states(&session), states);
        assert_eq!(FileKinds::sizes(&session), sizes);
        assert_eq!(folder.names().len(), 4, "the new files took the place of the old ones");
        session.compiled();
        play(&mut session);
        assert_eq!(session.compiled(), 0);
        // The code in the file is that of this host.
        let mut fresh = Session::new(&folder, version, profile);
        let shader = fresh.vertex(&mut pica(1).state);
        assert_eq!(session.vertex(&mut pica(1).state).code(), shader.code());
        drop(session);
        let mut again = Session::start(&folder, version, profile);
        assert_eq!(again.vertex(&mut pica(1).state).code(), shader.code());
    }
}

/// Its configurations differ in what no attribute of the program depends on.
#[test]
fn configurations_with_the_same_source_share_a_shader() {
    let folder = Folder::new();
    let mut session = Session::start(&folder, "a", PROFILE);
    let mut core = pica(1);
    let first = session.vertex(&mut core.state);
    // Three floats instead of four, which the host loads just as well.
    let mut other_layout = layout();
    other_layout.attributes[0] = 3 << 8 | 3 << 11;
    let other_config = vertex_config(&mut core.state, &other_layout, false);
    let other_id = hash_struct(&other_config);
    assert_ne!(other_id, first.hash);
    let VertexShader::Ready(second) = session.cache.vertex_shader(&mut core.state, &other_layout, false, false) else {
        panic!("no vertex shader");
    };
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(session.compiled(), 1);
    let fragment = session.cache.fragment_shader(&core.state.regs.internal, &FragmentOptions::default());
    fragment.code();
    let file = contents(&session, FileKind::Vertex);
    let count = |kind| file.entries.iter().filter(|entry| entry.is(kind)).count();
    let counts = [EntryKind::VertexProgram, EntryKind::VertexSpirv, EntryKind::VertexConfig].map(count);
    assert_eq!(counts, [1, 1, 2]);

    // A pipeline that has the name of the second gets that of the first, and is there once.
    session.cache.note_pipeline(&pipeline([other_id, 0, fragment.hash]));
    session.cache.note_pipeline(&pipeline([first.hash, 0, fragment.hash]));
    drop(session);
    let mut session = Session::start(&folder, "a", PROFILE);
    let state = pipeline([first.hash, 0, fragment.hash]);
    assert_eq!(stored_states(&session), [state]);
    assert!(!session.cache.note_pipeline(&state));
}

#[test]
fn a_pipeline_without_its_shader_is_left_out() {
    let folder = Folder::new();
    let mut session = Session::start(&folder, "a", PROFILE);
    let states = play(&mut session);
    for index in 0..3 {
        let mut state = states[0];
        state.shaders[index] ^= 0x1000;
        session.cache.note_pipeline(&state);
    }
    drop(session);
    assert_eq!(stored_states(&Session::start(&folder, "a", PROFILE)), states);
}

/// The app is killed while it writes the last entry.
#[test]
fn a_torn_entry_is_cut_off() {
    let folder = Folder::new();
    let mut session = Session::start(&folder, "a", PROFILE);
    play(&mut session);
    let path = session.cache.path(FileKind::Vertex, false);
    let whole = contents(&session, FileKind::Vertex).entries.len();
    drop(session);
    let data = files::read(&path).unwrap();
    let ids = |contents: &Contents| contents.entries.iter().map(|entry: &Entry| entry.id).collect::<Vec<_>>();
    let all = ids(&Contents::read(&path).unwrap());
    for cut in (0..data.len()).rev().step_by(7) {
        std::fs::write(&path, &data[..cut]).unwrap();
        let kept = Contents::read(&path).unwrap();
        assert!(kept.entries.len() < whole);
        assert_eq!(ids(&kept), all[..kept.entries.len()]);
        // What is left on the disk ends with a whole entry.
        assert_eq!(ids(&Contents::read(&path).unwrap()), ids(&kept));
    }
    // A damaged byte anywhere takes what follows with it, not what comes before.
    for at in (0..data.len()).step_by(11) {
        let mut damaged = data.clone();
        damaged[at] ^= 0x10;
        std::fs::write(&path, &damaged).unwrap();
        let kept = Contents::read(&path).unwrap();
        assert!(kept.entries.len() < whole);
        assert_eq!(ids(&kept), all[..kept.entries.len()]);
    }

    // Without the last entries a session makes what is missing, and the file is whole again after it.
    std::fs::write(&path, &data[..data.len() * 2 / 3]).unwrap();
    let mut session = Session::start(&folder, "a", PROFILE);
    play(&mut session);
    drop(session);
    let mut session = Session::start(&folder, "a", PROFILE);
    session.compiled();
    play(&mut session);
    assert_eq!(session.compiled(), 0);
}

/// Writes the file again without the entries of some kinds.
fn drop_entries(session: &Session, kind: FileKind, dropped: &[EntryKind]) {
    let old = contents(session, kind);
    let file = Writer::open(&session.cache.writer, &session.cache.path(kind, false), OpenMode::Write).unwrap();
    let kinds = [
        EntryKind::FileInfo,
        EntryKind::VertexConfig,
        EntryKind::VertexProgram,
        EntryKind::VertexSpirv,
        EntryKind::FragmentConfig,
        EntryKind::FragmentSpirv,
        EntryKind::GeometryConfig,
        EntryKind::GeometrySpirv,
    ];
    for entry in &old.entries {
        let kind = kinds.into_iter().find(|&kind| entry.is(kind)).unwrap();
        if !dropped.contains(&kind) {
            file.append(kind, entry.id, old.payload(entry).unwrap().into_owned());
        }
    }
    assert!(file.finish());
}

/// The app was killed after one worker wrote a configuration and before another wrote the program that it names.
#[test]
fn a_missing_program_is_stored_with_the_next_configuration() {
    let folder = Folder::new();
    let mut session = Session::start(&folder, "a", PROFILE);
    let mut core = pica(1);
    session.vertex(&mut core.state);
    drop_entries(&session, FileKind::Vertex, &[EntryKind::VertexProgram]);
    drop(session);

    let mut session = Session::start(&folder, "a", PROFILE);
    session.compiled();
    session.vertex(&mut core.state);
    assert_eq!(session.compiled(), 0, "its code is there");
    assert!(matches!(session.cache.vertex_shader(&mut core.state, &layout(), true, false), VertexShader::Ready(_)));
    let programs =
        contents(&session, FileKind::Vertex).entries.iter().filter(|e| e.is(EntryKind::VertexProgram)).count();
    assert_eq!(programs, 1);
    drop(session);
    // So another build can make both again.
    let mut session = Session::start(&folder, "b", PROFILE);
    session.compiled();
    session.vertex(&mut core.state);
    assert_eq!(session.compiled(), 0);
}

/// It shrinks to almost nothing on disk, but reading would refuse it, and the rest of the file with it.
#[test]
fn an_entry_that_is_too_large_is_not_written() {
    let folder = Folder::new();
    let session = Session::start(&folder, "a", PROFILE);
    let file = session.cache.files[FileKind::Fragment as usize].clone().unwrap();
    file.append(EntryKind::FragmentSpirv, 1, vec![0; 4 * 1024 * 1024 + 4]);
    file.append(EntryKind::FragmentSpirv, 2, vec![0; 4 * 1024 * 1024]);
    let contents = contents(&session, FileKind::Fragment);
    assert_eq!(contents.entries.iter().map(|entry| entry.id).collect::<Vec<_>>(), [0, 2]);
    assert!(contents.entries.iter().all(|entry| contents.payload(entry).is_some()));
}

/// The code of a shader is gone, but not its configuration.
#[test]
fn missing_code_is_made_and_stored_again() {
    let folder = Folder::new();
    let mut session = Session::start(&folder, "a", PROFILE);
    play(&mut session);
    let sizes = FileKinds::sizes(&session);
    for kind in [FileKind::Vertex, FileKind::Fragment, FileKind::Geometry] {
        drop_entries(&session, kind, &[EntryKind::VertexSpirv, EntryKind::FragmentSpirv, EntryKind::GeometrySpirv]);
    }
    drop(session);
    let session = Session::start(&folder, "a", PROFILE);
    assert_eq!(session.stored.len(), 3);
    assert_eq!(FileKinds::sizes(&session), sizes);
}

#[test]
fn files_that_do_not_fit_are_started_afresh() {
    let folder = Folder::new();
    let mut session = Session::start(&folder, "a", PROFILE);
    play(&mut session);
    let paths = FileKinds::ALL.map(|kind| session.cache.path(kind, false));
    drop(session);
    let vertex = files::read(&paths[0]).unwrap();
    // Nothing, something else, and the file of another kind.
    for content in [&b""[..], b"VKCH of the C++ emulator, long enough to have a header", &vertex] {
        std::fs::write(&paths[1], content).unwrap();
        let mut session = Session::start(&folder, "a", PROFILE);
        assert_eq!(FileKinds::sizes(&session)[1], 1, "only the file info");
        // The one with the CPU's vertices needs the fragment shader as well.
        assert!(session.stored.is_empty());
        play(&mut session);
        assert_eq!(FileKinds::sizes(&session)[1], 5);
    }
}

/// The app was closed between the old file being deleted and the new one taking its name.
#[test]
fn a_new_file_without_an_old_one_is_taken() {
    let folder = Folder::new();
    let mut session = Session::start(&folder, "a", PROFILE);
    let states = play(&mut session);
    let [from, to] = [false, true].map(|is_new| session.cache.path(FileKind::Fragment, is_new));
    drop(session);
    std::fs::rename(from, to).unwrap();
    assert_eq!(stored_states(&Session::start(&folder, "a", PROFILE)), states);
}

#[test]
fn stopping_leaves_the_files_alone() {
    let folder = Folder::new();
    let mut session = Session::start(&folder, "a", PROFILE);
    let states = play(&mut session);
    let paths = FileKinds::ALL.map(|kind| session.cache.path(kind, false));
    drop(session);
    let read = |path: &Path| std::fs::read(path).unwrap();
    let before = paths.each_ref().map(|path| read(path));
    // In the middle of a file that is made anew, too.
    for stop_at in [0, 1, 3, 6] {
        let mut session = Session::new(&folder, "b", PROFILE);
        let stop = AtomicBool::new(stop_at == 0);
        let calls = AtomicUsize::new(0);
        let progress = |_, done: usize, total: usize, _: &str| {
            assert!(done < total);
            std::thread::sleep(std::time::Duration::from_millis(11));
            stop.store(calls.fetch_add(1, SeqCst) + 1 >= stop_at, SeqCst);
        };
        session.cache.load_files(&stop, &progress);
        assert!(session.cache.vertex.is_empty() || stop_at == 6);
        play(&mut session);
        drop(session);
        assert_eq!(folder.names().len(), 4, "{:?}", folder.names());
    }
    // The last one got through the vertex shaders.
    assert_eq!(paths[1..].iter().map(|path| read(path)).collect::<Vec<_>>(), before[1..]);
    assert_eq!(stored_states(&Session::start(&folder, "a", PROFILE)), states);
}

#[test]
fn a_build_without_a_version_keeps_nothing() {
    let folder = Folder::new();
    let mut session = Session::new(&folder, "a", PROFILE);
    session.cache.version = None;
    session.load();
    play(&mut session);
    drop(session);
    assert!(folder.names().is_empty());
}

/// Such a host still stores the configurations, for one that needs the shaders.
#[test]
fn geometry_shaders_only_where_they_are_needed() {
    let folder = Folder::new();
    let without = Profile { shader_barycentric: true, ..PROFILE };
    let core = pica(1);
    let regs = &core.state.regs.internal;
    let mut session = Session::start(&folder, "a", without);
    for _ in 0..2 {
        assert!(matches!(session.cache.geometry_shader(regs), Some((id, None)) if id != 0));
    }
    // The pipelines are for both hosts.
    let states = play(&mut session);
    assert_ne!(states[0].shaders[1], 0);
    let mut unlit = *regs;
    unlit.lighting.set_disable(true);
    assert!(session.cache.geometry_shader(&unlit).is_none());
    drop(session);
    let mut session = Session::start(&folder, "b", without);
    assert!(matches!(session.cache.geometry_shader(regs), Some((_, None))));
    assert_eq!(FileKinds::sizes(&session)[2], 2);
    assert_eq!(stored_states(&session), states);
    assert!(session.stored[0].shaders[1].is_none());
    drop(session);

    let mut session = Session::start(&folder, "b", PROFILE);
    assert_eq!(FileKinds::sizes(&session)[2], 3);
    assert_eq!(stored_states(&session), states);
    assert_eq!(session.stored[0].shaders[1].as_ref().unwrap().hash, states[0].shaders[1]);
    assert!(matches!(session.cache.geometry_shader(regs), Some((_, Some(_)))));
    assert!(session.cache.geometry_shader(&unlit).is_none());
}

#[test]
fn vertex_shaders_from_a_worker() {
    let folder = Folder::new();
    let mut session = Session::start(&folder, "a", PROFILE);
    let mut core = pica(1);
    let config = vertex_config(&mut core.state, &layout(), false);
    let mut other_layout = layout();
    other_layout.attributes[0] = 3 << 8 | 3 << 11;
    let other = vertex_config(&mut core.state, &other_layout, false);
    let ask =
        |session: &mut Session, core: &PicaCore, config| session.cache.find_vertex_shader(&core.state.vs, config, true);
    for _ in 0..2 {
        assert!(matches!(ask(&mut session, &core, config), VertexShader::Pending));
        assert!(matches!(ask(&mut session, &core, other), VertexShader::Pending));
    }
    assert_eq!(session.compiler.jobs.lock().len(), 2);
    // The game goes on writing. The worker has a copy.
    core.state.vs.write_program(0, &[0xFFFF_FFFF, 0xFFFF_FFFF]);
    session.compiler.work();
    // The second was made from the first, which nobody has asked for again: pipelines find it all the same.
    let VertexShader::Ready(second) = ask(&mut session, &core, other) else { panic!("not there") };
    assert_eq!(second.hash, hash_struct(&config));
    assert!(session.cache.stored_pipeline(pipeline([second.hash, 0, 0])).is_err_and(|missing| missing == 2));
    let VertexShader::Ready(first) = ask(&mut session, &core, config) else { panic!("not there") };
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(first.code(), Session::new(&folder, "a", PROFILE).vertex(&mut pica(1).state).code());
    assert!(session.cache.generations.is_empty());

    // A draw that cannot wait does not.
    let wide = VsConfig { wide_top_screen: 1, ..config };
    let fresh = pica(1);
    assert!(matches!(ask(&mut session, &fresh, wide), VertexShader::Pending));
    let VertexShader::Ready(made) = session.cache.find_vertex_shader(&fresh.state.vs, wide, false) else {
        panic!("not there")
    };
    session.compiler.work();
    let VertexShader::Ready(again) = ask(&mut session, &fresh, wide) else { panic!("not there") };
    assert!(Arc::ptr_eq(&made, &again));
}

#[test]
fn vertex_shaders_that_do_not_work_are_left_to_the_cpu() {
    let folder = Folder::new();
    let mut session = Session::start(&folder, "a", PROFILE);
    let mut core = pica(1);
    let config = vertex_config(&mut core.state, &layout(), false);
    session.compiler.refuses.store(true, SeqCst);
    for in_background in [false, true] {
        let config = VsConfig { wide_top_screen: in_background.into(), ..config };
        let mut ask = || session.cache.find_vertex_shader(&core.state.vs, config, in_background);
        if in_background {
            assert!(matches!(ask(), VertexShader::Pending));
            session.compiler.work();
        }
        for _ in 0..3 {
            let mut ask = || session.cache.find_vertex_shader(&core.state.vs, config, in_background);
            assert!(matches!(ask(), VertexShader::Unusable));
        }
        assert_eq!(session.compiled(), 1);
    }
    // A worker that panics.
    let config = VsConfig { used_attributes: 0, ..config };
    let mut ask = || session.cache.find_vertex_shader(&core.state.vs, config, true);
    assert!(matches!(ask(), VertexShader::Pending));
    session.compiler.jobs.lock().clear();
    let mut ask = || session.cache.find_vertex_shader(&core.state.vs, config, true);
    assert!(matches!(ask(), VertexShader::Unusable));
    // None of them is in the file.
    assert_eq!(FileKinds::sizes(&session)[0], 1);
}

#[test]
fn attributes_the_host_cannot_load() {
    let mut profile = PROFILE;
    let (byte, ubyte, short) = (0, 1, 2);
    profile.formats[byte * 4 + 2].needs_conversion = true;
    profile.formats[ubyte * 4 + 3].needs_conversion = true;
    profile.formats[short * 4 + 2].needs_conversion = true;
    profile.formats[short * 4 + 2].needs_emulation = true;
    profile.formats[3 * 4 + 2].needs_emulation = true;
    let mut layout = VertexLayout::zeroed();
    layout.attribute_count = 5;
    // Location, type, size, and an offset that is none of the shader's business.
    let attributes = [(3, byte, 3), (5, ubyte, 4), (0, short, 3), (15, 3, 3), (1, byte, 1), (2, byte, 3)];
    for (to, (location, kind, size)) in layout.attributes.iter_mut().zip(attributes) {
        *to = 7 | location << 4 | (kind as u32) << 8 | size << 11 | 0x3FF << 14;
    }
    let mut core = pica(1);
    let config = vertex_config(&mut core.state, &layout, true);
    assert_eq!((config.used_attributes, config.wide_top_screen), (5, 1));
    assert_eq!(config.attributes[..6], [[3, 0, 3, 0], [5, 1, 4, 0], [0, 2, 3, 0], [15, 3, 3, 0], [1, 0, 1, 0], [0; 4]]);
    let extra = vertex_extra(&config, &profile);
    let mut flags = [load_flag::FLOAT; 16];
    flags[3] = load_flag::SIGNED;
    flags[5] = load_flag::UNSIGNED;
    flags[0] = load_flag::SIGNED | load_flag::ZERO_W;
    flags[15] = load_flag::FLOAT | load_flag::ZERO_W;
    assert_eq!(extra.load_flags, flags);

    let ways = |geometry_shader, shader_barycentric, lighting_disable| {
        let extra = vertex_extra(
            &VsConfig { lighting_disable, ..config },
            &Profile { geometry_shader, shader_barycentric, ..profile },
        );
        (extra.geometry_shader, extra.tangent_basis)
    };
    assert_eq!(ways(true, false, 0), (true, false));
    assert_eq!(ways(true, false, 1), (false, false));
    assert_eq!(ways(true, true, 0), (false, false));
    assert_eq!(ways(false, true, 0), (false, false));
    assert_eq!(ways(false, false, 0), (false, true));
}

#[test]
fn what_a_draw_adds_to_its_fragment_shader() {
    let mut core = pica(1);
    let regs = &mut core.state.regs.internal;
    regs.rasterizer.scissor_test_mut().set_mode(ScissorMode::INCLUDE);
    let plain = fragment_config(regs, &FragmentOptions::default());
    assert_eq!(plain, FsConfig::new(regs));
    let options = FragmentOptions {
        depth_from_viewport: true,
        host_scissor: true,
        rows_from_top: 0b101,
        own_pixel: 0b010,
        hardware_lod: true,
        ..Default::default()
    };
    let config = fragment_config(regs, &options);
    assert!(config.framebuffer.depth_from_viewport() && config.texture.hardware_lod());
    assert_eq!((config.texture.rows_from_top(), config.texture.own_pixel()), (0b101, 0b010));
    assert_eq!(config.framebuffer.scissor_test_mode(), ScissorMode::DISABLED);
    let mut depth_only = config;
    depth_only.keep_depth_only();
    assert_eq!(fragment_config(regs, &FragmentOptions { color_unused: true, ..options }), depth_only);
    // One that keeps what is outside is no scissor of the host.
    regs.rasterizer.scissor_test_mut().set_mode(ScissorMode::EXCLUDE);
    let config = fragment_config(regs, &options);
    assert_eq!(config.framebuffer.scissor_test_mode(), ScissorMode::EXCLUDE);

    // Normals from a texture pack make another shader, which is not stored.
    let folder = Folder::new();
    let mut session = Session::start(&folder, "a", PROFILE);
    let [plain, custom] = [false, true].map(|custom_normal| {
        session.cache.fragment_shader(regs, &FragmentOptions { custom_normal, ..Default::default() })
    });
    assert_ne!(plain.hash, custom.hash);
}

#[test]
fn relaxed_precision_is_for_floats_only() {
    let op = |op: u32, operands: &[u32]| {
        let mut words = vec![(operands.len() as u32 + 1) << 16 | op];
        words.extend(operands);
        words
    };
    let head = [vec![0x0723_0203, 0x0001_0300, 0, 100, 0], op(17, &[1])].concat();
    let body = [
        op(19, &[2]),            // void
        op(22, &[3, 32]),        // float
        op(21, &[4, 32, 1]),     // int
        op(23, &[5, 3, 4]),      // vec4
        op(23, &[6, 4, 2]),      // ivec2
        op(54, &[2, 10, 0, 20]), // function: its result is no float
        op(61, &[5, 11, 30]),    // load of a vec4
        op(61, &[6, 12, 31]),    // load of an ivec2
        op(129, &[3, 13, 1, 1]), // add of floats
        op(128, &[4, 14, 1, 1]), // add of ints
        op(62, &[3, 15]),        // store
    ]
    .concat();
    let decorations = [op(71, &[11, 0]), op(71, &[13, 0])].concat();
    let module = [head.clone(), body.clone()].concat();
    assert_eq!(relax::relax_precision(module.clone()), [head, decorations, body].concat());
    // One that ends in the middle of an instruction stays as it is.
    let torn = module[..module.len() - 1].to_vec();
    assert_eq!(relax::relax_precision(torn.clone()), torn);
}

/// These structs are in the files. If one of these numbers changes, change the version in `FileKind::layout`.
#[test]
fn layouts_of_what_is_stored() {
    let vs = [
        offset_of!(VsConfig, swizzle_hash),
        offset_of!(VsConfig, entry),
        offset_of!(VsConfig, outputs),
        offset_of!(VsConfig, output_map),
        offset_of!(VsConfig, bool_mask),
        offset_of!(VsConfig, bool_values),
        offset_of!(VsConfig, lighting_disable),
        offset_of!(VsConfig, wide_top_screen),
        offset_of!(VsConfig, used_attributes),
        offset_of!(VsConfig, attributes),
        offset_of!(VsConfig, gs),
        size_of::<VsConfig>(),
    ];
    assert_eq!(vs, [8, 16, 20, 24, 88, 90, 92, 93, 94, 96, 160, 200]);
    let gs = [
        offset_of!(GsConfig, gs_outputs),
        offset_of!(GsConfig, vs_output_total),
        offset_of!(GsConfig, output_attributes),
        size_of::<GsConfig>(),
    ];
    assert_eq!(gs, [4, 8, 12, 40]);
    let pipeline = [
        offset_of!(StaticPipelineState, attachments),
        offset_of!(StaticPipelineState, rasterization),
        offset_of!(StaticPipelineState, depth_stencil),
        offset_of!(StaticPipelineState, blend_enable),
        offset_of!(StaticPipelineState, color_write_mask),
        offset_of!(StaticPipelineState, logic_op),
        offset_of!(StaticPipelineState, blend),
        offset_of!(StaticPipelineState, vertex),
        offset_of!(StaticPipelineState, samples),
        offset_of!(StaticPipelineState, colour_input),
        size_of::<StaticPipelineState>(),
    ];
    assert_eq!(pipeline, [24, 32, 36, 40, 44, 48, 52, 56, 148, 152, 160]);
}

/// The driver takes what is made, and what comes back from the disk.
#[test]
fn modules_on_the_gpu() {
    struct Gpu(Arc<Device>);
    struct Module(Arc<Device>, vk::ShaderModule);
    impl Drop for Module {
        fn drop(&mut self) {
            unsafe { self.0.raw.destroy_shader_module(self.1, None) };
        }
    }
    impl MakeShader<Module> for Gpu {
        fn compile(&self, _: u64, _: vk::ShaderStageFlags, spirv: &[u32]) -> Option<Arc<Module>> {
            let info = vk::ShaderModuleCreateInfo::default().code(spirv);
            let module = unsafe { self.0.raw.create_shader_module(&info, None) }.ok()?;
            Some(Arc::new(Module(self.0.clone(), module)))
        }
        fn compile_later(&self, hash: u64, stage: vk::ShaderStageFlags, make: MakeSpirv) -> Arc<Module> {
            self.compile(hash, stage, &make().unwrap()).unwrap()
        }
        fn queue(&self, job: Box<dyn FnOnce() + Send>) {
            job();
        }
    }
    let Some(device) = device() else { return };
    let folder = Folder::new();
    let profile = device.profile(&cal3ds_api::Settings::default());
    let mut core = pica(2);
    for expected in [0, 1] {
        let mut cache = DiskCache::<Module>::new(folder.0.clone(), TITLE, profile);
        cache.version = Some("a");
        cache.connect(Arc::new(Gpu(device.clone())));
        cache.load_files(&AtomicBool::new(false), &|_, _, _, _| {});
        assert_eq!((cache.vertex.len(), cache.fragment.len()), (expected, expected));
        assert!(matches!(cache.vertex_shader(&mut core.state, &layout(), true, true), VertexShader::Ready(_)));
        cache.fragment_shader(&core.state.regs.internal, &FragmentOptions::default());
        cache.geometry_shader(&core.state.regs.internal);
        cache.trivial_vertex_shader(false);
        cache.trivial_vertex_shader(true);
    }
    assert_no_misuse();
}
