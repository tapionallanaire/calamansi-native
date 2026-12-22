//! On-device and PC AOT static recompilation pipeline for Calamansi Native.
//!
//! Powered by `recomp3ds` (3dsrecomp v9 + CRO modules + native division overrides + bundled hints)
//! plus GARC/mini/LZ11/DVLB vertex shader extraction so Vulkan pre-warms shaders before frame 1.

use crate::build_identity::CodeSources;
use crate::object_cache::ObjectCache;
use crate::profiles::{profile_for_title, TitleProfile};
use crate::title_code;
use crate::toolchain::Toolchain;
use anyhow::{anyhow, Context, Result};
use recomp3ds::abi::Memory;
use recomp3ds::build::Event;
use recomp3ds::compile;
use recomp3ds::rom::Title;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Raised whenever builds made before stop running: 3 is recompiler interface 9 (`recomp_abi::ABI`),
/// whose code reaches memory through views.
pub const BUILD_SCHEMA_VERSION: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DumpInfo {
    pub title_id: u64,
    pub title_id_hex: String,
    pub app_title: String,
    pub product_code: String,
    pub is_new3ds: bool,
    /// which revision of the title's code the file has
    #[serde(default)]
    pub remaster_version: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildManifest {
    pub schema_version: u32,
    pub dump_path: String,
    pub library_path: String,
    pub vertex_dir: String,
    pub info: DumpInfo,
    pub profile: Option<TitleProfile>,
    pub generated_files: usize,
    pub generated_bytes: usize,
    pub override_count: usize,
    pub vertex_shaders_extracted: usize,
    pub build_secs: f32,
    #[serde(default)]
    pub sources: CodeSources,
    /// `CodeSources::identity` when it was built, empty for a build from before there was one
    #[serde(default)]
    pub identity: String,
}

#[derive(Debug, Clone)]
pub struct BuildProgress {
    pub pct: u32,
    pub detail: String,
    /// about how long compiling still takes, once there is something to tell it by
    pub seconds_left: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceJudge {
    pub tier: String,
    pub jobs: usize,
    pub why: String,
}

/// Judge whether this Android device has enough CPU/RAM to recompile on-device and optimal job count.
pub fn judge_android_device() -> DeviceJudge {
    let cpuinfo = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let meminfo = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let v = recomp3ds::phone::judge(&cpuinfo, &meminfo);
    let tier = match v.tier {
        recomp3ds::phone::Tier::Blocked => "blocked",
        recomp3ds::phone::Tier::Warned => "warned",
        recomp3ds::phone::Tier::Fine => "fine",
    };
    DeviceJudge {
        tier: tier.to_owned(),
        jobs: v.jobs,
        why: v.why,
    }
}

/// Inspect a `.3ds` / `.cci` / `.cxi` dump header without building.
pub fn inspect_ctr_dump(dump_path: &Path) -> Result<DumpInfo> {
    let title = Title::load(dump_path)
        .map_err(|e| anyhow!("load 3DS dump {}: {e}", dump_path.display()))?;
    let tid = title.program_id();
    let tid_hex = format!("{tid:016X}");
    let profile = profile_for_title(tid);
    let app_title = profile
        .as_ref()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| {
            dump_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| tid_hex.clone())
        });
    let product_code = profile
        .as_ref()
        .map(|p| p.product_code.clone())
        .unwrap_or_else(|| "CTR-P-XXXX".to_owned());
    Ok(DumpInfo {
        title_id: tid,
        title_id_hex: tid_hex,
        app_title,
        product_code,
        is_new3ds: false,
        remaster_version: title.exheader.remaster_version,
    })
}

/// Percent done when compiling starts and ends, the long part of a build.
const COMPILE_FROM: u32 = 18;
const COMPILE_TO: u32 = 86;

/// In a title's build folder: where a build works, wiped before and after.
const WORK_DIR: &str = ".work";
/// The objects the next build reuses.
const CACHE_DIR: &str = "code-cache";
/// A finished build's library and shaders, `code-<when it was built>`. The manifest names the one in use.
const CODE_PREFIX: &str = "code-";

