// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-android-runtime`: Android runtime: emulation thread placement, ADPF hints, Turnip driver probe and fallback order, display refresh, debug hooks.
//!
//! Where the emulation thread runs, what the system is told about its work, which Vulkan driver opens, the rate of the
//! displays, and the windows that Android gives and takes away.

mod display;
mod driver;
mod hint;
mod hooks;
mod surfaces;

pub use display::{menu_refresh_rate, pick_refresh_rate, report_display};
pub use driver::{
    DriverChoice, DriverEntry, DriverMetadata, DriverStore, PackageReader, choose_driver, is_adreno, open_driver,
    open_driver_redirected,
};
pub use hint::PerformanceHint;
pub use hooks::DebugHooks;
pub use surfaces::{Surfaces, Window};

use cal3ds_kernel::Machine;
use cal3ds_kernel::timing::REFRESH_HZ;
use std::cell::Cell;
use std::time::Duration;

/// Keeps the calling thread off the slowest cores, if at least two faster ones exist. Only the first call of a thread
/// does something.
///
/// The emulation thread works in bursts and sleeps in between (frame limiter, waiting for the GPU), so the scheduler
/// takes it for a light task and now and then moves it to the slow cluster, where a frame's work takes several times
/// longer. [`PerformanceHint`] asks for the opposite, but not every device acts on it.
///
/// Profiling builds put the thread on the cores a system property names instead, to see on this device's slow cores what
/// a device made of such cores gets from a change: `adb shell setprop debug.azahar.emu_cores f` (a mask in hex, read
/// when the game starts).
pub fn place_emulation_thread() {
    thread_local!(static PLACED: Cell<bool> = const { Cell::new(false) });
    if !PLACED.replace(true) {
        place();
    }
}

#[cfg(target_os = "android")]
fn place() {
    use cal3ds_common::logging::{PROFILING, diagnostics};
    use std::sync::LazyLock;
    static CORES: LazyLock<Option<FastCores>> = LazyLock::new(|| {
        find_fast_cores(|cpu| {
            let path = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/cpuinfo_max_freq");
            std::fs::read_to_string(path).ok()?.trim().parse().ok()
        })
    });
    static ASKED: LazyLock<u64> = LazyLock::new(|| match diagnostics::property("debug.azahar.emu_cores") {
        Some(mask) if PROFILING => hooks::hex(&mask).into(),
        _ => 0,
    });
    if *ASKED != 0 {
        let cores: Vec<usize> = (0..64).filter(|cpu| *ASKED >> cpu & 1 != 0).collect();
        let result = run_on(&cores).map_or_else(|error| format!("refused, {error}"), |()| "done".into());
        log::info!(target: "Frontend", "Emulation thread put on the cores of mask {:x} on request: {result}", *ASKED);
    } else if let Some(cores) = &*CORES {
        match run_on(&cores.fast) {
            Ok(()) => log::info!(
                target: "Frontend", "Emulation thread runs on {} of {} cores", cores.fast.len(), cores.all
            ),
            Err(error) => {
                log::warn!(target: "Frontend", "Could not set the cores of the emulation thread: {error}");
            }
        }
    }
}
#[cfg(not(target_os = "android"))]
fn place() {}

#[cfg(target_os = "android")]
fn run_on(cores: &[usize]) -> std::io::Result<()> {
    // SAFETY: a set of zeroes is an empty one, the numbers are below `CPU_SETSIZE`, and thread 0 is the calling one.
    let result = unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        cores.iter().for_each(|&cpu| libc::CPU_SET(cpu, &mut set));
        libc::sched_setaffinity(0, size_of_val(&set), &set)
    };
    if result == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[derive(Debug, PartialEq, Eq)]
struct FastCores {
    fast: Vec<usize>,
    all: usize,
}

/// The cores outside the slowest cluster. `None` if the cores are all alike, or if fewer than two would be left.
fn find_fast_cores(max_frequency: impl Fn(usize) -> Option<i64>) -> Option<FastCores> {
    const CPU_SETSIZE: usize = 1024;
    let frequencies: Vec<i64> = (0..CPU_SETSIZE).map_while(max_frequency).collect();
    let slowest = *frequencies.iter().min()?;
    let fast: Vec<usize> = (0..frequencies.len()).filter(|&cpu| frequencies[cpu] > slowest).collect();
    (fast.len() >= 2).then_some(FastCores { fast, all: frequencies.len() })
}

