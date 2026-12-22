// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-logging-diagnostics`: what a profiling build needs to find out why a game is slow on a device that
//! nobody can attach a debugger to.
//!
//! The person with the device plays for a minute and copies the `log` folder of the user folder. In it are:
//!
//! - the log, with a description of the device at its start and a line on the state of the system (clocks, thermal
//!   state, GPU load) beside every summary of the hitch tracker;
//! - the log of a Mesa driver (`driver_log.txt`), which is also copied into ours line by line. Our build of Turnip adds
//!   its diagnostic log (`TU_AZAHAR_DIAG`);
//! - what the driver or the emulator wrote besides: GPU traces (`gpu_trace*`), dumped frames (`frame-dump-*`).
//!
//! `diag.txt` in the user folder sets what `adb shell setprop` would otherwise. One setting per line, `#` starts a
//! comment:
//!
//! ```text
//! debug.azahar.experiment3=16                a debug.azahar.* setting, as the system property
//! TU_DEBUG=perf                              anything else: the environment of the driver
//! MESA_GPU_TRACEFILE=%FILES%/gpu_trace.txt   %FILES% is the folder the driver can write to
//! dump_frames_at=30,90                       seconds into a game at which a frame is dumped; nothing for never
//! comparison=off                             see `on_vblank`
//! ```
//!
//! At the start, before the graphics driver is loaded, since it reads its environment as it comes in:
//! [`load_control_file`], [`collect_files`] (what the last run left; the driver starts its log anew),
//! [`prepare_driver_environment`], [`refresh_settings`](super::trace_markers::refresh_settings), [`log_device_report`].
//! [`collect_files`] again when a game ends. All of them do nothing in other builds.

use super::PROFILING;
use super::experiments::Experiment;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

const CONTROL_FILE: &str = "diag.txt";
const DRIVER_LOG: &str = "driver_log.txt";
/// The driver and the figures of the kernel exist there only.
const ON_DEVICE: bool = PROFILING && cfg!(target_os = "android");

/// What `diag.txt` says.
#[derive(Debug, Default, PartialEq, Eq)]
struct Control {
    properties: BTreeMap<String, String>,
    driver_environment: Vec<(String, String)>,
    /// Rising. `None` if the file does not say when, which leaves it to the emulator.
    frame_dumps: Option<Vec<u32>>,
    comparison_off: bool,
}

static CONTROL: Mutex<Control> = Mutex::new(Control {
    properties: BTreeMap::new(),
    driver_environment: Vec::new(),
    frame_dumps: None,
    comparison_off: false,
});

impl Control {
    /// Also returns the settings as they were understood, for the log.
    fn parse(text: &str) -> (Self, Vec<(&str, &str)>) {
        let mut control = Self::default();
        let settings: Vec<_> = text
            .lines()
            .filter_map(|line| line.split('#').next()?.split_once('='))
            .map(|(name, value)| (name.trim(), value.trim()))
            // A zero cannot be in an environment variable.
            .filter(|(name, value)| !name.is_empty() && !name.contains('\0') && !value.contains('\0'))
            .collect();
        for &(name, value) in &settings {
            match name {
                "comparison" => control.comparison_off = value == "off",
                "dump_frames_at" => {
                    let times = control.frame_dumps.get_or_insert_default();
                    let numbers = value.split(',').map(str::trim).filter(|number| !number.is_empty());
                    times.extend(numbers.map(|number| leading_number(number, 10) as u32));
                    times.sort_unstable();
                }
                _ if name.starts_with("debug.azahar.") => {
                    control.properties.insert(name.to_owned(), value.to_owned());
                }
                _ => control.driver_environment.push((name.to_owned(), value.to_owned())),
            }
        }
        (control, settings)
    }
}

/// The number a text begins with, 0 if there is none: `strtol`. With base 0 the text says the base, as in C: `0x1F`,
/// `017`, `15`.
pub(super) fn leading_number(text: &str, base: u32) -> i64 {
    let text = text.trim_start();
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, text.strip_prefix('+').unwrap_or(text)),
    };
    let (base, digits) = match digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")) {
        Some(hex) if base == 0 => (16, hex),
        _ if base == 0 => (if digits.starts_with('0') { 8 } else { 10 }, digits),
        _ => (base, digits),
    };
    let number = digits
        .chars()
        .map_while(|c| c.to_digit(base))
        .fold(0i64, |number, digit| number.saturating_mul(base as i64).saturating_add(digit as i64));
    sign * number
}