/// The compiler and its settings are the process's, and so is the memory they take.
static RUNNING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// What to build and with what.
pub struct BuildRequest<'a> {
    pub dump: &'a Path,
    /// the title's build folder
    pub out_dir: &'a Path,
    /// the title the dump has to be, when the player already chose one
    pub title_id: Option<u64>,
    /// the title's decrypted update, whose code is built in place of the dump's
    pub update: Option<&'a Path>,
    /// a data folder whose mods/<title ID> changes the code
    pub mods_dir: Option<&'a Path>,
    /// how the code reaches memory, what this device can when none
    pub memory: Option<Memory>,
    /// none for this PC's own compiler and system
    pub toolchain: Option<&'a Toolchain>,
    pub jobs: Option<usize>,
    /// where the dump, the update and the build folder will be on the device, when that is another one
    pub installed_at: Option<InstalledAt>,
    pub cancel: Option<&'a AtomicBool>,
}

#[derive(Debug, Clone)]
pub struct InstalledAt {
    pub dump: String,
    pub update: String,
    pub mods_dir: String,
    pub out_dir: String,
}

impl<'a> BuildRequest<'a> {
    pub fn new(dump: &'a Path, out_dir: &'a Path) -> BuildRequest<'a> {
        BuildRequest {
            dump,
            out_dir,
            title_id: None,
            update: None,
            mods_dir: None,
            memory: None,
            toolchain: None,
            jobs: None,
            installed_at: None,
            cancel: None,
        }
    }
}

/// Builds a title's native library and its vertex shader list into `request.out_dir`.
///
/// The build in use stays as it is until the new one is complete, and one that ends early leaves its
/// compiled objects to the next. One build runs at a time in a process.
pub fn build_title_package<F>(request: &BuildRequest, on_progress: F) -> Result<BuildManifest>
where
    F: Fn(BuildProgress) + Sync,
{
    let Some(_running) = RUNNING.try_lock() else {
        return Err(anyhow!("another game is being built; wait for it to finish, then try again"));
    };
    let work = request.out_dir.join(WORK_DIR);
    let _ = fs::remove_dir_all(&work);
    let finished = AtomicBool::new(false);
    let built = std::thread::scope(|scope| {
        // the generated C leaves hundreds of MB unwritten in memory, enough for Android to end the app
        // over, so what is there is written out every second
        let flusher = scope.spawn(|| {
            while !finished.load(Ordering::Acquire) {
                write_out_files();
                std::thread::park_timeout(Duration::from_secs(1));
            }
        });
        let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| build(request, &work, &on_progress)))
            .unwrap_or_else(|panic| Err(anyhow!("the build failed unexpectedly: {}", panic_text(&*panic))));
        finished.store(true, Ordering::Release);
        flusher.thread().unpark();
        built
    });
    let _ = fs::remove_dir_all(&work);
    built.map_err(explain)
}

fn write_out_files() {
    #[cfg(unix)]
    {
        extern "C" {
            fn sync();
        }
        // SAFETY: takes nothing and can't fail
        unsafe { sync() };
    }
}

fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    let text = panic.downcast_ref::<String>().map(String::as_str).or_else(|| panic.downcast_ref::<&str>().copied());
    text.unwrap_or("no reason given").to_owned()
}

fn disk_full(text: &str) -> bool {
    ["No space left on device", "os error 28", "os error 112"].iter().any(|sign| text.contains(sign))
}

/// Says a full disk plainly, however deep in a compiler's complaint it is.
fn explain(error: anyhow::Error) -> anyhow::Error {
    if disk_full(&format!("{error:#}")) {
        return anyhow!("the device ran out of storage. Free about 1 GB and build again; it goes on from what is already compiled");
    }
    error
}

