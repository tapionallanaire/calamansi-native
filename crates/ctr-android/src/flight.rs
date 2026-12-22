//! The flight log: the game's own log lines, a performance line each second and the app's events, kept for the last
//! minutes in one ring file (`files/flight/game.ring`). FlightLog.kt writes it into a report when the player asks, and
//! ExitReports.kt after a crash, a hang or a kill by the system. Ported from 3comp's flight.rs (MIT).
//!
//! logcat can't be the record: some devices' logd keep only errors, and the next run's lines push the old ones out. The
//! ring is a shared file mapping, so a line is in the page cache as soon as it is copied: it survives the process ending
//! in any way, and writing it costs a lock and a copy, no system call. Its size bounds both memory and storage.
//!
//! The file is a 64-byte header, then the session's first lines (the start region), then the ring. The start region
//! keeps what a session logs once at its start (the build, the GPU and its driver), which five minutes of a long
//! session would no longer hold. Lines are `<unix ms> <text>\n`.

// Off Android only the tests use the format.
#![cfg_attr(not(target_os = "android"), allow(dead_code))]

/// What a saved log keeps: the five minutes before its newest line.
pub const WINDOW_MS: i64 = 5 * 60 * 1000;
const HEADER: usize = 64;
const MAGIC: &[u8; 8] = b"CNFLOG01";
/// The ring has wrapped: its oldest line was overwritten.
const WRAPPED: u32 = 1;
/// The start region is full: the session's later lines go to the ring only, so the region stays one run of lines.
const START_FULL: u32 = 2;
/// A longer line is cut (at a character) so one runaway message can't take the ring.
const LINE_MAX: usize = 4096;

fn read_u32(bytes: &[u8], at: usize) -> u32 { u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes")) }
fn read_u64(bytes: &[u8], at: usize) -> u64 { u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes")) }

/// The file's fields, read from a header that is checked first.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Header {
    start_len: usize,
    start_used: usize,
    start_full: bool,
    data_len: usize,
    wrapped: bool,
    position: usize,
    last_ms: i64,
}

impl Header {
    /// The header's fields when they are consistent with each other, without the regions behind them.
    fn parse(bytes: &[u8]) -> Option<Header> {
        if bytes.len() < HEADER || &bytes[..8] != MAGIC {
            return None;
        }
        let flags = read_u32(bytes, 12);
        let header = Header {
            start_len: read_u32(bytes, 32) as usize,
            start_used: read_u32(bytes, 36) as usize,
            start_full: flags & START_FULL != 0,
            data_len: read_u32(bytes, 8) as usize,
            wrapped: flags & WRAPPED != 0,
            position: read_u64(bytes, 16) as usize,
            last_ms: read_u64(bytes, 24) as i64,
        };
        let consistent = header.data_len > 0 && header.position <= header.data_len && header.start_used <= header.start_len;
        consistent.then_some(header)
    }

    /// None when the bytes are not a whole file of this format (another version, a torn first write, a foreign file).
    fn read(bytes: &[u8]) -> Option<Header> {
        Header::parse(bytes).filter(|header| bytes.len() >= header.ring_at() + header.data_len)
    }

    /// Where the ring's data starts in the file.
    fn ring_at(&self) -> usize { HEADER + self.start_len }

    fn write(&self, bytes: &mut [u8]) {
        let flags = if self.wrapped { WRAPPED } else { 0 } | if self.start_full { START_FULL } else { 0 };
        bytes[..8].copy_from_slice(MAGIC);
        bytes[8..12].copy_from_slice(&(self.data_len as u32).to_le_bytes());
        bytes[12..16].copy_from_slice(&flags.to_le_bytes());
        bytes[16..24].copy_from_slice(&(self.position as u64).to_le_bytes());
        bytes[24..32].copy_from_slice(&(self.last_ms as u64).to_le_bytes());
        bytes[32..36].copy_from_slice(&(self.start_len as u32).to_le_bytes());
        bytes[36..40].copy_from_slice(&(self.start_used as u32).to_le_bytes());
    }
}

/// Makes `bytes` a flight log file with a start region of `start_len` bytes and the rest for the ring, keeping what
/// is there when it already is one of these sizes.
fn prepare(bytes: &mut [u8], start_len: usize) {
    let data_len = bytes.len() - HEADER - start_len;
    if Header::read(bytes).is_some_and(|header| header.start_len == start_len && header.data_len == data_len) {
        return;
    }
    bytes.fill(0);
    Header { start_len, start_used: 0, start_full: false, data_len, wrapped: false, position: 0, last_ms: 0 }.write(bytes);
}

/// A new session: its first lines replace the last session's in the start region. The ring keeps the older lines.
fn begin_session(bytes: &mut [u8]) {
    let Some(mut header) = Header::read(bytes) else { return };
    header.start_used = 0;
    header.start_full = false;
    header.write(bytes);
}

/// The text as one line: line breaks become spaces, and it is cut at LINE_MAX bytes on a character boundary.
fn one_line(text: &str) -> String {
    let mut end = text.len().min(LINE_MAX);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].replace(['\n', '\r'], " ")
}

