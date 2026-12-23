// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-logging-diagnostics`: Logging, debug checks, trace markers and the device diagnostics.
//!
//! Code logs through the `log` crate with the target as the class: `log::warn!(target: "Service.FS", ...)`.
//! This unit is the backend behind it, plus trace markers and debug toggles. [`filter::CLASSES`] lists the classes.
//!
//! A line goes from the thread that logs into a queue, from there to the debugger, the console, logcat and the log
//! file, and the file has a second thread. The log is written where the user can get at it: shared storage, which can
//! hold a write up for seconds on end (a Retroid Pocket 5 let a burst of lines through at 12 KiB a second for 20 s).
//! With one thread, the storage would also keep the lines from logcat, and once the queue was full every thread that
//! logs would wait with it, the emulation's among them.

pub mod checked;
pub mod diagnostics;
pub mod experiments;
pub mod filter;
pub mod trace_markers;

pub use experiments::Experiment;
pub use trace_markers::{TraceSection, trace, trace_counter};

use filter::{Filter, Level};
use parking_lot::{Condvar, Mutex, RwLock};
use regex::Regex;
use std::collections::VecDeque;
use std::fmt::Arguments;
use std::fs::File;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A build for measuring on devices of users (the feature `profiling`): with trace markers, test switches, `diag.txt`
/// and the whole log.
pub const PROFILING: bool = cfg!(any(feature = "profiling", test));

pub struct LogConfig {
    pub file: Option<PathBuf>,
    /// `*:Info Service.FS:Debug`, as in the C++ settings.
    pub filter: String,
    /// Only lines that match are kept. The whole line counts, with its time and class.
    pub regex: String,
    /// Write each line at once, for crashes.
    pub instant: bool,
}

/// Lines that may wait for the thread of the log.
const QUEUE_LINES: usize = 4096;
/// How long a thread that logs waits for a place in a full queue. A burst gets through in that time; if not, something
/// holds the log up, and lines are left out rather than the game stopped.
const QUEUE_WAIT: Duration = Duration::from_millis(250);
/// What is still written at the end, so that a system that logs without end can be stopped.
const LINES_AFTER_STOP: usize = 100;
/// How long [`flush`] waits for the queue.
const QUEUE_FLUSH_WAIT: Duration = Duration::from_millis(1500);
/// How long a flush or the end waits for the storage.
const FILE_WAIT: Duration = Duration::from_millis(2500);
/// What may wait to be written to the file.
const MOST_PENDING: usize = 32 << 20;
/// The file ends here, in case something logs without end.
const FILE_LIMIT: u64 = 100 << 20;

#[derive(Default)]
struct QueueState {
    lines: VecDeque<(Level, String)>,
    pushed: u64,
    /// Taken out and written.
    written: u64,
    /// Lines left out since the last time that was logged.
    dropped: u64,
    /// The queue was full for longer than [`QUEUE_WAIT`]. Nobody waits again until it is half empty.
    held_up: bool,
    stop: bool,
}

impl QueueState {
    /// Says what is missing, in its place among the lines.
    fn report_dropped(&mut self) {
        if self.dropped != 0 {
            let line = format!("[the log: {} lines were not kept while it was held up]", self.dropped);
            self.lines.push_back((Level::Warning, line));
            self.pushed += 1;
            self.dropped = 0;
        }
    }
}

#[derive(Default)]
struct Queue {
    state: Mutex<QueueState>,
    wake: Condvar,
    room: Condvar,
    progress: Condvar,
}

impl Queue {
    fn push(&self, level: Level, line: String) {
        let mut state = self.state.lock();
        if state.lines.len() >= QUEUE_LINES && !state.held_up {
            let full = |state: &mut QueueState| state.lines.len() >= QUEUE_LINES && !state.stop;
            state.held_up = self.room.wait_while_for(&mut state, full, QUEUE_WAIT).timed_out();
        }
        if state.stop {
            return;
        }
        if state.lines.len() >= QUEUE_LINES {
            state.dropped += 1;
            return;
        }
        state.report_dropped();
        state.lines.push_back((level, line));
        state.pushed += 1;
        self.wake.notify_one();
    }