fn build(request: &BuildRequest, work: &Path, on_progress: &(dyn Fn(BuildProgress) + Sync)) -> Result<BuildManifest> {
    let started = Instant::now();
    let say = |pct: u32, detail: String| on_progress(BuildProgress { pct, detail, seconds_left: None });
    let stopped = || request.cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed));
    let failed = |e: String| if e == "stopped" { anyhow!("the build was stopped") } else { anyhow!("AOT build failed: {e}") };
    say(3, "Inspecting 3DS NCCH / ExHeader & CRO modules...".to_owned());

    let info = inspect_ctr_dump(request.dump)?;
    let title_id = info.title_id;
    if let Some(wanted) = request.title_id.filter(|&wanted| wanted != title_id) {
        return Err(anyhow!(
            "{} is another game: {} ({title_id:016X}), not {}",
            request.dump.file_name().unwrap_or_default().to_string_lossy(),
            info.app_title,
            profile_for_title(wanted).map_or_else(|| format!("{wanted:016X}"), |profile| profile.name)
        ));
    }
    let mut sources = CodeSources::read(title_id, info.remaster_version, request.update, request.mods_dir)?;
    let memory = request.memory.unwrap_or_else(Memory::here);
    let identity = sources.identity(title_id, memory);

    let generated = work.join("generated");
    let mut hand = work.join("overrides");
    let staged = work.join("code");
    let temporary = work.join("tmp");
    for dir in [&generated, &hand, &staged, &temporary] {
        fs::create_dir_all(dir).with_context(|| format!("create build folder {}", dir.display()))?;
    }

    // SAFETY: RUNNING is held, and only builds read these
    unsafe {
        std::env::set_var("TMPDIR", &temporary);
        if let Some(jobs) = request.jobs {
            std::env::set_var("RECOMP_JOBS", jobs.max(1).to_string());
        }
    }
    let compiler = request.toolchain.map(Toolchain::select);
    let mut compiler = compile::check(compiler.as_ref()).map_err(|e| anyhow!(e))?;
    compiler.leading.extend(memory.compiler_flags().iter().map(|flag| flag.to_string()));

    let overrides = title_code::overrides(title_id, sources.build());
    for (name, source) in &overrides {
        fs::write(hand.join(name), source.as_bytes()).with_context(|| format!("write the override {name}"))?;
    }
    if overrides.is_empty() && title_code::has_overrides(title_id) {
        log::warn!("no overrides are made for {:?} of {title_id:016X}, it is built without any", sources.build());
    }

    say(8, format!("Discovering functions & CRO modules in {}...", info.app_title));
    let changes = zakuro_core::recompile_changes::Changes::read(request.dump, request.update, title_id, request.mods_dir)
        .map_err(|e| anyhow!("the code of the update or of a mod can't be read: {e}"))?;
    if let Some(changes) = &changes {
        log::info!("the update and mods change {}", changes.describe());
        hand = crate::content::overrides_that_fit(request.update, &hand, request.dump, changes, &work.join("fitting"))?;
    }
    let module = |path: &str| changes.as_ref()?.module(path);
    let mods = match &changes {
        Some(changes) => recomp3ds::Mods { code: changes.code.as_deref(), exheader: changes.exheader.as_deref(), romfs: Some(&module) },
        None => recomp3ds::Mods::default(),
    };
    let (generated_files, generated_bytes, override_count) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    let c = recomp3ds::build::generate(request.dump, |_| generated.clone(), Some(&hand), mods, &|event| match event {
        Event::Generated { files, bytes, overrides } => {
            generated_files.store(files, Ordering::Relaxed);
            generated_bytes.store(bytes, Ordering::Relaxed);
            override_count.store(overrides, Ordering::Relaxed);
            say(
                COMPILE_FROM,
                format!("Generated {files} C units ({:.1} MiB, {overrides} overrides); compiling native arm64...", bytes as f64 / (1024.0 * 1024.0)),
            );
        }
        Event::Note(note) => log::info!("recomp: {note}"),
        _ => {}
    })
    .map_err(failed)?;
    if stopped() {
        return Err(failed("stopped".to_owned()));
    }

    let cache_dir = request.out_dir.join(CACHE_DIR);
    let cache = ObjectCache::open(&cache_dir).map_err(|e| anyhow!(e))?;
    let plan = cache.plan(&c.dir, &c.sources, &compiled_with(&compiler, request.toolchain)).map_err(|e| anyhow!(e))?;
    let reused = c.sources.len() - plan.compile.len();
    log::info!("{reused} of {} files reused from the last build", c.sources.len());
    let keys: HashMap<&str, &str> =
        c.sources.iter().zip(&plan.keys).filter_map(|(source, key)| Some((source.as_str(), key.as_deref()?))).collect();
    let size = |source: &str| fs::metadata(c.dir.join(source)).map_or(0, |file| file.len());
    let to_compile = plan.compile.iter().map(|source| size(source)).sum::<u64>();
    let compiled = AtomicU64::new(0);
    let compiling = Instant::now();
    let progress = |done: usize, total: usize, source: Option<&str>| {
        if let Some(source) = source {
            // kept as soon as it is written, for the next build when this one is cut short
            if let Some(Err(e)) = keys.get(source).map(|key| cache.keep_object(&c.dir, source, key)) {
                log::warn!("{e}");
            }
            compiled.fetch_add(size(source), Ordering::Relaxed);
        }
        // by size: the biggest files go first, so their count says little about the time left
        let bytes = compiled.load(Ordering::Relaxed);
        on_progress(BuildProgress {
            pct: compile_percent(bytes, to_compile),
            detail: if reused > 0 {
                format!("Compiling native AOT code ({done}/{total} units, {reused} reused)...")
            } else {
                format!("Compiling native AOT code ({done}/{total} units)...")
            },
            seconds_left: seconds_left(compiling.elapsed(), bytes, to_compile),
        });
        !stopped()
    };
    compile::objects(&compiler, &c.dir, &plan.compile, &progress, false).map_err(failed)?;

    say(COMPILE_TO, "Linking the native library...".to_owned());
    let objects: Vec<PathBuf> = c.sources.iter().map(|source| c.dir.join(source).with_extension("o")).collect();
    let library_name = if request.toolchain.is_none() && cfg!(windows) {
        format!("{}.dll", info.title_id_hex)
    } else {
        format!("lib{}.so", info.title_id_hex)
    };
    let library = staged.join(&library_name);
    if let Err(e) = compile::shared(&compiler, &objects, &library) {
        if blames_kept_objects(reused, &e) {
            let _ = fs::remove_dir_all(&cache_dir);
        }
        return Err(failed(e));
    }
    if let Err(e) = cache.keep(&c.dir, &c.sources, &plan.keys) {
        log::warn!("not every object was kept, so the next build compiles more: {e}");
    }
    let _ = fs::remove_dir_all(&generated);

    // Extract all DVLB vertex shaders from ExeFS + RomFS (GARC / mini / LZ11 / SARC / darc / NARC)
    say(91, "Extracting vertex shaders (GARC/BCH/DVLB) for zero-stutter pre-warm...".to_owned());
    let vertex_shaders_extracted = match Title::load(request.dump) {
        Ok(title) => {
            let found = recomp3ds::shaders::find(&title);
            recomp3ds::shaders::write_vertex_list(&found, &staged.join("vertex")).unwrap_or(0)
        }
        Err(_) => 0,
    };
    if stopped() {
        return Err(failed("stopped".to_owned()));
    }

    let code_dir = install_code(request.out_dir, &staged, &library)?;
    let mut dump_path = request.dump.to_string_lossy().into_owned();
    let mut installed = request.out_dir.join(&code_dir).to_string_lossy().into_owned();
    let mut separator = std::path::MAIN_SEPARATOR;
    if let Some(at) = &request.installed_at {
        dump_path = at.dump.clone();
        installed = format!("{}/{code_dir}", at.out_dir);
        separator = '/';
        if let Some(update) = &mut sources.update {
            update.path = at.update.clone();
        }
        if !sources.mods_dir.is_empty() {
            sources.mods_dir = at.mods_dir.clone();
        }
    }
    let manifest = BuildManifest {
        schema_version: BUILD_SCHEMA_VERSION,
        dump_path,
        library_path: format!("{installed}{separator}{library_name}"),
        vertex_dir: format!("{installed}{separator}vertex"),
        profile: profile_for_title(title_id),
        info,
        generated_files: generated_files.into_inner(),
        generated_bytes: generated_bytes.into_inner(),
        override_count: override_count.into_inner(),
        vertex_shaders_extracted,
        build_secs: started.elapsed().as_secs_f32(),
        sources,
        identity,
    };
    // the vertex list too is on the disk before the manifest names it
    write_out_files();
    // the one step that puts the new build in the old one's place
    if let Err(e) = save_build_manifest(request.out_dir, &manifest) {
        let _ = fs::remove_dir_all(request.out_dir.join(&code_dir));
        return Err(e);
    }
    remove_other_code(request.out_dir, &code_dir, &library_name);

    say(100, format!("Build complete in {:.1}s ({vertex_shaders_extracted} vertex shaders extracted)!", manifest.build_secs));
    Ok(manifest)
}