/// Takes the settings of `diag.txt`, if there is one.
pub fn load_control_file(user_dir: &Path) {
    if !PROFILING {
        return;
    }
    let text = match std::fs::read(user_dir.join(CONTROL_FILE)) {
        Ok(text) if !text.is_empty() => text,
        _ => {
            log::info!(target: "Common", "Diagnostics: no {CONTROL_FILE} in the user directory, nothing set from it");
            return;
        }
    };
    let text = String::from_utf8_lossy(&text);
    let (control, settings) = Control::parse(&text);
    COMPARISON.lock().off = control.comparison_off;
    *CONTROL.lock() = control;
    for (name, value) in settings {
        log::info!(target: "Common", "Diagnostics: {CONTROL_FILE} sets {name} = {value}");
    }
}

/// A `debug.azahar.*` setting: from `diag.txt` if it is there, else the system property.
pub fn property(name: &str) -> Option<String> {
    let set = CONTROL.lock().properties.get(name).cloned();
    set.or_else(|| system_property(name))
}

/// `None` if it is not set, or empty.
#[cfg(target_os = "android")]
pub(super) fn system_property(name: &str) -> Option<String> {
    let name = std::ffi::CString::new(name).ok()?;
    let mut value = [0u8; libc::PROP_VALUE_MAX as usize];
    // SAFETY: the buffer has the size that the call asks for.
    let length = unsafe { libc::__system_property_get(name.as_ptr(), value.as_mut_ptr().cast()) };
    (length > 0).then(|| String::from_utf8_lossy(&value[..length as usize]).into_owned())
}
#[cfg(not(target_os = "android"))]
pub(super) fn system_property(_: &str) -> Option<String> {
    None
}

/// Seconds into a game at which a frame is dumped with its GPU times, rising.
pub fn frame_dump_times() -> Vec<u32> {
    CONTROL.lock().frame_dumps.clone().unwrap_or_default()
}

/// Whether frames are dumped when a game has been slow for a while. So unless `diag.txt` says when to dump.
pub fn automatic_frame_dumps() -> bool {
    ON_DEVICE && CONTROL.lock().frame_dumps.is_none()
}

/// The package of the app, which its folders are named by.
fn package_name() -> Option<String> {
    let command = std::fs::read("/proc/self/cmdline").ok()?;
    let name = String::from_utf8_lossy(command.split(|&byte| byte == 0).next()?).into_owned();
    (!name.is_empty()).then_some(name)
}

/// The folder of the app that plain file calls reach (`/sdcard/Android/data/<package>/files`), where a driver can
/// write. `None` where there is none.
pub fn files_dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        if !cfg!(target_os = "android") {
            return None;
        }
        let dir = PathBuf::from(format!("/sdcard/Android/data/{}/files", package_name()?));
        let _ = std::fs::create_dir_all(&dir);
        Some(dir)
    })
    .as_deref()
}

/// Reads the lines that are added to a file.
#[derive(Default)]
struct LogTail {
    offset: u64,
    pending: Vec<u8>,
}

impl LogTail {
    const MOST_AT_ONCE: u64 = 256 * 1024;

    /// The whole lines that came since the last call, without empty ones.
    fn read(&mut self, path: &Path) -> io::Result<Vec<String>> {
        let mut file = File::open(path)?;
        if file.metadata()?.len() < self.offset {
            // Started anew.
            *self = Self::default();
        }
        file.seek(SeekFrom::Start(self.offset))?;
        self.offset += file.take(Self::MOST_AT_ONCE).read_to_end(&mut self.pending)? as u64;
        let Some(end) = self.pending.iter().rposition(|&byte| byte == b'\n') else { return Ok(Vec::new()) };
        let rest = self.pending.split_off(end + 1);
        let whole = std::mem::replace(&mut self.pending, rest);
        let lines = whole.split(|&byte| byte == b'\n').filter(|line| !line.is_empty());
        Ok(lines.map(|line| String::from_utf8_lossy(line).into_owned()).collect())
    }
}

/// Puts what the driver writes to its log into ours as it comes. The file a user shares then has both, in the order
/// things happened.
fn relay_driver_log(path: PathBuf) {
    let relay = move || {
        let mut tail = LogTail::default();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            for line in tail.read(&path).unwrap_or_default() {
                log::info!(target: "Render.Vulkan", "Driver: {line}");
            }
        }
    };
    let _ = std::thread::Builder::new().name("DriverLogRelay".into()).spawn(relay);
}

/// A page shared with the driver, which our Turnip reads at every render pass. Its first word asks for all passes
/// directly (1), all in tiles (2), or as the driver sees fit (0).
static CONTROL_PAGE: OnceLock<memmap2::MmapMut> = OnceLock::new();

fn ask_driver(word: i32) {
    if let Some(page) = CONTROL_PAGE.get() {
        // SAFETY: the page is aligned, larger than a word, stays mapped, and is only accessed here and by the driver,
        // which reads the word at once.
        unsafe { &*page.as_ptr().cast::<AtomicI32>() }.store(word, Relaxed);
    }
}