    /// The thread of the log.
    fn run(&self, write: impl Fn(Level, &str), lines_after_stop: impl Fn() -> usize) {
        let mut state = self.state.lock();
        let mut left = usize::MAX;
        loop {
            if state.lines.is_empty() {
                state.report_dropped();
            }
            self.wake.wait_while(&mut state, |state| state.lines.is_empty() && !state.stop);
            if state.stop {
                left = left.min(lines_after_stop());
            }
            if left == 0 {
                break;
            }
            let Some((level, line)) = state.lines.pop_front() else { break };
            left -= 1;
            state.held_up &= state.lines.len() > QUEUE_LINES / 2;
            self.room.notify_one();
            parking_lot::MutexGuard::unlocked(&mut state, || write(level, &line));
            state.written += 1;
            self.progress.notify_all();
        }
        state.lines.clear();
    }

    fn flush(&self) {
        let mut state = self.state.lock();
        let target = state.pushed;
        self.progress.wait_while_for(&mut state, |state| state.written < target && !state.stop, QUEUE_FLUSH_WAIT);
    }

    /// Nothing is taken after this.
    fn stop(&self) {
        self.state.lock().stop = true;
        self.wake.notify_all();
        self.room.notify_all();
    }
}

#[derive(Default)]
struct FileState {
    pending: String,
    /// Lines left out because too much was waiting.
    dropped: u64,
    /// Bytes handed over, with those left out.
    taken: u64,
    /// Bytes put into `pending` so far, and how many of them are in the file.
    accepted: u64,
    written: u64,
    stop: bool,
    stopped: bool,
}

#[derive(Default)]
struct FileQueue {
    state: Mutex<FileState>,
    wake: Condvar,
    progress: Condvar,
}

impl FileQueue {
    fn push(&self, line: &str) {
        let mut state = self.state.lock();
        // The line that passes the limit is still written.
        if state.stop || state.taken > FILE_LIMIT {
            return;
        }
        let size = line.len() + 1;
        state.taken += size as u64;
        if state.pending.len() + size > MOST_PENDING {
            state.dropped += 1;
        } else {
            state.pending.push_str(line);
            state.pending.push('\n');
            state.accepted += size as u64;
            self.wake.notify_one();
        }
    }

    /// The thread of the file. What came while the storage was busy goes out in one write. There is no buffer behind
    /// that, so nothing written is lost if the process dies.
    fn run(&self, mut file: impl Write) {
        let mut last_report: Option<Instant> = None;
        let mut state = self.state.lock();
        loop {
            self.wake.wait_while(&mut state, |state| state.pending.is_empty() && !state.stop);
            let stopping = state.stop;
            let mut chunk = std::mem::take(&mut state.pending);
            let through = state.accepted;
            let dropped = std::mem::take(&mut state.dropped);
            let took = parking_lot::MutexGuard::unlocked(&mut state, || {
                let before = Instant::now();
                if dropped != 0 {
                    let line =
                        format!("[the log: {dropped} lines were not kept while the storage held its writes up]\n");
                    chunk.push_str(&line);
                }
                if Experiment::SlowLogStorage.on() {
                    std::thread::sleep(Duration::from_millis((chunk.len() as u64 / 12).min(20_000)));
                }
                // Nobody can be told if this fails, for example on a full disk.
                let _ = file.write_all(chunk.as_bytes());
                before.elapsed()
            });
            state.written = through;
            self.progress.notify_all();
            if stopping {
                break;
            }
            let recently = last_report.is_some_and(|at| at.elapsed() < Duration::from_secs(30));
            if took >= Duration::from_millis(500) && !recently {
                last_report = Some(Instant::now());
                let waiting = state.pending.len() / 1024;
                // The line comes back here through the queue.
                parking_lot::MutexGuard::unlocked(&mut state, || {
                    log::warn!(
                        target: "Log",
                        "The storage took {} ms to write {} KiB of the log; {waiting} KiB more waited meanwhile",
                        took.as_millis(),
                        chunk.len() / 1024
                    )
                });
            }
        }
        state.stopped = true;
        self.progress.notify_all();
    }