/// Whether a failed link can be a kept object's fault: one that a power cut left empty would fail every
/// build from here on. A full disk isn't, and neither is anything when all of them were compiled just now
/// (Android ending the linker for memory), so those stay for the next build.
fn blames_kept_objects(reused: usize, error: &str) -> bool {
    reused > 0 && !disk_full(error)
}

/// What decides an object besides its C, for the cache's keys.
fn compiled_with(compiler: &compile::Compiler, toolchain: Option<&Toolchain>) -> String {
    [
        compiler.version().unwrap_or_default(),
        compiler.leading.join(" "),
        compile::object_flags(compiler).join(" "),
        toolchain.map(Toolchain::sysroot_version).unwrap_or_default(),
    ]
    .join("\n")
}

fn compile_percent(done: u64, total: u64) -> u32 {
    COMPILE_FROM + (u64::from(COMPILE_TO - COMPILE_FROM) * done.min(total) / total.max(1)) as u32
}

/// The rest at the pace so far, once a twentieth is done and a few seconds went by.
fn seconds_left(elapsed: Duration, done: u64, total: u64) -> Option<u32> {
    if done == 0 || done * 20 < total || elapsed < Duration::from_secs(5) {
        return None;
    }
    Some((elapsed.as_secs_f64() * total.saturating_sub(done) as f64 / done as f64).ceil() as u32)
}