/// What the emulation thread tells the system after each frame (`EmuWindow_Android::ReportFrameWork`). Lives on that
/// thread for as long as a session, since the hint is about the thread that first calls [`Self::report`].
#[derive(Default)]
pub struct FrameReport {
    hint: Option<PerformanceHint>,
}

impl FrameReport {
    /// On the emulation thread after each frame that ran, not after one that was `Paused`. `run_ahead_floor` is
    /// `RunAheadController::AdpfWorkFloorUs`, zero without Run-Ahead.
    pub fn report(&mut self, m: &mut Machine, run_ahead_floor: Duration) {
        place_emulation_thread();
        let target = hint_target(m.settings.frame_limit);
        let hint = self.hint.get_or_insert_with(|| PerformanceHint::of_this_thread(target));
        // The GPU's time goes with the work where the system takes it, for the system to give the GPU the clock a frame
        // needs (it otherwise goes by the GPU's load alone). Asked every time: another renderer did not measure it.
        if hint.reports_gpu_time() {
            m.gpu.want_gpu_time(true);
        }
        hint.set_target(target);
        let gpu = m.gpu.last_gpu_time().map(Duration::from_nanos);
        hint.report(m.perf.last_system_frame_time(), gpu, run_ahead_floor);
    }
}

/// The emulator does a big burst of work followed by a sleep (due to the frame limiter). This makes the system see the
/// thread sleeping for a long time and put it on slow cores with reduced frequency, where the next burst may then happen.
/// To prevent this, it is told that the target is half of the time of a frame, so that it puts the thread on fast cores.
fn hint_target(frame_limit: f64) -> Duration {
    const TARGET_RATIO: f64 = 0.5;
    let speed = if frame_limit > 0.0 { frame_limit / 100.0 } else { 1.0 };
    Duration::from_secs_f64(TARGET_RATIO / (REFRESH_HZ * speed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_cores_are_left_out() {
        let find = |list: &[i64]| find_fast_cores(|cpu| list.get(cpu).copied()).map(|cores| cores.fast);
        // Snapdragon 8 Gen 2, with three kinds of fast cores.
        assert_eq!(find(&[2016, 2016, 2016, 2803, 2803, 2803, 2803, 3187]), Some(vec![3, 4, 5, 6, 7]));
        assert_eq!(find(&[3187, 2016, 2803]), Some(vec![0, 2]), "in any order");
        assert_eq!(find(&[1800; 4]), None, "all alike");
        assert_eq!(find(&[1800, 1800, 2400]), None, "one is too few");
        assert_eq!(find(&[]), None);
        // The cores behind one that says nothing are not known.
        let gap = |cpu| [Some(1), Some(2), Some(2), None, Some(3)][cpu];
        assert_eq!(find_fast_cores(gap), Some(FastCores { fast: vec![1, 2], all: 3 }));
    }

    #[test]
    fn target_is_half_a_frame() {
        let close = |limit, us: u128| assert_eq!(hint_target(limit).as_micros(), us, "{limit}");
        close(100.0, 8356);
        close(200.0, 4178);
        close(50.0, 16713);
        // Without a limit it is that of the usual speed.
        close(0.0, 8356);
    }

    #[cfg(target_os = "android")]
    #[test]
    fn the_thread_goes_where_it_is_told() {
        std::thread::spawn(|| {
            run_on(&[0]).unwrap();
            // SAFETY: the set is large enough for the call.
            let set = unsafe {
                let mut set: libc::cpu_set_t = std::mem::zeroed();
                assert_eq!(libc::sched_getaffinity(0, size_of_val(&set), &mut set), 0);
                set
            };
            // SAFETY: no pointers.
            assert!(unsafe { libc::CPU_ISSET(0, &set) && !libc::CPU_ISSET(1, &set) });
            assert!(run_on(&[]).is_err(), "no core at all is refused");
            place_emulation_thread();
        })
        .join()
        .unwrap();
    }
}