    /// Until what was handed over so far is in the file, but no longer than a caller can stand still.
    fn flush(&self) {
        let mut state = self.state.lock();
        let target = state.accepted;
        self.progress.wait_while_for(&mut state, |state| state.written < target && !state.stopped, FILE_WAIT);
    }

    /// If the storage holds the writer for too long, it finishes by itself, or with the process.
    fn stop(&self) {
        let mut state = self.state.lock();
        state.stop = true;
        self.wake.notify_one();
        self.progress.wait_while_for(&mut state, |state| !state.stopped, FILE_WAIT);
    }
}

/// Starts the file anew. The one of the last run becomes `*.old.txt`.
fn create_log_file(path: &Path) -> io::Result<File> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if name.contains(".txt") {
        // Neither has to be there. `rename` replaces the older one.
        let _ = std::fs::rename(path, path.with_file_name(name.replace(".txt", ".old.txt")));
    }
    File::create(path)
}

/// Where the lines go.
#[derive(Default)]
struct Outputs {
    console: AtomicBool,
    file: Option<Arc<FileQueue>>,
}

impl Outputs {
    fn write(&self, level: Level, line: &str) {
        write_to_system_log(level, line);
        if self.console.load(Relaxed) {
            write_to_console(level, line);
        }
        if let Some(file) = &self.file {
            file.push(line);
        }
    }
    fn flush(&self) {
        if let Some(file) = &self.file {
            file.flush();
        }
    }
}

fn write_to_console(level: Level, line: &str) {
    let mut out = io::stderr().lock();
    let color = match level {
        Level::Trace => "1;30",    // Grey
        Level::Debug => "0;36",    // Cyan
        Level::Info => "0;37",     // Bright gray
        Level::Warning => "1;33",  // Bright yellow
        Level::Error => "1;31",    // Bright red
        Level::Critical => "1;35", // Bright magenta
    };
    let _ = if out.is_terminal() { writeln!(out, "\x1b[{color}m{line}\x1b[0m") } else { writeln!(out, "{line}") };
}

/// Logcat.
#[cfg(target_os = "android")]
fn write_to_system_log(level: Level, line: &str) {
    use std::ffi::{CString, c_char, c_int};
    use std::sync::LazyLock;
    type LogWrite = unsafe extern "C" fn(c_int, *const c_char, *const c_char) -> c_int;

    static WRITE: LazyLock<Option<LogWrite>> = LazyLock::new(|| {
        // SAFETY: a system library that is never unloaded, and the signature is that of `android/log.h`.
        unsafe {
            let library = Box::leak(Box::new(libloading::Library::new("liblog.so").ok()?));
            library.get::<LogWrite>(b"__android_log_write\0").ok().map(|write| *write)
        }
    });
    let priority = match level {
        Level::Trace => 2,
        Level::Debug => 3,
        Level::Info => 4,
        Level::Warning => 5,
        Level::Error => 6,
        Level::Critical => 7,
    };
    if let (Some(write), Ok(line)) = (*WRITE, CString::new(line)) {
        // SAFETY: both texts end with a zero.
        unsafe { write(priority, c"CalamansiNative".as_ptr(), line.as_ptr()) };
    }
}

/// The output window of a debugger.
#[cfg(windows)]
fn write_to_system_log(_: Level, line: &str) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OutputDebugStringW(text: *const u16);
    }
    let text: Vec<u16> = line.encode_utf16().chain([b'\n' as u16, 0]).collect();
    // SAFETY: the text ends with a zero.
    unsafe { OutputDebugStringW(text.as_ptr()) }
}

#[cfg(not(any(target_os = "android", windows)))]
fn write_to_system_log(_: Level, _: &str) {}

/// `C:\x\backend\cal3ds-hle\src\fs\user.rs` as `fs\user.rs`.
fn trim_source_path(path: &str) -> &str {
    let ends = ["src/", "src\\", "../", "..\\"].map(|part| path.rfind(part).map_or(0, |at| at + part.len()));
    &path[ends.into_iter().max().unwrap_or(0)..]
}