/// Moves a complete build out of the work folder under a name of its own, so the library a game runs
/// from is never written to, and gives that name.
fn install_code(out_dir: &Path, staged: &Path, library: &Path) -> Result<String> {
    // Android loads code only from files nothing can write to
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(library, fs::Permissions::from_mode(0o555)).context("make the library read-only")?;
    }
    // opened for reading: on Windows a file only syncs through a handle that can write, and nothing there depends on it
    if cfg!(unix) {
        fs::File::open(library).and_then(|file| file.sync_all()).context("write out the library")?;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_millis());
    let name = (now..).map(|stamp| format!("{CODE_PREFIX}{stamp:x}")).find(|name| !out_dir.join(name).exists()).unwrap_or_default();
    fs::rename(staged, out_dir.join(&name)).with_context(|| format!("install the build as {name}"))?;
    Ok(name)
}

/// Removes every other build of the title: the one just replaced, one whose install was cut short, and
/// the library and shaders of a build from before each had a folder of its own.
fn remove_other_code(out_dir: &Path, code_dir: &str, library_name: &str) {
    let Ok(entries) = fs::read_dir(out_dir) else { return };
    for path in entries.flatten().map(|entry| entry.path()) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name == code_dir || name == CACHE_DIR {
            continue;
        }
        if name.starts_with(CODE_PREFIX) || name == "vertex" {
            let _ = fs::remove_dir_all(&path);
        } else if name == library_name {
            let _ = fs::remove_file(&path);
        }
    }
}