/// Makes the page, in the data folder of the app: shared storage would be in between otherwise, and the driver looks
/// at it at every render pass. Without it the comparison leaves the driver alone.
fn make_control_page() -> Option<PathBuf> {
    let dir = PathBuf::from(format!("/data/data/{}/files", package_name()?));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("tu_control");
    let map = || {
        let file = File::options().read(true).write(true).create(true).truncate(false).open(&path)?;
        file.set_len(4096)?;
        // SAFETY: a file of our own, which only the driver maps besides. It is never made shorter.
        unsafe { memmap2::MmapMut::map_mut(&file) }
    };
    match map() {
        Ok(page) => {
            let _ = CONTROL_PAGE.set(page);
            ask_driver(0);
            Some(path)
        }
        Err(error) => {
            let path = path.display();
            log::info!(target: "Common", "Diagnostics: no control page for the driver ({path}: {error})");
            None
        }
    }
}

/// Tells the driver where to write its log, turns on the diagnostic log of our Turnip, and adds what `diag.txt` has
/// for it.
///
/// # Safety
/// No other thread may read or write the environment meanwhile: call it before the driver is loaded.
pub unsafe fn prepare_driver_environment() {
    if !ON_DEVICE {
        return;
    }
    let set = |name: &str, value: &std::ffi::OsStr, replace: bool| {
        if replace || std::env::var_os(name).is_none() {
            // SAFETY: the caller keeps other threads away from the environment. The relay does not use it.
            unsafe { std::env::set_var(name, value) }
        }
    };
    if let Some(files) = files_dir() {
        // Mesa's own switch. Another driver does not look at it.
        let log = files.join(DRIVER_LOG);
        set("MESA_LOG_FILE", log.as_os_str(), false);
        static RELAY: std::sync::Once = std::sync::Once::new();
        RELAY.call_once(|| {
            // What the last run left is not of this run.
            let _ = std::fs::remove_file(&log);
            relay_driver_log(log);
        });
    }
    set("TU_AZAHAR_DIAG", "1".as_ref(), false);
    if CONTROL_PAGE.get().is_none()
        && let Some(path) = make_control_page()
    {
        set("TU_AZAHAR_CONTROL", path.as_os_str(), true);
    }

    let environment = CONTROL.lock().driver_environment.clone();
    let files = files_dir().unwrap_or(Path::new("")).to_string_lossy();
    for (name, value) in environment {
        let value = value.replacen("%FILES%", &files, 1);
        set(&name, value.as_ref(), true);
        log::info!(target: "Common", "Diagnostics: driver environment {name} = {value}");
    }
}

/// The turns of the comparison: as the build is, and with one of its newer rules off or the driver told to render
/// differently. One session with nothing set by hand then says what each rule is worth on that device in that scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    AsBuilt,
    AllDirect,
    AllTiled,
    HalfOutput,
    NoUpscaling,
    ScreensBlended,
    OldDepthPath,
    VertexDataCopied,
    ClockAtConsole,
}

impl Phase {
    const ALL: [(Self, &str); 9] = [
        (Self::AsBuilt, "as built"),
        (Self::AllDirect, "the driver renders every pass directly"),
        (Self::AllTiled, "the driver renders every pass in tiles"),
        (Self::HalfOutput, "half of the output resolution"),
        (Self::NoUpscaling, "the screens not upscaled but filtered"),
        // Switches nothing in the C++ either: a second stretch as built.
        (Self::ScreensBlended, "the screens drawn with blending and a full clear"),
        (Self::OldDepthPath, "the depth buffer loaded as before"),
        (Self::VertexDataCopied, "vertex data copied for every draw"),
        (Self::ClockAtConsole, "the processor clock not below the console's"),
    ];

    fn next(self) -> Self {
        Self::ALL[(self as usize + 1) % Self::ALL.len()].0
    }
}

const AS_BUILT_TIME: Duration = Duration::from_secs(30);
const OTHER_PHASE_TIME: Duration = Duration::from_secs(15);
/// 120 VBlanks take 2.0 s at full speed. Five such stretches in a row below 95% of it make a game slow.
const SPEED_WINDOW_VBLANKS: u32 = 120;
const SLOW_WINDOW: Duration = Duration::from_millis(2105);
const SLOW_WINDOWS: u32 = 5;

struct Comparison {
    off: bool,
    phase: Phase,
    /// Start of the phase and of the stretch. `None` until the first VBlank of a game.
    since: Option<(Instant, Instant)>,
    window_vblanks: u32,
    slow_windows: u32,
}

static COMPARISON: Mutex<Comparison> = Mutex::new(Comparison::new());
static COMPARISON_BITS: AtomicU32 = AtomicU32::new(0);
static HALF_OUTPUT: AtomicBool = AtomicBool::new(false);
static NO_UPSCALING: AtomicBool = AtomicBool::new(false);