/// Appends a line to a prepared file: to the ring, and to the start region until a line doesn't fit there. When it
/// doesn't fit before the ring's end, the rest of the ring is blanked and it starts again at the front, over the
/// oldest lines.
fn append(bytes: &mut [u8], ms: i64, text: &str) {
    let Some(mut header) = Header::read(bytes) else { return };
    let line = format!("{ms} {}\n", one_line(text));
    let line = line.as_bytes();
    if line.len() > header.data_len {
        return;
    }
    if !header.start_full {
        if line.len() <= header.start_len - header.start_used {
            let at = HEADER + header.start_used;
            bytes[at..at + line.len()].copy_from_slice(line);
            header.start_used += line.len();
        } else {
            header.start_full = true;
        }
    }
    let ring_at = header.ring_at();
    let data = &mut bytes[ring_at..ring_at + header.data_len];
    if line.len() > header.data_len - header.position {
        data[header.position..].fill(b'\n');
        header.position = 0;
        header.wrapped = true;
    }
    data[header.position..header.position + line.len()].copy_from_slice(line);
    header.position += line.len();
    header.last_ms = header.last_ms.max(ms);
    header.write(bytes);
}

/// Parses `<unix ms> <text>` lines; blank and torn ones are left out.
fn parse_lines<'a>(lines: impl Iterator<Item = &'a [u8]> + 'a) -> impl Iterator<Item = (i64, String)> + 'a {
    lines.filter_map(|line| {
        let text = std::str::from_utf8(line).ok()?;
        let (ms, rest) = text.split_once(' ')?;
        Some((ms.parse().ok()?, rest.to_owned()))
    })
}

/// The ring's lines of the `window_ms` before its newest one, oldest first, as (unix ms, text). None when the bytes are
/// not a flight log. After a wrap the line at the write position was partly overwritten, so it is left out.
fn lines(bytes: &[u8], window_ms: i64) -> Option<Vec<(i64, String)>> {
    let header = Header::read(bytes)?;
    let data = &bytes[header.ring_at()..header.ring_at() + header.data_len];
    let mut ordered = Vec::with_capacity(header.data_len);
    if header.wrapped {
        ordered.extend_from_slice(&data[header.position..]);
    }
    ordered.extend_from_slice(&data[..header.position]);
    let mut split = ordered.split(|&b| b == b'\n');
    if header.wrapped {
        split.next();
    }
    let from = header.last_ms - window_ms;
    Some(parse_lines(split).filter(|(ms, _)| *ms >= from && *ms <= header.last_ms).collect())
}

/// The newest session's first lines (the start region), as (unix ms, text). None when the bytes are not a flight log.
fn start_lines(bytes: &[u8]) -> Option<Vec<(i64, String)>> {
    let header = Header::read(bytes)?;
    Some(parse_lines(bytes[HEADER..HEADER + header.start_used].split(|&b| b == b'\n')).collect())
}