/// The build in `build_dir`, unless this version of the app can't run it. Whether it still fits the game's
/// update and mods is for [`BuildManifest::check_sources`].
pub fn load_build_manifest(build_dir: &Path) -> Result<BuildManifest> {
    let raw = fs::read_to_string(build_dir.join("manifest.json"))
        .with_context(|| format!("read manifest.json in {}", build_dir.display()))?;
    let manifest: BuildManifest =
        serde_json::from_str(&raw).context("parse build manifest.json")?;
    if manifest.schema_version != BUILD_SCHEMA_VERSION {
        return Err(anyhow!(
            "this game was prepared by another version of Calamansi Native (build format {}, this one runs {BUILD_SCHEMA_VERSION}); prepare it again",
            manifest.schema_version
        ));
    }
    if manifest.sources.identity(manifest.info.title_id, Memory::here()) != manifest.identity {
        return Err(out_of_date("Calamansi Native was updated"));
    }
    Ok(manifest)
}

fn out_of_date(why: &str) -> anyhow::Error {
    anyhow!("this game's native code is out of date: {why}. Prepare it again; what did not change is reused")
}

impl BuildManifest {
    /// Refuses code made for another update or other mods than the game has now. Reads the update and
    /// every mod that changes code, so not for the main thread.
    pub fn check_sources(&self, update: Option<&Path>, data_dir: &Path) -> Result<()> {
        let title_id = self.info.title_id;
        let now = CodeSources::read(title_id, self.sources.remaster_version, update, Some(data_dir))?;
        if now.identity(title_id, Memory::here()) != self.identity {
            return Err(out_of_date("its update or a mod that changes its code was added, switched or removed"));
        }
        Ok(())
    }
}

/// Why a game that was built can't start, or none when it can or was never built.
pub fn outdated(build_dir: &Path) -> Option<String> {
    if !build_dir.join("manifest.json").is_file() {
        return None;
    }
    load_build_manifest(build_dir).err().map(|error| format!("{error:#}"))
}