/// Where a line comes from. Rust does not know the name of the function, so the module stands in its place.
struct Source<'a> {
    class: &'a str,
    file: &'a str,
    module: &'a str,
    line: u32,
}

fn format_line(time: Duration, level: Level, source: &Source, message: Arguments) -> String {
    let Source { class, file, module, line } = source;
    let file = trim_source_path(file);
    let (seconds, micros, level) = (time.as_secs(), time.subsec_micros(), level.name());
    let mut text = format!("[{seconds:4}.{micros:06}] {class} <{level}> {file}:{module}:{line}: {message}");
    // A message can carry a zero byte (a fixed-size name of the guest, printed whole), which makes the file something
    // other than text to the programs it is shared with, and ends the line early in logcat.
    text.retain(|c| c != '\0');
    text
}

struct Rules {
    filter: Filter,
    regex: Option<Regex>,
}

struct Logger {
    start: Instant,
    rules: RwLock<Rules>,
    instant: AtomicBool,
    queue: Queue,
    outputs: Outputs,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Logger {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            rules: RwLock::new(Rules { filter: Filter::default(), regex: None }),
            instant: AtomicBool::new(false),
            queue: Queue::default(),
            outputs: Outputs::default(),
            thread: Mutex::new(None),
        }
    }

    /// Returns what is wrong with the filter and the regular expression.
    fn set_rules(&self, config: &LogConfig) -> Vec<String> {
        let mut filter = Filter::default();
        let mut errors = filter.parse(&config.filter);
        let regex = match Regex::new(&config.regex) {
            Ok(regex) => (!config.regex.is_empty()).then_some(regex),
            Err(error) => {
                errors.push(format!("The regular expression for the log is left out: {error}"));
                None
            }
        };
        *self.rules.write() = Rules { filter, regex };
        self.instant.store(config.instant, Relaxed);
        errors
    }

    fn start(&'static self) {
        let run = || {
            self.queue.run(
                |level, line| self.outputs.write(level, line),
                || match PROFILING || self.rules.read().filter.lowest() <= Level::Debug {
                    // All of it in a build whose log is what people send in.
                    true => usize::MAX,
                    false => LINES_AFTER_STOP,
                },
            )
        };
        *self.thread.lock() = std::thread::Builder::new().name("Log".into()).spawn(run).ok();
    }

    fn write(&self, level: Level, source: &Source, message: Arguments) {
        if !self.rules.read().filter.passes(source.class, level) {
            return;
        }
        let line = format_line(self.start.elapsed(), level, source, message);
        if self.rules.read().regex.as_ref().is_some_and(|regex| !regex.is_match(&line)) {
            return;
        }
        if self.instant.load(Relaxed) {
            self.outputs.write(level, &line);
            self.outputs.flush();
        } else {
            self.queue.push(level, line);
        }
    }

    fn stop(&self) {
        self.queue.stop();
        if let Some(thread) = self.thread.lock().take() {
            let _ = thread.join();
        }
        if let Some(file) = &self.outputs.file {
            file.stop();
        }
        self.outputs.console.store(false, Relaxed);
    }
}

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        self.rules.read().filter.passes(metadata.target(), metadata.level().into())
    }
    fn log(&self, record: &log::Record) {
        let source = Source {
            class: record.target(),
            file: record.file().unwrap_or("?"),
            module: record.module_path().unwrap_or("?"),
            line: record.line().unwrap_or(0),
        };
        self.write(record.level().into(), &source, *record.args());
    }
    fn flush(&self) {
        self.queue.flush();
        self.outputs.flush();
    }
}

static LOGGER: OnceLock<Logger> = OnceLock::new();
/// The app hands the lines on, so [`init`] leaves its logger installed.
static HANDED_ON: AtomicBool = AtomicBool::new(false);

/// For an app that has a logger of its own, of which a process has one: it gives this one each line. Call it before
/// [`init`], until which nothing is logged here.
pub fn handed_on() -> &'static dyn log::Log {
    struct HandOn;
    impl log::Log for HandOn {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            LOGGER.get().is_some_and(|logger| logger.enabled(metadata))
        }
        fn log(&self, record: &log::Record) {
            if let Some(logger) = LOGGER.get() {
                logger.log(record);
            }
        }
        fn flush(&self) {
            flush();
        }
    }
    HANDED_ON.store(true, Relaxed);
    &HandOn
}