/// `MM-DD HH:MM:SS.mmm` in UTC, the way logcat lays out its times.
fn utc(ms: i64) -> String {
    let (days, rest) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    // civil-from-days (Howard Hinnant's algorithm): days since 1970-01-01 to month and day
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{month:02}-{day:02} {:02}:{:02}:{:02}.{:03}", rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60, rest % 1000)
}

fn push_lines(out: &mut String, lines: &[(i64, String)]) {
    for (ms, text) in lines {
        out.push_str(&utc(*ms));
        out.push(' ');
        out.push_str(text);
        out.push('\n');
    }
}

/// What a saved log shows: the session's first lines that are older than the window, then the window's lines, with
/// their times. None when the bytes are not a flight log or hold no line.
pub fn render(bytes: &[u8], window_ms: i64) -> Option<String> {
    let window = lines(bytes, window_ms)?;
    let mut start = start_lines(bytes)?;
    // a short session's start is in the window too: shown once, there
    if let Some(&(first, _)) = window.first() {
        start.retain(|(ms, _)| *ms < first);
    }
    let mut out = String::new();
    if let (Some(first), Some(last)) = (start.first(), start.last()) {
        out.push_str(&format!("---- Session start: {} to {} UTC, {} lines ----\n", utc(first.0), utc(last.0), start.len()));
        push_lines(&mut out, &start);
        out.push('\n');
    }
    if let (Some(first), Some(last)) = (window.first(), window.last()) {
        out.push_str(&format!("---- Last five minutes: {} to {} UTC, {} lines ----\n", utc(first.0), utc(last.0), window.len()));
        push_lines(&mut out, &window);
    }
    (!out.is_empty()).then_some(out)
}

/// A field's number (the first word after the name) from a /proc file in `Name: value kB` form.
fn proc_field(text: &str, name: &str) -> Option<u64> {
    text.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(':')?.split_whitespace().next()?.parse().ok())
}

#[cfg(target_os = "android")]
pub use device::record;

#[cfg(target_os = "android")]
mod device {
    use super::{append, begin_session, prepare, HEADER};
    use jni::objects::{JClass, JString};
    use jni::sys::jstring;
    use jni::JNIEnv;
    use parking_lot::Mutex;
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    enum State {
        /// Before the app opens the ring: the first lines, held for it.
        Early(Vec<(i64, String)>),
        Open(memmap2::MmapMut),
        /// The ring could not be opened, or the session closed: lines are dropped.
        Off,
    }

    /// Bytes of lines the ring holds: several times five minutes of a normal game's lines (about 0.5 to 2 KB/s).
    const DATA_BYTES: usize = 2 << 20;
    /// Bytes of the session's first lines kept apart from the ring.
    const START_BYTES: usize = 64 << 10;
    /// Lines logged before the app opens the ring; kept and written into it then.
    const EARLY_MAX: usize = 512;
    /// The sampler goes on this long after the last line that isn't its own: a hung game's five minutes then still hold
    /// the lines before the hang, not only memory lines.
    const SAMPLE_AFTER_LINE_MS: i64 = 60_000;

    static STATE: Mutex<State> = Mutex::new(State::Early(Vec::new()));
    /// The newest line's time that didn't come from the sampler.
    static LAST_LINE_MS: AtomicI64 = AtomicI64::new(0);