impl Comparison {
    const fn new() -> Self {
        Self { off: false, phase: Phase::AsBuilt, since: None, window_vblanks: 0, slow_windows: 0 }
    }

    /// Returns the phase if a new one begins.
    fn vblank(&mut self, now: Instant) -> Option<Phase> {
        if self.off {
            return None;
        }
        let (phase_start, window_start) = self.since.get_or_insert((now, now));
        self.window_vblanks += 1;
        if self.window_vblanks == SPEED_WINDOW_VBLANKS {
            self.slow_windows = if now - *window_start > SLOW_WINDOW { self.slow_windows + 1 } else { 0 };
            self.window_vblanks = 0;
            *window_start = now;
        }
        let in_phase = now - *phase_start;
        let over = match self.phase {
            // A game at its speed stays as built: nothing is learnt from slowing it, and nobody is bothered.
            Phase::AsBuilt => in_phase >= AS_BUILT_TIME && self.slow_windows >= SLOW_WINDOWS,
            _ => in_phase >= OTHER_PHASE_TIME,
        };
        if !over {
            return None;
        }
        self.phase = self.phase.next();
        *phase_start = now;
        if self.phase == Phase::AsBuilt {
            // A game has to be slow anew for the next round.
            self.slow_windows = 0;
        }
        Some(self.phase)
    }

    fn game_start(&mut self) -> Option<Phase> {
        let changed = self.phase != Phase::AsBuilt;
        *self = Self { off: self.off, ..Self::new() };
        changed.then_some(Phase::AsBuilt)
    }
}

fn enter_phase(phase: Phase) {
    let bits = match phase {
        Phase::OldDepthPath => Experiment::LoadOverwrittenDepth.place().1,
        Phase::ClockAtConsole => Experiment::ConsoleClockFloor.place().1,
        Phase::VertexDataCopied => Experiment::CopiedVertexData.place().1,
        _ => 0,
    };
    COMPARISON_BITS.store(bits, Relaxed);
    HALF_OUTPUT.store(phase == Phase::HalfOutput, Relaxed);
    NO_UPSCALING.store(phase == Phase::NoUpscaling, Relaxed);
    ask_driver(match phase {
        Phase::AllDirect => 1,
        Phase::AllTiled => 2,
        _ => 0,
    });
    log::info!(target: "Common", "Diagnostics: comparison: {} from here", Phase::ALL[phase as usize].1);
}

/// At every emulated VBlank. Runs the build's own comparison: a game below its speed runs as built (30 s) and then, for
/// 15 s each, in the other phases. Each turn is said in the log, so the summaries beside it show what each is worth.
/// `comparison=off` in `diag.txt` turns it off.
pub fn on_vblank() {
    if ON_DEVICE {
        let entered = COMPARISON.lock().vblank(Instant::now());
        entered.into_iter().for_each(enter_phase);
    }
}

/// A game starts: the comparison begins again as built.
pub fn on_game_start() {
    if ON_DEVICE {
        let entered = COMPARISON.lock().game_start();
        entered.into_iter().for_each(enter_phase);
    }
}

/// The bits of `debug.azahar.experiment3` that the comparison turns on for now.
pub(super) fn comparison_bits() -> u32 {
    COMPARISON_BITS.load(Relaxed)
}
/// Whether half of the output resolution is drawn for now.
pub fn compares_half_output() -> bool {
    HALF_OUTPUT.load(Relaxed)
}
/// Whether the screens are not upscaled for now.
pub fn compares_without_upscaling() -> bool {
    NO_UPSCALING.load(Relaxed)
}

/// The figures of the kernel, below `/`. Another root is for tests.
struct Kernel<'a> {
    root: &'a str,
}

/// Cores in a row that share their highest clock.
#[derive(Debug, PartialEq, Eq)]
struct Cluster {
    first: usize,
    last: usize,
    max_khz: i64,
}

