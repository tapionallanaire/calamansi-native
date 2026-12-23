// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-android-runtime`: performance hints for the system (ADPF, `APerformanceHint`, Android 13 and later).

use std::ffi::c_void;
use std::ptr::NonNull;
use std::time::Duration;

type Handle = *mut c_void;

/// Functions of `libandroid`, which older systems do not have.
#[derive(Clone, Copy)]
struct Api {
    get_manager: unsafe extern "C" fn() -> Handle,
    create_session: unsafe extern "C" fn(Handle, *const i32, usize, i64) -> Handle,
    update_target: unsafe extern "C" fn(Handle, i64) -> i32,
    report_actual: unsafe extern "C" fn(Handle, i64) -> i32,
    close_session: unsafe extern "C" fn(Handle),
    durations: Option<Durations>,
}
/// Android 15 (API 35): a frame's work with its parts, the GPU's among them.
#[derive(Clone, Copy)]
struct Durations {
    create: unsafe extern "C" fn() -> Handle,
    release: unsafe extern "C" fn(Handle),
    set_start: unsafe extern "C" fn(Handle, i64),
    set_total: unsafe extern "C" fn(Handle, i64),
    set_cpu: unsafe extern "C" fn(Handle, i64),
    set_gpu: unsafe extern "C" fn(Handle, i64),
    report: unsafe extern "C" fn(Handle, Handle) -> i32,
}

impl Api {
    #[cfg(target_os = "android")]
    fn get() -> Option<&'static Self> {
        static API: std::sync::LazyLock<Option<Api>> = std::sync::LazyLock::new(Api::load);
        API.as_ref()
    }
    #[cfg(not(target_os = "android"))]
    fn get() -> Option<&'static Self> {
        None
    }

    #[cfg(target_os = "android")]
    fn load() -> Option<Self> {
        // SAFETY: a system library without side effects at loading. It is never unloaded, so the pointers stay valid, and
        // the signatures are those of `android/performance_hint.h`.
        unsafe {
            let library = Box::leak(Box::new(libloading::Library::new("libandroid.so").ok()?));
            macro_rules! find {
                ($name:literal) => {
                    *library.get(concat!($name, "\0").as_bytes()).ok()?
                };
            }
            let durations = || {
                Some(Durations {
                    create: find!("AWorkDuration_create"),
                    release: find!("AWorkDuration_release"),
                    set_start: find!("AWorkDuration_setWorkPeriodStartTimestampNanos"),
                    set_total: find!("AWorkDuration_setActualTotalDurationNanos"),
                    set_cpu: find!("AWorkDuration_setActualCpuDurationNanos"),
                    set_gpu: find!("AWorkDuration_setActualGpuDurationNanos"),
                    report: find!("APerformanceHint_reportActualWorkDuration2"),
                })
            };
            Some(Self {
                get_manager: find!("APerformanceHint_getManager"),
                create_session: find!("APerformanceHint_createSession"),
                update_target: find!("APerformanceHint_updateTargetWorkDuration"),
                report_actual: find!("APerformanceHint_reportActualWorkDuration"),
                close_session: find!("APerformanceHint_closeSession"),
                durations: durations(),
            })
        }
    }
}

/// `APerformanceHint`. Does nothing where the system has none.
pub struct PerformanceHint {
    session: Option<(&'static Api, NonNull<c_void>)>,
    target: Duration,
    gpu_reported: bool,
    /// When the last report was made, on the clock of [`monotonic_now`]: the next frame's work begins then. 0 before the first.
    reported: i64,
}

// SAFETY: a session may be used from any thread, by one at a time.
unsafe impl Send for PerformanceHint {}

impl PerformanceHint {
    /// `threads` are those that share the work, by their system ids.
    pub fn new(threads: &[i32], target: Duration) -> Self {
        Self::with(Api::get(), threads, target)
    }
    pub fn of_this_thread(target: Duration) -> Self {
        #[cfg(target_os = "android")]
        // SAFETY: takes nothing and cannot fail.
        let thread = unsafe { libc::gettid() };
        #[cfg(not(target_os = "android"))]
        let thread = 0;
        Self::new(&[thread], target)
    }