/// Installs the logger. A second call changes the filter, the regular expression and `instant` only.
///
/// Also logs panics, as the C++ does with failed assertions. Call [`stop`] before the process ends.
pub fn init(config: LogConfig) {
    let mut errors = Vec::new();
    let mut first = false;
    let logger = LOGGER.get_or_init(|| {
        first = true;
        let mut logger = Logger::new();
        if let Some(path) = &config.file {
            match create_log_file(path) {
                Ok(file) => {
                    let queue = Arc::new(FileQueue::default());
                    let writer = queue.clone();
                    if std::thread::Builder::new().name("LogFile".into()).spawn(move || writer.run(file)).is_ok() {
                        logger.outputs.file = Some(queue);
                    }
                }
                Err(error) => errors.push(format!("No log file at {}: {error}", path.display())),
            }
        }
        logger
    });
    errors.extend(logger.set_rules(&config));
    if first {
        logger.start();
        if !HANDED_ON.load(Relaxed) && log::set_logger(logger).is_err() {
            errors.push("Another logger is installed. Only critical messages reach this one.".into());
        }
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let (file, line) = info.location().map_or(("?", 0), |at| (at.file(), at.line()));
            log_critical_at("Debug", file, line, "panic", format_args!("{}", info.payload_as_str().unwrap_or("?")));
            flush();
            previous(info);
        }));
    }
    log::set_max_level(match logger.rules.read().filter.lowest() {
        Level::Trace => log::LevelFilter::Trace,
        Level::Debug => log::LevelFilter::Debug,
        Level::Info => log::LevelFilter::Info,
        Level::Warning => log::LevelFilter::Warn,
        Level::Error => log::LevelFilter::Error,
        Level::Critical => log::LevelFilter::Off,
    });
    for error in errors {
        log::error!(target: "Log", "{error}");
    }
}

/// Writes what was logged so far to the file, as far as that can be had in a few seconds, for a reader that is about to
/// take the file (sharing the log).
pub fn flush() {
    if let Some(logger) = LOGGER.get() {
        log::Log::flush(logger);
    }
}

/// Ends the log: what waits is written, at most 100 lines unless a class logs at `Debug`. Later lines
/// are lost.
pub fn stop() {
    if let Some(logger) = LOGGER.get() {
        logger.stop();
    }
}

/// Also logs to the standard error output, in color if that is a terminal. Off at first.
pub fn set_console_enabled(enabled: bool) {
    if let Some(logger) = LOGGER.get() {
        logger.outputs.console.store(enabled, Relaxed);
    }
}

/// Called by [`log_critical!`](crate::log_critical).
#[cold]
pub fn log_critical_at(class: &str, file: &str, line: u32, module: &str, message: Arguments) {
    match LOGGER.get() {
        Some(logger) => logger.write(Level::Critical, &Source { class, file, module, line }, message),
        None if log::log_enabled!(target: "Log", log::Level::Error) => log::error!(target: "Log", "{class}: {message}"),
        // Nothing to log to yet.
        None => eprintln!("{class} <Critical> {file}:{line}: {message}"),
    }
}

/// `log_critical!(target: "Kernel", "format", args...)`: a problem that threatens the whole application. The `log` crate
/// has no level for that.
#[macro_export]
macro_rules! log_critical {
    (target: $class:expr, $($message:tt)+) => {
        $crate::logging::log_critical_at($class, file!(), line!(), module_path!(), format_args!($($message)+))
    };
}