impl Kernel<'_> {
    /// The first line of a small file. Empty if it cannot be read.
    fn line(&self, path: &str) -> String {
        let text = std::fs::read(Path::new(self.root).join(path)).unwrap_or_default();
        String::from_utf8_lossy(&text).lines().next().unwrap_or_default().trim().to_owned()
    }
    fn number(&self, path: &str) -> i64 {
        leading_number(&self.line(path), 10)
    }
    fn cpufreq(&self, cpu: usize, name: &str) -> String {
        self.line(&format!("sys/devices/system/cpu/cpu{cpu}/cpufreq/{name}"))
    }
    fn kgsl(&self, name: &str) -> String {
        self.line(&format!("sys/class/kgsl/kgsl-3d0/{name}"))
    }
    fn mhz(khz: &str) -> i64 {
        leading_number(khz, 10) / 1000
    }

    fn clusters(&self, cores: usize) -> Vec<Cluster> {
        let mut clusters: Vec<Cluster> = Vec::new();
        for cpu in 0..cores {
            let max_khz = leading_number(&self.cpufreq(cpu, "cpuinfo_max_freq"), 10);
            match clusters.last_mut() {
                Some(cluster) if cluster.max_khz == max_khz => cluster.last = cpu,
                _ => clusters.push(Cluster { first: cpu, last: cpu, max_khz }),
            }
        }
        clusters
    }

    fn processor(&self, clusters: &[Cluster]) -> String {
        let info = std::fs::read(Path::new(self.root).join("proc/cpuinfo")).unwrap_or_default();
        let info = String::from_utf8_lossy(&info);
        // One for each core.
        let parts: Vec<_> = info
            .lines()
            .filter(|line| line.starts_with("CPU part"))
            .map(|line| line.split_once(':').map_or("", |(_, part)| part.trim()))
            .collect();
        let describe = |cluster: &Cluster| {
            let &Cluster { first, last, max_khz } = cluster;
            format!(
                "cores {first}-{last} (part {}) {}-{} MHz, governor {}",
                parts.get(first).unwrap_or(&"?"),
                Self::mhz(&self.cpufreq(first, "cpuinfo_min_freq")),
                max_khz / 1000,
                self.cpufreq(first, "scaling_governor")
            )
        };
        clusters.iter().map(describe).collect::<Vec<_>>().join("; ")
    }

    fn memory_mb(&self, key: &str) -> i64 {
        let info = std::fs::read_to_string(Path::new(self.root).join("proc/meminfo")).unwrap_or_default();
        let line = info.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix(':'));
        line.map_or(0, |kb| leading_number(kb, 10) / 1024)
    }

    fn gpu(&self) -> String {
        let model = self.kgsl("gpu_model");
        if model.is_empty() {
            return "GPU: the kernel's figures (/sys/class/kgsl/kgsl-3d0/) are not readable by the app".into();
        }
        format!(
            "GPU as the kernel has it: {model}, clock at most {} MHz (steps {}), governor {}, load readable: {}",
            leading_number(&self.kgsl("max_gpuclk"), 10) / 1_000_000,
            self.kgsl("gpu_available_frequencies"),
            self.kgsl("devfreq/governor"),
            if self.kgsl("gpubusy").is_empty() { "no" } else { "yes" }
        )
    }

    fn system_line(&self, clusters: &[Cluster], thermal: i32) -> String {
        let mut parts: Vec<_> = clusters
            .iter()
            .map(|cluster| {
                let now = Self::mhz(&self.cpufreq(cluster.first, "scaling_cur_freq"));
                format!("cores {}-{} at {now} of {} MHz", cluster.first, cluster.last, cluster.max_khz / 1000)
            })
            .collect();
        parts.push(format!("thermal state {thermal}"));
        // "busy total", in microseconds since the governor last looked.
        let busy = self.kgsl("gpubusy");
        if !busy.is_empty() {
            let mut figures = busy.split_whitespace().map(|figure| leading_number(figure, 10));
            let (on, all) = (figures.next().unwrap_or(0), figures.next().unwrap_or(0));
            let percent = if all > 0 { on * 100 / all } else { 0 };
            let clock = self.number("sys/class/kgsl/kgsl-3d0/gpuclk") / 1_000_000;
            parts.push(format!("gpu {percent}% busy at {clock} MHz"));
            let temperature = self.kgsl("temp");
            if !temperature.is_empty() {
                parts.push(format!("{:.0} C", leading_number(&temperature, 10) as f64 / 1000.0));
            }
        }
        format!("system: {}", parts.join(", "))
    }
}

const DEVICE: Kernel = Kernel { root: "/" };

fn device_clusters() -> &'static [Cluster] {
    static CLUSTERS: OnceLock<Vec<Cluster>> = OnceLock::new();
    CLUSTERS.get_or_init(|| DEVICE.clusters(configured_cores()))
}

/// Also those that are switched off or not for this thread.
fn configured_cores() -> usize {
    #[cfg(unix)]
    // SAFETY: only reads a figure.
    return unsafe { libc::sysconf(libc::_SC_NPROCESSORS_CONF) }.max(0) as usize;
    #[cfg(not(unix))]
    0
}