    fn with(api: Option<&'static Api>, threads: &[i32], target: Duration) -> Self {
        let session = api.and_then(|api| {
            // SAFETY: the list is good for its length, and the manager is asked for a session only if there is one.
            let session = unsafe {
                let manager = NonNull::new((api.get_manager)());
                manager.and_then(|manager| {
                    let session =
                        (api.create_session)(manager.as_ptr(), threads.as_ptr(), threads.len(), nanoseconds(target));
                    NonNull::new(session)
                })
            };
            match session {
                Some(_) => log::info!(
                    target: "Frontend", "Performance hint session created, target {} us{}", target.as_micros(),
                    if api.durations.is_some() { ", the GPU's time reported with the work" } else { "" }
                ),
                None => log::warn!(target: "Frontend", "Could not create a performance hint session"),
            }
            Some((api, session?))
        });
        if api.is_none() {
            log::info!(target: "Frontend", "Performance hint sessions are not available");
        }
        Self { session, target, gpu_reported: false, reported: 0 }
    }

    /// Whether the system takes the GPU's time with the work, see [`Self::report`].
    pub fn reports_gpu_time(&self) -> bool {
        self.session.is_some_and(|(api, _)| api.durations.is_some())
    }

    /// How long the next frame should take.
    pub fn set_target(&mut self, target: Duration) {
        if let Some((api, session)) = self.session
            && target != self.target
        {
            self.target = target;
            // SAFETY: the session is open until `drop`. The same goes for the calls below.
            unsafe { (api.update_target)(session.as_ptr(), nanoseconds(target)) };
        }
    }