pub fn save_build_manifest(build_dir: &Path, manifest: &BuildManifest) -> Result<()> {
    let json = serde_json::to_string_pretty(manifest).context("serialize manifest.json")?;
    // whole or not at all: a build is the one its manifest names
    let partial = build_dir.join("manifest.json.partial");
    let write = || -> std::io::Result<()> {
        let mut file = fs::File::create(&partial)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        fs::rename(&partial, build_dir.join("manifest.json"))
    };
    write().context("write manifest.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    const TITLE: u64 = 0x0004_0000_0003_0800;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let dir = std::env::temp_dir().join(format!("ctr-builder-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Dir(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn manifest() -> BuildManifest {
        let sources = CodeSources::default();
        BuildManifest {
            schema_version: BUILD_SCHEMA_VERSION,
            dump_path: String::new(),
            library_path: String::new(),
            vertex_dir: String::new(),
            info: DumpInfo {
                title_id: TITLE,
                title_id_hex: String::new(),
                app_title: String::new(),
                product_code: String::new(),
                is_new3ds: false,
                remaster_version: 0,
            },
            profile: None,
            generated_files: 0,
            generated_bytes: 0,
            override_count: 0,
            vertex_shaders_extracted: 0,
            build_secs: 0.0,
            identity: sources.identity(TITLE, Memory::here()),
            sources,
        }
    }

    #[test]
    fn a_build_of_another_format_is_refused_with_why() {
        let dir = Dir::new("schema");
        let mut manifest = manifest();
        save_build_manifest(&dir.0, &manifest).unwrap();
        assert!(load_build_manifest(&dir.0).is_ok());
        manifest.schema_version = 2;
        save_build_manifest(&dir.0, &manifest).unwrap();
        let error = load_build_manifest(&dir.0).unwrap_err().to_string();
        assert!(error.contains("prepare it again"), "{error}");
    }

    #[test]
    fn a_build_of_other_code_is_out_of_date() {
        let dir = Dir::new("identity");
        assert_eq!(outdated(&dir.0), None, "never built");
        let mut manifest = manifest();
        save_build_manifest(&dir.0, &manifest).unwrap();
        assert_eq!(outdated(&dir.0), None);
        manifest.identity = "of another recompiler".into();
        save_build_manifest(&dir.0, &manifest).unwrap();
        assert!(outdated(&dir.0).unwrap().contains("was updated"));

        // a build from before builds had an identity
        let mut old = serde_json::to_value(&manifest).unwrap();
        old.as_object_mut().unwrap().retain(|key, _| key != "identity" && key != "sources");
        fs::write(dir.0.join("manifest.json"), old.to_string()).unwrap();
        assert!(outdated(&dir.0).is_some());
    }

    #[test]
    fn a_new_build_takes_the_old_ones_place_only_when_complete() {
        let dir = Dir::new("install");
        let at = |name: &str| dir.0.join(name);
        let stage = |text: &str| {
            fs::create_dir_all(at("work/vertex")).unwrap();
            fs::write(at("work/libX.so"), text).unwrap();
            install_code(&dir.0, &at("work"), &at("work/libX.so")).unwrap()
        };
        // what an older app left, the kept objects, and the driver's cache
        fs::create_dir_all(at("vertex")).unwrap();
        fs::create_dir_all(at(CACHE_DIR)).unwrap();
        fs::write(at("libX.so"), "old").unwrap();
        fs::write(at("vk_pipeline_cache.bin"), "pipelines").unwrap();

        let first = stage("first");
        assert!(at("libX.so").is_file(), "still there until the manifest names the new one");
        remove_other_code(&dir.0, &first, "libX.so");
        let second = stage("second");
        assert_ne!(first, second);
        assert_eq!(fs::read_to_string(at(&first).join("libX.so")).unwrap(), "first");
        remove_other_code(&dir.0, &second, "libX.so");

        let mut left: Vec<String> = fs::read_dir(&dir.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        let mut expected = vec![CACHE_DIR.to_owned(), second, "vk_pipeline_cache.bin".to_owned()];
        expected.sort();
        assert_eq!(left, expected);
    }

    #[test]
    fn a_failed_build_leaves_the_last_one_and_the_next_can_start() {
        let dir = Dir::new("failed");
        save_build_manifest(&dir.0, &manifest()).unwrap();
        let missing = dir.0.join("missing.cci");
        for _ in 0..2 {
            let error = build_title_package(&BuildRequest::new(&missing, &dir.0), |_| {}).unwrap_err().to_string();
            assert!(error.contains("missing.cci"), "{error}");
        }
        let error = build_title_package(&BuildRequest::new(&missing, &dir.0), |_| panic!("a bug")).unwrap_err().to_string();
        assert!(error.contains("unexpectedly: a bug"), "{error}");
        assert_eq!(outdated(&dir.0), None);
        assert!(!dir.0.join(WORK_DIR).exists());

        let _running = RUNNING.lock();
        let error = build_title_package(&BuildRequest::new(&missing, &dir.0), |_| {}).unwrap_err().to_string();
        assert!(error.contains("another game is being built"), "{error}");
    }

    #[test]
    fn a_full_disk_is_said_plainly() {
        let deep = anyhow!("AOT build failed: 1 failed to compile, code001.c (error: unable to open output file: 'No space left on device')");
        assert!(explain(deep).to_string().contains("ran out of storage"));
        assert_eq!(explain(anyhow!("something else")).to_string(), "something else");
    }

    #[test]
    fn only_a_reused_object_can_make_the_cache_bad() {
        assert!(blames_kept_objects(3, "linking failed (exit code: 1): x.o: unknown file type"));
        assert!(!blames_kept_objects(0, "linking failed (signal: 9)"));
        assert!(!blames_kept_objects(3, "linking failed: No space left on device"));
    }

    #[test]
    fn progress_follows_the_bytes_compiled() {
        assert_eq!(compile_percent(0, 100), COMPILE_FROM);
        assert_eq!(compile_percent(50, 100), 52);
        assert_eq!(compile_percent(100, 100), COMPILE_TO);
        assert_eq!(compile_percent(0, 0), COMPILE_FROM, "everything reused");
        let after = Duration::from_secs(30);
        assert_eq!(seconds_left(after, 25, 100), Some(90));
        assert_eq!(seconds_left(after, 100, 100), Some(0));
        assert_eq!(seconds_left(after, 1, 100), None, "too early to tell");
        assert_eq!(seconds_left(Duration::from_secs(1), 25, 100), None);
    }
}