/// The thermal state as the system grades it, 0 (none) to 6 (shutdown), or -1 before Android 11.
#[cfg(target_os = "android")]
fn thermal_status() -> i32 {
    use std::ffi::c_void;
    type Status = unsafe extern "C" fn(*mut c_void) -> i32;
    struct Thermal {
        manager: *mut c_void,
        status: Status,
    }
    // SAFETY: the manager may be used from any thread, and is never released.
    unsafe impl Send for Thermal {}
    unsafe impl Sync for Thermal {}

    static THERMAL: OnceLock<Option<Thermal>> = OnceLock::new();
    // By name, as the app also runs on systems that do not have the functions.
    // SAFETY: the signatures are those of `android/thermal.h`, and the library is never unloaded.
    let thermal = THERMAL.get_or_init(|| unsafe {
        let library = Box::leak(Box::new(libloading::Library::new("libandroid.so").ok()?));
        let acquire = library.get::<unsafe extern "C" fn() -> *mut c_void>(b"AThermal_acquireManager\0").ok()?;
        let status = *library.get::<Status>(b"AThermal_getCurrentThermalStatus\0").ok()?;
        let manager = acquire();
        (!manager.is_null()).then_some(Thermal { manager, status })
    });
    // SAFETY: as above.
    thermal.as_ref().map_or(-1, |thermal| unsafe { (thermal.status)(thermal.manager) })
}
#[cfg(not(target_os = "android"))]
fn thermal_status() -> i32 {
    -1
}

/// Describes the device in the log: model, processor, memory, and what the kernel says of the GPU.
pub fn log_device_report() {
    if !ON_DEVICE {
        return;
    }
    let p = |name| system_property(name).unwrap_or_default();
    log::info!(
        target: "Common",
        "Device: {} {} ({}), system on a chip {} {} (platform {}, hardware {}), Android {} (API {}), build {}",
        p("ro.product.manufacturer"),
        p("ro.product.model"),
        p("ro.product.device"),
        p("ro.soc.manufacturer"),
        p("ro.soc.model"),
        p("ro.board.platform"),
        p("ro.hardware"),
        p("ro.build.version.release"),
        p("ro.build.version.sdk"),
        p("ro.build.display.id")
    );
    log::info!(
        target: "Common",
        "Processor: {}; memory {} MB, {} MB of it available",
        DEVICE.processor(device_clusters()),
        DEVICE.memory_mb("MemTotal"),
        DEVICE.memory_mb("MemAvailable")
    );
    log::info!(target: "Common", "{}", DEVICE.gpu());
    log::info!(target: "Common", "Thermal state now: {} (0 none to 6 shutdown, -1 not known)", thermal_status());
}

/// The state of the system now, for the log: the clock of each group of cores, the thermal state, and load and clock of
/// the GPU where the app may read them. Empty where nothing is known.
pub fn system_line() -> String {
    if cfg!(target_os = "android") { DEVICE.system_line(device_clusters(), thermal_status()) } else { String::new() }
}

/// Copies what the driver and the emulator wrote into [`files_dir`] to the log folder.
pub fn collect_files(log_dir: &Path) {
    if PROFILING && let Some(files) = files_dir() {
        collect(files, log_dir);
    }
}