    /// Work of one frame, once the wait after it is over. `floor` is what Run-Ahead may need at once.
    ///
    /// Where the system takes it (Android 15 and later), the time the GPU worked on the frame goes with it, so that the
    /// system can give the GPU the clock the frame needs as well.
    pub fn report(&mut self, cpu: Duration, gpu: Option<Duration>, floor: Duration) {
        let Some((api, session)) = self.session else { return };
        let work = nanoseconds(cpu.max(floor));
        let now = monotonic_now();
        let start = start_of_work(std::mem::replace(&mut self.reported, now), now, work);
        if work == 0 {
            return;
        }
        if let (Some(durations), Some(gpu)) = (&api.durations, gpu.filter(|gpu| !gpu.is_zero()))
            && report_parts(durations, session, start, work, nanoseconds(gpu))
        {
            if !std::mem::replace(&mut self.gpu_reported, true) {
                log::info!(target: "Frontend", "Performance hint session: the GPU's time is taken");
            }
            return;
        }
        // SAFETY: as in `set_target`.
        unsafe { (api.report_actual)(session.as_ptr(), work) };
    }
}

/// The limiter's wait lies between a frame's work and its report, so the work did not end now. It began when the wait
/// before it was over, which is when the last frame was reported. (The C++ reports before the wait.)
// ponytail: the first frame after a pause gets a start from before it. `PerfStats` would have to tell when a frame begins.
fn start_of_work(last_report: i64, now: i64, work: i64) -> i64 {
    let latest = (now - work).max(1);
    if last_report == 0 { latest } else { last_report.min(latest) }
}

/// `false` if the system does not take it.
fn report_parts(api: &Durations, session: NonNull<c_void>, start: i64, work: i64, gpu: i64) -> bool {
    // SAFETY: the duration is used only if it was made, and given back once.
    unsafe {
        let Some(duration) = NonNull::new((api.create)()) else { return false };
        let duration = duration.as_ptr();
        (api.set_start)(duration, start);
        (api.set_total)(duration, work);
        (api.set_cpu)(duration, work);
        (api.set_gpu)(duration, gpu);
        let result = (api.report)(session.as_ptr(), duration);
        (api.release)(duration);
        result == 0
    }
}

impl Drop for PerformanceHint {
    fn drop(&mut self) {
        if let Some((api, session)) = self.session {
            // SAFETY: nobody can use the session after this.
            unsafe { (api.close_session)(session.as_ptr()) };
        }
    }
}

fn nanoseconds(time: Duration) -> i64 {
    time.as_nanos().try_into().unwrap_or(i64::MAX)
}
/// Of the clock the system wants the start in.
#[cfg(target_os = "android")]
fn monotonic_now() -> i64 {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: the pointer is good, and the clock is always there.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    now.tv_sec * 1_000_000_000 + now.tv_nsec
}
#[cfg(not(target_os = "android"))]
fn monotonic_now() -> i64 {
    1_000_000_000
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    thread_local! {
        static CALLS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        static REFUSES: Cell<bool> = const { Cell::new(false) };
    }
    fn note(call: String) {
        CALLS.with_borrow_mut(|calls| calls.push(call));
    }
    fn calls() -> Vec<String> {
        CALLS.take()
    }

    extern "C" fn manager() -> Handle {
        1 as Handle
    }
    extern "C" fn no_manager() -> Handle {
        std::ptr::null_mut()
    }
    extern "C" fn create_session(manager: Handle, threads: *const i32, count: usize, target: i64) -> Handle {
        // SAFETY: what `with` passes.
        let threads = unsafe { std::slice::from_raw_parts(threads, count) };
        note(format!("create {manager:?} {threads:?} {target}"));
        2 as Handle
    }
    extern "C" fn update_target(_: Handle, target: i64) -> i32 {
        note(format!("target {target}"));
        0
    }
    extern "C" fn report_actual(session: Handle, work: i64) -> i32 {
        note(format!("work {session:?} {work}"));
        0
    }
    extern "C" fn close_session(session: Handle) {
        note(format!("close {session:?}"));
    }
    extern "C" fn create() -> Handle {
        3 as Handle
    }
    extern "C" fn release(duration: Handle) {
        note(format!("release {duration:?}"));
    }
    extern "C" fn set_start(_: Handle, time: i64) {
        assert!(time > 0);
    }
    extern "C" fn set_total(_: Handle, time: i64) {
        note(format!("total {time}"));
    }
    extern "C" fn set_cpu(_: Handle, time: i64) {
        note(format!("cpu {time}"));
    }
    extern "C" fn set_gpu(_: Handle, time: i64) {
        note(format!("gpu {time}"));
    }
    extern "C" fn report(_: Handle, _: Handle) -> i32 {
        if REFUSES.get() { -22 } else { 0 }
    }

    static OLD: Api =
        Api { get_manager: manager, create_session, update_target, report_actual, close_session, durations: None };
    static NEW: Api =
        Api { durations: Some(Durations { create, release, set_start, set_total, set_cpu, set_gpu, report }), ..OLD };
    static BROKEN: Api = Api { get_manager: no_manager, ..NEW };
    const NONE: Duration = Duration::ZERO;
    const fn ns(time: u64) -> Duration {
        Duration::from_nanos(time)
    }

    #[test]
    fn before_android_15() {
        let mut hint = PerformanceHint::with(Some(&OLD), &[7, 8], ns(500));
        assert!(!hint.reports_gpu_time());
        hint.set_target(ns(500));
        hint.report(ns(90), Some(ns(40)), NONE);
        hint.set_target(ns(600));
        hint.set_target(ns(600));
        // Run-Ahead raises it, and never lowers it.
        hint.report(ns(90), None, ns(200));
        hint.report(ns(90), None, ns(20));
        hint.report(NONE, Some(ns(40)), NONE);
        drop(hint);
        assert_eq!(
            calls(),
            ["create 0x1 [7, 8] 500", "work 0x2 90", "target 600", "work 0x2 200", "work 0x2 90", "close 0x2"]
        );
    }

    #[test]
    fn with_the_time_of_the_gpu() {
        let mut hint = PerformanceHint::with(Some(&NEW), &[7], ns(500));
        assert!(hint.reports_gpu_time());
        calls();
        hint.report(ns(90), Some(ns(40)), ns(100));
        assert_eq!(calls(), ["total 100", "cpu 100", "gpu 40", "release 0x3"]);
        hint.report(ns(90), None, NONE);
        hint.report(ns(90), Some(NONE), NONE);
        assert_eq!(calls(), ["work 0x2 90"; 2]);
        // What the system does not take is reported the old way.
        REFUSES.set(true);
        hint.report(ns(90), Some(ns(40)), NONE);
        assert_eq!(calls(), ["total 90", "cpu 90", "gpu 40", "release 0x3", "work 0x2 90"]);
    }

    #[test]
    fn work_starts_after_the_wait_before_it() {
        // 4 of 16 ms are work, the rest is the wait.
        assert_eq!(start_of_work(100, 116, 4), 100);
        assert_eq!(start_of_work(0, 116, 4), 112, "nothing is known of the first");
        // Run-Ahead may report more than there was.
        assert_eq!(start_of_work(100, 116, 30), 86);
        assert_eq!(start_of_work(100, 116, 300), 1, "the system takes no other");
    }

    #[test]
    fn without_a_session() {
        for api in [None, Some(&BROKEN)] {
            let mut hint = PerformanceHint::with(api, &[7], ns(500));
            assert!(!hint.reports_gpu_time());
            hint.set_target(ns(1));
            hint.report(ns(90), Some(ns(40)), NONE);
        }
        assert_eq!(calls(), [""; 0]);
        // Whatever the system has.
        PerformanceHint::of_this_thread(ns(8_000_000)).report(ns(90), None, NONE);
    }
}