/// Debug toggles of the C++ `TraceMarkers` experiments, by name: each rule or shortcut that can be turned off to find a
/// fault. Always `false` unless this is a [`PROFILING`] build. Code that runs often asks [`Experiment::on`], which does
/// not search for the name.
pub fn experiment(name: &'static str) -> bool {
    if !PROFILING {
        return false;
    }
    let found = Experiment::by_name(name);
    debug_assert!(found.is_some(), "no experiment is called {name}");
    found.is_some_and(Experiment::on)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, AtomicUsize};
    use std::sync::mpsc;

    /// A folder that goes away with the value.
    pub(super) struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(name: &str) -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let unique = format!("cal3ds-{name}-{}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed));
            let dir = std::env::temp_dir().join(unique);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const SOURCE: Source = Source { class: "Service.FS", file: "a/src/fs/user.rs", module: "cal3ds_hle::fs", line: 12 };

    #[test]
    fn line_format() {
        let line = |time, message: &str| format_line(time, Level::Warning, &SOURCE, format_args!("{message}"));
        assert_eq!(
            line(Duration::from_micros(1_000_042), "read\0 failed\0"),
            "[   1.000042] Service.FS <Warning> fs/user.rs:cal3ds_hle::fs:12: read failed"
        );
        assert!(line(Duration::from_secs(12345), "").starts_with("[12345.000000] "));
    }

    #[test]
    fn source_paths_are_trimmed() {
        for (path, trimmed) in [
            ("backend/cal3ds-hle/src/fs/user.rs", "fs/user.rs"),
            ("C:\\x\\src\\a\\src\\lib.rs", "lib.rs"),
            ("../../b/c.rs", "b/c.rs"),
            ("src/../x.rs", "x.rs"),
            ("build.rs", "build.rs"),
        ] {
            assert_eq!(trim_source_path(path), trimmed);
        }
    }

    #[test]
    fn a_held_up_log_does_not_stop_the_caller() {
        let queue = Queue::default();
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let lines = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let write = |_, line: &str| {
                    if lines.lock().is_empty() {
                        held.lock().recv().unwrap();
                    }
                    lines.lock().push(line.to_owned());
                };
                queue.run(write, || usize::MAX)
            });
            queue.push(Level::Info, "first".into());
            while !queue.state.lock().lines.is_empty() {
                std::thread::yield_now(); // Until the writer holds it.
            }
            let start = Instant::now();
            for i in 0..QUEUE_LINES + 1000 {
                queue.push(Level::Info, i.to_string());
            }
            let took = start.elapsed();
            assert!(took >= QUEUE_WAIT && took < QUEUE_WAIT * 4, "one wait, not one for each line: {took:?}");
            assert_eq!(queue.state.lock().dropped, 1000);

            release.send(()).unwrap();
            queue.flush();
            queue.push(Level::Info, "last".into());
            queue.stop();
        });
        let lines = lines.into_inner();
        assert_eq!(lines.len(), 1 + 1 + QUEUE_LINES + 1);
        assert_eq!(lines[..2], ["first", "0"]);
        let end = [
            (QUEUE_LINES - 1).to_string(),
            "[the log: 1000 lines were not kept while it was held up]".into(),
            "last".into(),
        ];
        assert_eq!(lines[QUEUE_LINES..], end);
    }

    #[test]
    fn a_burst_waits_for_room_and_keeps_all() {
        let queue = Queue::default();
        let written = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let write = |_, line: &str| assert_eq!(line, written.fetch_add(1, Relaxed).to_string());
                queue.run(write, || usize::MAX)
            });
            for i in 0..QUEUE_LINES * 5 {
                queue.push(Level::Info, i.to_string());
            }
            queue.flush();
            assert_eq!(written.load(Relaxed), QUEUE_LINES * 5);
            queue.stop();
        });
    }

    #[test]
    fn the_end_writes_a_hundred_lines() {
        let queue = Queue::default();
        for i in 0..500 {
            queue.push(Level::Info, i.to_string());
        }
        queue.stop();
        queue.push(Level::Info, "too late".into());
        let written = AtomicUsize::new(0);
        queue.run(|_, _| _ = written.fetch_add(1, Relaxed), || LINES_AFTER_STOP);
        assert_eq!(written.into_inner(), LINES_AFTER_STOP);
    }

    /// Storage that waits before each write.
    struct SlowStorage(mpsc::Receiver<()>, Arc<Mutex<Vec<u8>>>);
    impl Write for SlowStorage {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let _ = self.0.recv();
            self.1.lock().extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn slow_storage_keeps_nobody_waiting_and_is_told_what_is_missing() {
        let queue = Arc::new(FileQueue::default());
        let (release, held) = mpsc::channel();
        let stored = Arc::new(Mutex::new(Vec::new()));
        let storage = SlowStorage(held, stored.clone());
        let writer = queue.clone();
        let thread = std::thread::spawn(move || writer.run(storage));

        queue.push("first");
        while !queue.state.lock().pending.is_empty() {
            std::thread::yield_now();
        }
        let long = "x".repeat((1 << 20) - 1);
        for _ in 0..35 {
            queue.push(&long);
        }
        assert_eq!(queue.state.lock().dropped, 3, "32 MiB may wait");
        let start = Instant::now();
        queue.flush();
        assert!(start.elapsed() >= FILE_WAIT, "gave up");
        drop(release);
        queue.flush();
        queue.push("last");
        queue.stop();
        thread.join().unwrap();
        let stored = String::from_utf8(std::mem::take(&mut *stored.lock())).unwrap();
        assert!(stored.starts_with("first\nxxx"));
        assert!(stored.ends_with("x\n[the log: 3 lines were not kept while the storage held its writes up]\nlast\n"));
        assert_eq!(stored.lines().count(), 1 + 32 + 1 + 1);
    }

    #[test]
    fn the_file_ends_at_its_limit() {
        let queue = FileQueue::default();
        queue.state.lock().taken = FILE_LIMIT - 3;
        queue.push("ab"); // Up to the limit.
        queue.push("the last");
        queue.push("no more");
        assert_eq!(queue.state.lock().pending, "ab\nthe last\n");
    }

    #[test]
    fn the_last_log_is_kept() {
        let dir = TempDir::new("rotate");
        let path = dir.0.join("log").join("azahar_log.txt");
        for text in ["one", "two", "three"] {
            create_log_file(&path).unwrap().write_all(text.as_bytes()).unwrap();
        }
        let read = |name: &str| std::fs::read_to_string(path.with_file_name(name)).unwrap();
        assert_eq!((read("azahar_log.txt").as_str(), read("azahar_log.old.txt").as_str()), ("three", "two"));
    }

    /// The only test of the installed logger, as a process has one.
    #[test]
    fn from_the_macros_to_the_file() {
        let dir = TempDir::new("logger");
        let path = dir.0.join("log.txt");
        let config = |filter: &str, regex: &str, instant| LogConfig {
            file: Some(path.clone()),
            filter: filter.into(),
            regex: regex.into(),
            instant,
        };
        let logged = || {
            let text = std::fs::read_to_string(&path).unwrap();
            // Other tests log too.
            text.lines()
                .filter_map(|line| line.split_once(" test "))
                .map(|(_, text)| text.to_owned())
                .collect::<Vec<_>>()
        };
        init(config("*:Warning Service.FS:Debug", "", false));
        log::info!(target: "Kernel", " test no");
        log::debug!(target: "Service.FS", " test 1");
        log_critical!(target: "Kernel", " test {}", 2);
        flush();
        assert_eq!(logged(), ["1", "2"]);

        // A second call keeps the file.
        init(config("Kernel:Debug Bad", "Kernel.*test [34]", false));
        assert_eq!(log::max_level(), log::LevelFilter::Debug);
        log::debug!(target: "Kernel", " test 3");
        log::error!(target: "Kernel", " test 5");
        log::error!(target: "Service.FS", " test 4");
        flush();
        assert_eq!(logged(), ["1", "2", "3"]);

        // A wrong expression is none.
        init(config("*:Critical", "(", true));
        assert_eq!(log::max_level(), log::LevelFilter::Off);
        log::error!(target: "Kernel", " test no");
        log_critical!(target: "Kernel", " test 6");
        assert_eq!(logged(), ["1", "2", "3", "6"], "at once, without a flush");
        let _ = std::thread::spawn(|| panic!(" test panic")).join();
        assert_eq!(logged().last().unwrap(), "panic");

        init(config("*:Info", "", false));
        log::info!(target: "Kernel", " test 7");
        stop();
        log::info!(target: "Kernel", " test no");
        assert_eq!(logged()[4..], ["panic", "7"]);
        flush();
        stop();
    }
}
