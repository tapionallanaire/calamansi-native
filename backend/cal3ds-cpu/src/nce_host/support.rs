// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/nce_support.cpp. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-host`: whether the host can run 32-bit ARM code, and on which of its processors.

use cal3ds_api::Settings;
use cal3ds_common::logging::diagnostics::{leading_number, property};
use cal3ds_common::logging::{Experiment, PROFILING};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// Whether native execution is to be tried in the session about to start: asked for (the setting, with the JIT on),
/// possible here (Android on arm64 whose processor runs 32-bit ARM code, as `ro.product.cpu.abilist32` says), and the
/// runner is there. Whether it then runs is up to the start of the runner ([`NceSession::start`](super::NceSession::start)).
///
/// Who makes the guest's memory asks first: it needs a descriptor then.
pub fn native_execution_wanted(settings: &Settings, runner: &Path) -> bool {
    static CAN_RUN: LazyLock<bool> = LazyLock::new(|| runs_32_bit_code() && aarch32_cores() != 0);
    settings.use_cpu_jit
        && settings.use_native_execution
        && !Experiment::NoNativeExecution.on()
        && *CAN_RUN
        && is_executable(runner)
}

/// Where the app has the runner: beside this library. `None` where there is none.
pub fn runner_path() -> Option<PathBuf> {
    let library = own_library()?;
    // Loaded from inside the package: nothing beside it to start.
    let runner = library.parent().filter(|_| !library.to_string_lossy().contains(".apk!"))?.join("libnce_runner.so");
    is_executable(&runner).then_some(runner)
}

/// A number of native execution's that a profiling build lets a test set without a new build: `adb shell setprop
/// debug.azahar.nce_NAME N` (0x for hexadecimal), read when asked for. `fallback` everywhere else, and where the property
/// is not set.
pub(super) fn tunable(name: &str, fallback: i64) -> i64 {
    if !PROFILING {
        return fallback;
    }
    let value = property(&format!("debug.azahar.nce_{name}")).filter(|value| !value.is_empty());
    value.map_or(fallback, |value| leading_number(&value, 0))
}

/// The host's processors that can run 32-bit ARM code, a bit each: on some hosts only some can (Snapdragon 8 Gen 1 and 2:
/// not the Cortex-X2/X3 and A715), as the kernel's list says; all of them where it has no such list.
pub fn aarch32_cores() -> u32 {
    static MASK: LazyLock<u32> = LazyLock::new(|| {
        // For profiling builds: a mask to stand for the kernel's list, to try a host whose processors are not all alike on
        // one whose are.
        let forced = tunable("aarch32", -1);
        if forced >= 0 {
            return forced as u32 & all_cores();
        }
        // Linux 5.10 and on as Android has it.
        match std::fs::read_to_string("/sys/devices/system/cpu/aarch32_el0") {
            Ok(list) => parse_core_list(&list) & all_cores(),
            Err(_) => all_cores(),
        }
    });
    *MASK
}

/// For the runner's thread: of the processors that can run 32-bit code, those faster than the slowest of them, a bit each.
/// Where that leaves fewer than two, all that can; 0 (no need to hold the thread anywhere) where those are all of them.
///
/// Not the fastest cluster alone, where that is one processor: a Qualcomm kernel's core control takes an idle prime core
/// out of use, and the kernel then drops for good the affinity of a thread held to it alone ("no longer affine to cpu7"),
/// at the runner's start or after it slept.
pub fn runner_cores() -> u32 {
    let clock = |cpu| {
        let path = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/cpuinfo_max_freq");
        std::fs::read_to_string(path).ok()?.trim().parse().ok()
    };
    choose_cores(all_cores(), aarch32_cores(), &(0..32).map_while(clock).collect::<Vec<_>>())
}

/// `clocks`: the highest clock of each processor in kHz, as far as they are known.
fn choose_cores(all: u32, able: u32, clocks: &[i64]) -> u32 {
    let able_clocks = || clocks.iter().enumerate().filter(|(cpu, _)| able >> cpu & 1 != 0);
    let slowest = able_clocks().map(|(_, clock)| *clock).min().unwrap_or(0);
    let mask = able_clocks().filter(|(_, clock)| **clock > slowest).fold(0u32, |mask, (cpu, _)| mask | 1 << cpu);
    match mask.count_ones() {
        2.. => mask,
        // Where only some can run 32-bit code, the runner is held to those whatever else is known.
        _ if able & all == all => 0,
        _ => able,
    }
}