fn collect(files: &Path, log_dir: &Path) {
    let _ = std::fs::create_dir_all(log_dir);
    for entry in std::fs::read_dir(files).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name != DRIVER_LOG && !name.starts_with("gpu_trace") && !name.starts_with("frame-dump-") {
            continue;
        }
        // Not `fs::copy`: it also copies the permissions, which shared storage may refuse.
        let copy = || io::copy(&mut File::open(entry.path())?, &mut File::create(log_dir.join(&*name))?);
        match copy() {
            Ok(size) => {
                log::info!(target: "Common", "Diagnostics: {name} copied to the log folder, {} KB", size / 1024)
            }
            Err(error) => log::info!(target: "Common", "Diagnostics: {name} not copied to the log folder: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::TempDir;
    use super::super::trace_markers;
    use super::*;

    #[test]
    fn numbers_as_c_reads_them() {
        for (text, base, number) in [
            ("16", 0, 16),
            (" 0x1F,", 0, 31),
            ("0X10", 0, 16),
            ("017", 0, 15),
            ("08", 0, 0),
            ("0", 0, 0),
            ("0x", 0, 0),
            ("2147483648", 0, 1 << 31),
            ("-1", 0, -1),
            ("+7 8", 10, 7),
            ("0x10", 10, 0),
            ("017", 10, 17),
            ("", 0, 0),
            ("abc", 10, 0),
            ("99999999999999999999", 10, i64::MAX),
        ] {
            assert_eq!(leading_number(text, base), number, "{text:?}");
        }
    }

    #[test]
    fn control_file_lines() {
        let (control, settings) = Control::parse(
            "# all of it a comment = 1\r\n\
             debug.azahar.experiment3 = 16 # held\r\n\
             TU_DEBUG=perf\n\
             \tMESA_GPU_TRACEFILE=%FILES%/a=b\n\
             dump_frames_at= 90, ,30,5s\n\
             comparison=off\n\
             no value\n\
             = nameless\n\
             debug.azahar.empty=\n\
             TU_DEBUG=again",
        );
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(control.properties, [pair("debug.azahar.experiment3", "16"), pair("debug.azahar.empty", "")].into());
        assert_eq!(
            control.driver_environment,
            [pair("TU_DEBUG", "perf"), pair("MESA_GPU_TRACEFILE", "%FILES%/a=b"), pair("TU_DEBUG", "again")]
        );
        assert_eq!(control.frame_dumps, Some(vec![5, 30, 90]));
        assert!(control.comparison_off);
        assert_eq!(settings.len(), 7);

        assert_eq!(Control::parse("dump_frames_at=").0.frame_dumps, Some(vec![]), "never");
        assert_eq!(Control::parse("comparison=on").0, Control::default());
    }

    /// The only test that changes the settings of the process.
    #[test]
    fn control_file_reaches_the_switches() {
        let dir = TempDir::new("control");
        load_control_file(&dir.0);
        assert_eq!(property("debug.azahar.experiment5"), None);
        std::fs::write(
            dir.0.join(CONTROL_FILE),
            "debug.azahar.experiment4=0x1F00\ndebug.azahar.experiment5=4194304\n\
             debug.azahar.vblank_mult=9\ndebug.azahar.present_all=1\ndebug.azahar.stall=150/180\ndump_frames_at=7",
        )
        .unwrap();
        load_control_file(&dir.0);
        trace_markers::refresh_settings();
        assert_eq!(property("debug.azahar.experiment5").as_deref(), Some("4194304"));
        assert!(Experiment::StandInShaders.on() && super::super::experiment("StandInShaders"));
        assert!(!Experiment::StandInForAll.on());
        assert_eq!(Experiment::TranslationWithout.bits() / 256, 31);
        assert_eq!(trace_markers::refresh_multiplier(), 4);
        assert!(trace_markers::present_every_image());
        assert_eq!(trace_markers::stall(), trace_markers::InjectedStall { milliseconds: 150, every: 180 });
        assert_eq!(frame_dump_times(), [7]);

        std::fs::write(dir.0.join(CONTROL_FILE), "comparison=off").unwrap();
        load_control_file(&dir.0);
        trace_markers::end_frame(); // The first frame reads the switches again.
        assert!(!Experiment::StandInShaders.on());
        assert_eq!(trace_markers::refresh_multiplier(), 1);
        assert!(COMPARISON.lock().off);
        *COMPARISON.lock() = Comparison::new();
    }

    /// Runs `seconds` of VBlanks at `rate`, and returns the phases entered with their times.
    fn run(comparison: &mut Comparison, start: Instant, from: f64, seconds: f64, rate: f64) -> Vec<(u32, Phase)> {
        let vblanks = (seconds * rate) as u32;
        (0..vblanks)
            .filter_map(|i| {
                let at = from + i as f64 / rate;
                comparison.vblank(start + Duration::from_secs_f64(at)).map(|phase| (at.round() as u32, phase))
            })
            .collect()
    }

    #[test]
    fn a_slow_game_is_compared_in_turns() {
        let start = Instant::now();
        let mut comparison = Comparison::new();
        let entered = run(&mut comparison, start, 0.0, 185.0, 40.0);
        let times: Vec<_> = entered.iter().map(|(at, _)| *at).collect();
        assert_eq!(times, [30, 45, 60, 75, 90, 105, 120, 135, 150, 180]);
        let phases: Vec<_> = entered.iter().map(|(_, phase)| *phase as usize).collect();
        assert_eq!(phases, [1, 2, 3, 4, 5, 6, 7, 8, 0, 1]);
        assert_eq!(comparison.game_start(), Some(Phase::AsBuilt));
        assert_eq!(comparison.game_start(), None);
    }

    #[test]
    fn a_game_at_its_speed_stays_as_built() {
        let start = Instant::now();
        let mut comparison = Comparison::new();
        assert_eq!(run(&mut comparison, start, 0.0, 300.0, 59.83), []);
        // Slow from here: it needs five slow stretches (15 s at 40 Hz), and has been as built for long.
        let entered = run(&mut comparison, start, 300.0, 20.0, 40.0);
        assert_eq!(entered.len(), 1);
        assert!((312..=316).contains(&entered[0].0), "{entered:?}");

        let mut off = Comparison { off: true, ..Comparison::new() };
        assert_eq!(run(&mut off, start, 0.0, 60.0, 30.0), []);
    }

    #[test]
    fn phases_are_in_the_order_of_their_table() {
        for (index, (phase, _)) in Phase::ALL.iter().enumerate() {
            assert_eq!(*phase as usize, index);
        }
    }

    #[test]
    fn driver_log_is_read_as_it_grows() {
        let dir = TempDir::new("tail");
        let path = dir.0.join(DRIVER_LOG);
        let mut tail = LogTail::default();
        assert!(tail.read(&path).is_err());
        std::fs::write(&path, "one\n\ntwo\nthr").unwrap();
        assert_eq!(tail.read(&path).unwrap(), ["one", "two"]);
        assert_eq!(tail.read(&path).unwrap(), [""; 0]);
        std::fs::write(&path, "one\n\ntwo\nthree\n").unwrap();
        assert_eq!(tail.read(&path).unwrap(), ["three"]);
        std::fs::write(&path, "new\n").unwrap();
        assert_eq!(tail.read(&path).unwrap(), ["new"], "a shorter file was started anew");

        // More than one read takes.
        let line = "x".repeat(99) + "\n";
        std::fs::write(&path, line.repeat(3000)).unwrap();
        let mut tail = LogTail::default();
        let first = tail.read(&path).unwrap();
        let second = tail.read(&path).unwrap();
        assert_eq!((first.len(), second.len()), (2621, 379));
        assert!(first.iter().chain(&second).all(|line| line.len() == 99));
    }

    #[test]
    fn device_figures() {
        let dir = TempDir::new("sysfs");
        let put = |path: &str, text: &str| {
            let path = dir.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        for (cpu, max) in [(0, 1804800), (1, 1804800), (2, 2841600)] {
            let base = format!("sys/devices/system/cpu/cpu{cpu}/cpufreq");
            put(&format!("{base}/cpuinfo_max_freq"), &format!("{max}\n"));
            put(&format!("{base}/cpuinfo_min_freq"), "300000\n");
            put(&format!("{base}/scaling_cur_freq"), "1075200\n");
            put(&format!("{base}/scaling_governor"), "walt\n");
        }
        put("proc/cpuinfo", "processor\t: 0\nCPU part\t: 0xd05\nCPU part\t: 0xd05\nCPU part\t: 0xd0d\n");
        put("proc/meminfo", "MemTotal:        7654321 kB\nMemAvailable:    2048000 kB\n");
        let kernel = Kernel { root: dir.0.to_str().unwrap() };
        let clusters = kernel.clusters(3);
        assert_eq!(
            kernel.processor(&clusters),
            "cores 0-1 (part 0xd05) 300-1804 MHz, governor walt; cores 2-2 (part 0xd0d) 300-2841 MHz, governor walt"
        );
        assert_eq!((kernel.memory_mb("MemTotal"), kernel.memory_mb("MemAvailable")), (7474, 2000));
        let cores = "system: cores 0-1 at 1075 of 1804 MHz, cores 2-2 at 1075 of 2841 MHz, thermal state 2";
        assert_eq!(kernel.system_line(&clusters, 2), cores);
        assert!(kernel.gpu().contains("not readable"));

        put("sys/class/kgsl/kgsl-3d0/gpubusy", " 250000 1000000\n");
        put("sys/class/kgsl/kgsl-3d0/gpuclk", "587000000\n");
        put("sys/class/kgsl/kgsl-3d0/gpu_model", "Adreno650v2\n");
        put("sys/class/kgsl/kgsl-3d0/max_gpuclk", "670000000\n");
        assert_eq!(kernel.system_line(&clusters, 2), format!("{cores}, gpu 25% busy at 587 MHz"));
        put("sys/class/kgsl/kgsl-3d0/temp", "61300\n");
        assert_eq!(kernel.system_line(&[], -1), "system: thermal state -1, gpu 25% busy at 587 MHz, 61 C");
        assert!(kernel.gpu().starts_with("GPU as the kernel has it: Adreno650v2, clock at most 670 MHz"));
        assert!(kernel.gpu().ends_with("load readable: yes"));
    }

    #[test]
    fn written_files_are_collected() {
        let dir = TempDir::new("collect");
        let (files, logs) = (dir.0.join("files"), dir.0.join("log"));
        std::fs::create_dir(&files).unwrap();
        for name in ["driver_log.txt", "gpu_trace.txt", "frame-dump-gpu-at-30s.txt", "save.bin", "old_driver_log.txt"] {
            std::fs::write(files.join(name), name).unwrap();
        }
        collect(&files, &logs);
        let mut found: Vec<_> = std::fs::read_dir(&logs).unwrap().map(|e| e.unwrap().file_name()).collect();
        found.sort();
        assert_eq!(found, ["driver_log.txt", "frame-dump-gpu-at-30s.txt", "gpu_trace.txt"]);
        assert_eq!(std::fs::read(logs.join("gpu_trace.txt")).unwrap(), b"gpu_trace.txt");
    }
}