    fn now_ms() -> i64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64)
    }

    /// Keeps a line: called for every line the log writes and for the app's own notes.
    pub fn record(text: &str) {
        let ms = now_ms();
        LAST_LINE_MS.store(ms, Ordering::Relaxed);
        keep(ms, text);
    }

    fn keep(ms: i64, text: &str) {
        match &mut *STATE.lock() {
            State::Open(map) => append(map, ms, text),
            State::Early(lines) if lines.len() < EARLY_MAX => lines.push((ms, text.to_owned())),
            State::Early(_) | State::Off => {}
        }
    }

    fn open(path: &Path) -> std::io::Result<memmap2::MmapMut> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let mut file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        let size = (HEADER + START_BYTES + DATA_BYTES) as u64;
        let metadata = file.metadata()?;
        // A write through the mapping into a hole of a sparse file allocates in a page fault, which a full disk turns
        // into SIGBUS. So a new, resized or sparse file is written out in full first, where a full disk is an error
        // (the log stays off) instead of a crash.
        if metadata.len() != size || metadata.blocks() * 512 < size {
            file.set_len(0)?;
            file.write_all(&vec![0u8; size as usize])?;
        }
        // SAFETY: the file is this app's own, private, and only the game process maps it (GameSession holds its lock
        // while a game runs); its length was just set to the mapping's.
        let mut map = unsafe { memmap2::MmapMut::map_mut(&file) }?;
        prepare(&mut map, START_BYTES);
        begin_session(&mut map);
        Ok(map)
    }

    /// Opens (or makes) the ring for this session and writes the header lines into it, then the lines held since the
    /// start.
    fn start(path: &Path, header: &str) -> std::io::Result<()> {
        // let go before the file is opened again: no thread may write through the old mapping while this one prepares
        // the file. Lines logged meanwhile are held as at the start.
        {
            let mut state = STATE.lock();
            if !matches!(*state, State::Early(_)) {
                *state = State::Early(Vec::new());
            }
        }
        let opened = open(path);
        let mut state = STATE.lock();
        let early = match std::mem::replace(&mut *state, State::Off) {
            State::Early(lines) => lines,
            State::Open(_) | State::Off => Vec::new(),
        };
        let mut map = opened?;
        // dated with the first held line, so the file's lines stay in time order
        let ms = early.first().map_or_else(now_ms, |(ms, _)| *ms);
        for line in header.lines() {
            append(&mut map, ms, &format!("session {line}"));
        }
        for (ms, text) in &early {
            append(&mut map, *ms, text);
        }
        *state = State::Open(map);
        drop(state);
        start_sampler();
        Ok(())
    }

    /// Every 5 s, off the game's threads, while other lines come: memory (the system's and this process's) and the
    /// battery, as far as Android lets an app read them. Low memory before a kill shows here.
    fn start_sampler() {
        static STARTED: std::sync::Once = std::sync::Once::new();
        STARTED.call_once(|| {
            let spawned = std::thread::Builder::new().name("flight sampler".into()).spawn(|| loop {
                let ms = now_ms();
                let open = matches!(*STATE.lock(), State::Open(_));
                if open && ms - LAST_LINE_MS.load(Ordering::Relaxed) <= SAMPLE_AFTER_LINE_MS {
                    keep(ms, &sample());
                }
                std::thread::sleep(Duration::from_secs(5));
            });
            if let Err(error) = spawned {
                log::warn!("flight log: no sampler thread: {error}");
            }
        });
    }

    fn sample() -> String {
        let read = |path: &str| std::fs::read_to_string(path).ok().map(|text| text.trim().to_owned());
        let meminfo = read("/proc/meminfo").unwrap_or_default();
        let status = read("/proc/self/status").unwrap_or_default();
        let mb = |kb: Option<u64>| kb.map_or("?".to_owned(), |kb| (kb / 1024).to_string());
        let mut line = format!(
            "sys mem_available_mb={} rss_mb={} swap_mb={} threads={}",
            mb(super::proc_field(&meminfo, "MemAvailable")),
            mb(super::proc_field(&status, "VmRSS")),
            mb(super::proc_field(&status, "VmSwap")),
            super::proc_field(&status, "Threads").map_or("?".to_owned(), |n| n.to_string()),
        );
        if let Some(capacity) = read("/sys/class/power_supply/battery/capacity") {
            line.push_str(&format!(" battery={capacity}%"));
        }
        if let Some(tenths) = read("/sys/class/power_supply/battery/temp").and_then(|t| t.parse::<f64>().ok()) {
            line.push_str(&format!(" battery_c={:.1}", tenths / 10.0));
        }
        if let Some(status) = read("/sys/class/power_supply/battery/status") {
            line.push_str(&format!(" battery_status={status}"));
        }
        line
    }

    /// FlightLog.nativeStart(path, header): whether the ring is open.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_org_calamansi_native3ds_FlightLog_nativeStart(
        mut env: JNIEnv, _: JClass, path: JString, header: JString,
    ) {
        crate::android_log::init();
        let (path, header) = (crate::jstr(&mut env, &path), crate::jstr(&mut env, &header));
        if let Err(error) = start(Path::new(&path), &header) {
            log::error!("flight log not kept: {error}");
        }
    }

    /// FlightLog.nativeStop(): the session has closed. Later lines are dropped, so the ring ends with the session.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_org_calamansi_native3ds_FlightLog_nativeStop(_: JNIEnv, _: JClass) {
        *STATE.lock() = State::Off;
    }

    /// FlightLog.nativeNote(text): an event from the app (lifecycle, performance, thermal status, memory, displays).
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_org_calamansi_native3ds_FlightLog_nativeNote(mut env: JNIEnv, _: JClass, text: JString) {
        let text = crate::jstr(&mut env, &text);
        record(&format!("app {text}"));
    }

    /// FlightLog.nativeRead(path): the session's first lines and last five minutes as text, "" when there are none.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_org_calamansi_native3ds_FlightLog_nativeRead(mut env: JNIEnv, _: JClass, path: JString) -> jstring {
        let path = crate::jstr(&mut env, &path);
        let text = std::fs::read(path).ok().and_then(|bytes| super::render(&bytes, super::WINDOW_MS));
        crate::ret_jstr(&env, &text.unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A prepared file with a start region of `start` bytes and a ring of `data` bytes.
    fn file(start: usize, data: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; HEADER + start + data];
        prepare(&mut bytes, start);
        bytes
    }

    fn ring(data: usize) -> Vec<u8> { file(0, data) }

    #[test]
    fn lines_come_back_oldest_first_within_the_window() {
        let mut bytes = ring(4096);
        append(&mut bytes, 1_000, "too old");
        append(&mut bytes, 400_000, "first kept");
        append(&mut bytes, 600_000, "newest");
        let kept = lines(&bytes, WINDOW_MS).expect("a ring");
        assert_eq!(kept, vec![(400_000, "first kept".to_owned()), (600_000, "newest".to_owned())]);
    }

    #[test]
    fn a_wrapped_ring_keeps_the_newest_lines_and_drops_the_torn_one() {
        let mut bytes = ring(200);
        for i in 0..40 {
            append(&mut bytes, 1_000 + i, &format!("line {i:02}"));
        }
        let header = Header::read(&bytes).expect("a ring");
        assert!(header.wrapped);
        let kept = lines(&bytes, WINDOW_MS).expect("a ring");
        assert_eq!(kept.last(), Some(&(1_039, "line 39".to_owned())));
        // in order, no gaps, every one whole
        for pair in kept.windows(2) {
            assert_eq!(pair[1].0, pair[0].0 + 1);
        }
        for (ms, text) in &kept {
            assert_eq!(text, &format!("line {:02}", ms - 1_000));
        }
        assert!(kept.len() >= 8, "a 200-byte ring holds about 10 of these lines, kept {}", kept.len());
    }

    #[test]
    fn line_breaks_and_long_lines_stay_one_line() {
        let mut bytes = ring(16_384);
        append(&mut bytes, 5, "two\nlines\r");
        append(&mut bytes, 6, &"é".repeat(LINE_MAX));
        let kept = lines(&bytes, WINDOW_MS).expect("a ring");
        assert_eq!(kept[0].1, "two lines ");
        assert!(kept[1].1.len() <= LINE_MAX && kept[1].1.chars().all(|c| c == 'é'));
    }

    #[test]
    fn a_foreign_or_resized_file_starts_over_and_a_good_ring_is_kept() {
        let mut bytes = vec![0xAB; HEADER + 512];
        assert!(lines(&bytes, WINDOW_MS).is_none());
        prepare(&mut bytes, 128);
        append(&mut bytes, 7, "kept");
        prepare(&mut bytes, 128);
        assert_eq!(lines(&bytes, WINDOW_MS).expect("a ring"), vec![(7, "kept".to_owned())]);
        let mut bigger = bytes.clone();
        bigger.extend_from_slice(&[0; 256]);
        prepare(&mut bigger, 128);
        assert!(lines(&bigger, WINDOW_MS).expect("a ring").is_empty());
        // the same length split another way is another format
        let mut resplit = bytes.clone();
        prepare(&mut resplit, 64);
        assert!(lines(&resplit, WINDOW_MS).expect("a ring").is_empty());
    }

    #[test]
    fn a_torn_header_is_not_read_past_the_data() {
        let mut bytes = ring(64);
        bytes[16..24].copy_from_slice(&1_000_000u64.to_le_bytes());
        assert!(lines(&bytes, WINDOW_MS).is_none());
    }

    #[test]
    fn times_render_in_utc() {
        // 2026-12-12 21:05:03.123 UTC
        assert_eq!(utc(1_797_109_503_123), "12-12 21:05:03.123");
        assert_eq!(utc(0), "01-01 00:00:00.000");
        let mut bytes = ring(1024);
        append(&mut bytes, 1_797_109_503_123, "hello");
        let text = render(&bytes, WINDOW_MS).expect("a line");
        assert!(text.ends_with("12-12 21:05:03.123 hello\n"), "{text}");
        assert!(render(&ring(1024), WINDOW_MS).is_none());
    }

    #[test]
    fn a_proc_field_is_the_number_after_its_exact_name() {
        let text = "MemTotal:  8 kB\nMemAvailableX: 1 kB\nMemAvailable:    2048 kB\n";
        assert_eq!(proc_field(text, "MemAvailable"), Some(2048));
        assert_eq!(proc_field(text, "Threads"), None);
    }

    #[test]
    fn a_long_session_keeps_its_first_lines_apart_from_the_window() {
        let mut bytes = file(128, 4096);
        begin_session(&mut bytes);
        append(&mut bytes, 1_000, "session device");
        append(&mut bytes, 2_000, "Vulkan on GPU");
        // these no longer fit the 128-byte start region: it stays the session's first lines, in one run
        append(&mut bytes, 3_000, &"x".repeat(100));
        append(&mut bytes, 4_000, "short");
        append(&mut bytes, 1_000_000, "late");
        assert_eq!(start_lines(&bytes).expect("a file"), vec![(1_000, "session device".to_owned()), (2_000, "Vulkan on GPU".to_owned())]);
        let text = render(&bytes, WINDOW_MS).expect("lines");
        let start = text.find("---- Session start").expect("a start section");
        let window = text.find("---- Last five minutes").expect("a window section");
        assert!(start < window && text[start..window].contains("Vulkan on GPU") && text[window..].contains("late"), "{text}");
        assert!(!text[window..].contains("Vulkan"), "{text}");
    }

    #[test]
    fn a_short_session_shows_its_first_lines_once() {
        let mut bytes = file(1024, 4096);
        append(&mut bytes, 500, "last session");
        begin_session(&mut bytes);
        append(&mut bytes, 1_000, "session device");
        append(&mut bytes, 2_000, "running");
        let text = render(&bytes, WINDOW_MS).expect("lines");
        assert!(!text.contains("---- Session start"), "{text}");
        assert_eq!(text.matches("session device").count(), 1, "{text}");
        assert!(text.contains("last session"), "{text}");
    }

    #[test]
    fn a_new_session_replaces_the_start_region_and_keeps_the_ring() {
        let mut bytes = file(1024, 4096);
        append(&mut bytes, 1_000, "first session");
        begin_session(&mut bytes);
        append(&mut bytes, 2_000, "second session");
        assert_eq!(start_lines(&bytes).expect("a file"), vec![(2_000, "second session".to_owned())]);
        assert_eq!(lines(&bytes, WINDOW_MS).expect("a ring").len(), 2);
    }
}