/// A list of processors as the kernel writes one ("0-3,5"), a bit each; processors from 32 on are left out.
fn parse_core_list(text: &str) -> u32 {
    let line = text.lines().next().unwrap_or("");
    let bounds = line.split(',').map_while(|part| {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        Some((first.trim().parse::<u32>().ok()?, last.trim().parse::<u32>().ok()?))
    });
    bounds.flat_map(|(first, last)| first..=last.min(31)).fold(0, |mask, cpu| mask | 1 << cpu)
}

/// As many as the system has, up to 32.
fn all_cores() -> u32 {
    #[cfg(unix)]
    // SAFETY: no pointers.
    let count = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_CONF) };
    #[cfg(not(unix))]
    let count = 0;
    match count {
        ..=0 => 0,
        1..32 => (1 << count) - 1,
        _ => u32::MAX,
    }
}

#[cfg(all(target_os = "android", target_arch = "aarch64"))]
fn runs_32_bit_code() -> bool {
    let mut value = [0u8; libc::PROP_VALUE_MAX as usize];
    // SAFETY: the buffer has the size that the call asks for.
    unsafe { libc::__system_property_get(c"ro.product.cpu.abilist32".as_ptr(), value.as_mut_ptr().cast()) > 0 }
}
#[cfg(not(all(target_os = "android", target_arch = "aarch64")))]
fn runs_32_bit_code() -> bool {
    false
}

#[cfg(unix)]
pub(super) fn is_executable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes());
    // SAFETY: a C string.
    path.is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::X_OK) } == 0)
}
#[cfg(not(unix))]
pub(super) fn is_executable(_path: &Path) -> bool {
    false
}

#[cfg(unix)]
fn own_library() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut info = std::mem::MaybeUninit::<libc::Dl_info>::zeroed();
    // SAFETY: any address may be asked for, and the name stays as long as the library.
    unsafe {
        let info = (libc::dladdr(runner_path as *const _, info.as_mut_ptr()) != 0).then(|| info.assume_init())?;
        let name = (!info.dli_fname.is_null()).then(|| std::ffi::CStr::from_ptr(info.dli_fname))?;
        Some(std::ffi::OsStr::from_bytes(name.to_bytes()).into())
    }
}
#[cfg(not(unix))]
fn own_library() -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_of_processors() {
        for (text, mask) in [
            ("0-3,5\n", 0b10_1111),
            ("0\n", 1),
            ("4-6", 0b111_0000),
            ("", 0),
            ("\n", 0),
            ("30-40", 0xC000_0000),
            ("40", 0),
            ("1,x,3", 0b10),
            ("1,3-", 0b10),
        ] {
            assert_eq!(parse_core_list(text), mask, "{text:?}");
        }
    }

    #[test]
    fn processors_for_the_runner() {
        // Snapdragon 865: four slow ones, three fast ones and a faster one, all able.
        let sd865 = [1_804_800, 1_804_800, 1_804_800, 1_804_800, 2_419_200, 2_419_200, 2_419_200, 2_841_600];
        assert_eq!(choose_cores(0xFF, 0xFF, &sd865), 0xF0);
        // Snapdragon 8 Gen 2: the slow ones and two of the middle ones.
        let gen2 = [2_016_000, 2_016_000, 2_016_000, 2_803_200, 2_803_200, 2_803_200, 2_803_200, 3_187_200];
        assert_eq!(choose_cores(0xFF, 0b0110_0111, &gen2), 0b0110_0000);
        // A single fast one is not enough to be held to.
        assert_eq!(choose_cores(0xF, 0xF, &[1, 1, 1, 2]), 0);
        assert_eq!(choose_cores(0xF, 0b1011, &[1, 1, 1, 2]), 0b1011);
        // All alike, or nothing known.
        assert_eq!(choose_cores(0xF, 0xF, &[1; 4]), 0);
        assert_eq!(choose_cores(0xF, 0x3, &[]), 0x3);
    }

    #[test]
    fn only_android_wants_it() {
        let settings = Settings { use_native_execution: true, ..Settings::default() };
        assert!(!native_execution_wanted(&settings, Path::new("/no/such/runner")));
        assert_eq!(tunable("no_such_number", 7), 7);
    }
}
