// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-hitch-tracker`: what the tracker asks the system.

/// Nanoseconds of the clock that goes on evenly: `CLOCK_MONOTONIC`, in which Android reports when an image was shown.
#[cfg(unix)]
pub fn now_ns() -> i64 {
    clock(libc::CLOCK_MONOTONIC).unwrap_or(0)
}
/// Nanoseconds of the clock that goes on evenly, since its first use.
#[cfg(not(unix))]
pub fn now_ns() -> i64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as i64
}

#[cfg(unix)]
fn clock(id: libc::clockid_t) -> Option<i64> {
    // SAFETY: all zeros is a `timespec`, and the call only writes to it.
    unsafe {
        let mut time: libc::timespec = std::mem::zeroed();
        (libc::clock_gettime(id, &mut time) == 0).then(|| time.tv_sec as i64 * 1_000_000_000 + time.tv_nsec as i64)
    }
}

/// What is known of the calling thread at the end of a VBlank period.
#[derive(Clone, Copy, Debug, Default)]
pub struct Reading {
    pub now: i64,
    /// CPU time it has used.
    pub cpu: Option<i64>,
    pub run_delay: Option<i64>,
    /// The core it is on.
    pub core: Option<u32>,
}
impl Reading {
    pub fn take() -> Self {
        Self { now: now_ns(), cpu: cpu_time(), run_delay: run_delay(), core: core() }
    }
}

fn cpu_time() -> Option<i64> {
    #[cfg(unix)]
    return clock(libc::CLOCK_THREAD_CPUTIME_ID);
    #[cfg(not(unix))]
    None
}

/// How long the calling thread has been ready to run without a processor to run on, in all so far, as the kernel counts
/// it (the second number of the thread's schedstat). Tells a thread that was held up by others from one that waited for
/// something.
fn run_delay() -> Option<i64> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::fs::File;
        use std::os::unix::fs::FileExt;
        thread_local! {
            static SCHEDSTAT: Option<File> = File::open("/proc/thread-self/schedstat").ok();
        }
        let mut text = [0; 96];
        let length = SCHEDSTAT.with(|file| file.as_ref()?.read_at(&mut text, 0).ok())?;
        parse_schedstat(&text[..length])
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    None
}
#[cfg(any(target_os = "linux", target_os = "android", test))]
pub fn parse_schedstat(text: &[u8]) -> Option<i64> {
    let mut numbers = std::str::from_utf8(text).ok()?.split_ascii_whitespace().map(|number| number.parse().ok());
    let (_ran, delay): (i64, i64) = (numbers.next()??, numbers.next()??);
    Some(delay)
}

fn core() -> Option<u32> {
    // SAFETY: takes nothing and returns a number, negative if it failed.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    return u32::try_from(unsafe { libc::sched_getcpu() }).ok();
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    None
}
