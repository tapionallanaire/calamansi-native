// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/nce_host.cpp. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-host`: what the host side of native execution asks of the system. Only Android has it; elsewhere no
//! [`SharedMemory`] can be made, so nothing else here is ever called.

#[cfg(target_os = "android")]
pub use android::*;
#[cfg(not(target_os = "android"))]
pub use elsewhere::*;

/// How a child process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    Signal(i32),
    Exit(i32),
    /// Somebody else has asked, or it is neither.
    Unknown,
}

/// The generic timer, which the runner reads too. (Read as it comes, without waiting for the instructions before it: what
/// is timed with it is far longer than that leaves open, and the wait costs more than the read.)
#[inline]
pub fn timer_now() -> u64 {
    #[cfg(all(target_arch = "aarch64", target_os = "android"))]
    {
        let value: u64;
        // SAFETY: Android lets every program read it.
        unsafe { std::arch::asm!("mrs {}, cntvct_el0", out(reg) value, options(nomem, nostack, preserves_flags)) };
        value
    }
    #[cfg(not(all(target_arch = "aarch64", target_os = "android")))]
    {
        static START: std::sync::LazyLock<std::time::Instant> = std::sync::LazyLock::new(std::time::Instant::now);
        START.elapsed().as_nanos() as u64
    }
}
/// Its ticks a second, if the runner did not have to say so.
pub const TIMER_FREQUENCY: Option<u32> =
    if cfg!(all(target_arch = "aarch64", target_os = "android")) { None } else { Some(1_000_000_000) };

/// `yield`. Not [`std::hint::spin_loop`], which is `isb` on arm64, many times as long: the rounds of the watch are a clock.
#[inline(always)]
pub fn relax() {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: a hint.
    unsafe {
        std::arch::asm!("yield", options(nostack, preserves_flags))
    };
    #[cfg(not(target_arch = "aarch64"))]
    std::hint::spin_loop();
}

/// Rests until the word may have changed: read so that the processor's exclusive monitor watches its line, a wait for an
/// event ends when another processor writes there, or at the latest at the next tick of the kernel's event stream (100 us
/// on arm64). Returns at once if it differs from `seen` already.
#[inline]
pub fn rest_while(word: &std::sync::atomic::AtomicU32, seen: u32) {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: a load of a word that is there, and hints.
    unsafe {
        std::arch::asm!(
            "ldaxr {value:w}, [{word}]",
            "cmp {value:w}, {seen:w}",
            "b.ne 2f",
            "wfe",
            "2:",
            "clrex",
            value = out(reg) _,
            word = in(reg) word.as_ptr(),
            seen = in(reg) seen,
            options(nostack),
        );
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        _ = (word, seen);
        std::hint::spin_loop();
    }
}

/// Ends the wait for an event of every processor that is in one.
#[inline]
pub fn send_event() {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: a hint.
    unsafe {
        std::arch::asm!("sev", options(nostack, preserves_flags))
    };
}

#[cfg(target_os = "android")]
mod android {
    use super::Ended;
    use crate::nce_host::shared::{CONTROL_SIZE, Control, FD_BACKING, FD_CONTROL};
    use libc::{c_char, c_int, c_short, c_void, pid_t, sigset_t};
    use memmap2::{MmapOptions, MmapRaw};
    use std::ffi::CString;
    use std::fs::File;
    use std::io;
    use std::mem::MaybeUninit;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::null_mut;
    use std::sync::atomic::AtomicU32;
    use std::time::Duration;

    // `spawn.h` of Android 9 and later; `libc` has it for other systems only. Both types are pointers there.
    type SpawnHandle = *mut c_void;
    const POSIX_SPAWN_SETSIGDEF: c_short = 4;
    const POSIX_SPAWN_SETSIGMASK: c_short = 8;
    unsafe extern "C" {
        fn posix_spawn(
            pid: *mut pid_t,
            path: *const c_char,
            actions: *const SpawnHandle,
            attributes: *const SpawnHandle,
            argv: *const *mut c_char,
            envp: *const *mut c_char,
        ) -> c_int;
        fn posix_spawn_file_actions_init(actions: *mut SpawnHandle) -> c_int;
        fn posix_spawn_file_actions_destroy(actions: *mut SpawnHandle) -> c_int;
        fn posix_spawn_file_actions_adddup2(actions: *mut SpawnHandle, fd: c_int, new_fd: c_int) -> c_int;
        fn posix_spawnattr_init(attributes: *mut SpawnHandle) -> c_int;
        fn posix_spawnattr_destroy(attributes: *mut SpawnHandle) -> c_int;
        fn posix_spawnattr_setflags(attributes: *mut SpawnHandle, flags: c_short) -> c_int;
        fn posix_spawnattr_setsigmask(attributes: *mut SpawnHandle, mask: *const sigset_t) -> c_int;
        fn posix_spawnattr_setsigdefault(attributes: *mut SpawnHandle, signals: *const sigset_t) -> c_int;
    }

    /// Memory for a [`Control`], all zeros at first, and its descriptor.
    pub struct SharedMemory {
        memory: MmapRaw,
        file: File,
    }

    impl SharedMemory {
        pub fn new() -> io::Result<Self> {
            // By number: the C library has the function only from Android 11 on.
            // SAFETY: the name is a C string.
            let fd = unsafe { libc::syscall(libc::SYS_memfd_create, c"cal3ds-nce".as_ptr(), libc::MFD_CLOEXEC) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: just made, and nobody else's.
            let file = unsafe { File::from_raw_fd(fd as c_int) };
            file.set_len(CONTROL_SIZE as u64)?;
            Ok(Self { memory: MmapOptions::new().len(CONTROL_SIZE).map_raw(&file)?, file })
        }
        pub fn control(&self) -> &Control {
            // SAFETY: mapped as long as `self`, large enough, aligned to a page, and every bit pattern is good. What
            // others write there is written to atomics.
            unsafe { &*self.memory.as_ptr().cast() }
        }
        pub fn fd(&self) -> c_int {
            self.file.as_raw_fd()
        }
    }

    pub fn futex_wake(word: &AtomicU32) {
        // Not `FUTEX_PRIVATE_FLAG`: the other side is another process.
        // SAFETY: the word is there.
        unsafe { libc::syscall(libc::SYS_futex, word.as_ptr(), libc::FUTEX_WAKE, c_int::MAX, 0, 0, 0) };
    }
    pub fn futex_wait(word: &AtomicU32, expected: u32, timeout: Duration) {
        let timeout = libc::timespec { tv_sec: timeout.as_secs() as _, tv_nsec: timeout.subsec_nanos().into() };
        // SAFETY: the word and the time are there.
        unsafe { libc::syscall(libc::SYS_futex, word.as_ptr(), libc::FUTEX_WAIT, expected, &raw const timeout, 0, 0) };
    }

    fn check(error: c_int) -> io::Result<()> {
        if error == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(error)) }
    }

    /// Another descriptor of the same, out of the way of the numbers the runner is to find them at, and closed here on
    /// exec.
    fn moved_up(fd: c_int) -> io::Result<OwnedFd> {
        // SAFETY: a number.
        let moved = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 100) };
        // SAFETY: just made, and nobody else's.
        if moved < 0 { Err(io::Error::last_os_error()) } else { Ok(unsafe { OwnedFd::from_raw_fd(moved) }) }
    }

    /// Starts the runner with its two descriptors, no arguments and an empty environment.
    pub fn spawn(runner: &Path, control: c_int, backing: c_int) -> io::Result<pid_t> {
        let path = CString::new(runner.as_os_str().as_bytes())?;
        let (control, backing) = (moved_up(control)?, moved_up(backing)?);
        let mut pid = -1;
        let (mut actions, mut attributes): (SpawnHandle, SpawnHandle) = (null_mut(), null_mut());
        // SAFETY: each is made before it is used and taken down once, and all strings outlive the call.
        unsafe {
            check(posix_spawn_file_actions_init(&mut actions))?;
            if let Err(error) = check(posix_spawnattr_init(&mut attributes)) {
                posix_spawn_file_actions_destroy(&mut actions);
                return Err(error);
            }
            // The emulator's handlers do not come along; the signals that cannot be caught, and those the C library
            // keeps for itself, cannot be set back and would make the start fail.
            let mut signals = [MaybeUninit::<sigset_t>::zeroed(); 2].map(|set| set.assume_init());
            let [none, caught] = &mut signals;
            libc::sigemptyset(none);
            libc::sigemptyset(caught);
            for signal in (1..32).filter(|signal| ![libc::SIGKILL, libc::SIGSTOP].contains(signal)) {
                libc::sigaddset(caught, signal);
            }
            let argv = [c"cal3ds-nce".as_ptr().cast_mut(), null_mut()];
            let envp = [null_mut()];
            let started = check(posix_spawn_file_actions_adddup2(&mut actions, control.as_raw_fd(), FD_CONTROL))
                .and_then(|()| check(posix_spawn_file_actions_adddup2(&mut actions, backing.as_raw_fd(), FD_BACKING)))
                .and_then(|()| check(posix_spawnattr_setsigmask(&mut attributes, none)))
                .and_then(|()| check(posix_spawnattr_setsigdefault(&mut attributes, caught)))
                .and_then(|()| {
                    let flags = POSIX_SPAWN_SETSIGMASK | POSIX_SPAWN_SETSIGDEF;
                    check(posix_spawnattr_setflags(&mut attributes, flags))
                })
                .and_then(|()| {
                    let (argv, envp) = (argv.as_ptr(), envp.as_ptr());
                    check(posix_spawn(&mut pid, path.as_ptr(), &actions, &attributes, argv, envp))
                });
            posix_spawn_file_actions_destroy(&mut actions);
            posix_spawnattr_destroy(&mut attributes);
            started.map(|()| pid)
        }
    }

    /// Whether the child has ended, and how. With `block`, once it has.
    pub fn wait_for(pid: pid_t, block: bool) -> Option<Ended> {
        let mut status = 0;
        // SAFETY: a number and a place for the answer.
        let found = unsafe { libc::waitpid(pid, &mut status, if block { 0 } else { libc::WNOHANG }) };
        if found == pid {
            return Some(match status {
                _ if libc::WIFSIGNALED(status) => Ended::Signal(libc::WTERMSIG(status)),
                _ if libc::WIFEXITED(status) => Ended::Exit(libc::WEXITSTATUS(status)),
                _ => Ended::Unknown,
            });
        }
        let not_ours = found < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD);
        // SAFETY: signal 0 only asks.
        (not_ours && unsafe { libc::kill(pid, 0) } != 0).then_some(Ended::Unknown)
    }
    pub fn kill(pid: pid_t) {
        // SAFETY: numbers.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    /// The signal that ends a slice, to one thread of the runner.
    pub fn send_preempt(pid: pid_t, thread: u32) {
        // SAFETY: numbers.
        unsafe { libc::syscall(libc::SYS_tgkill, pid, thread as pid_t, libc::SIGUSR2) };
    }
}

#[cfg(not(target_os = "android"))]
mod elsewhere {
    use super::Ended;
    use crate::nce_host::shared::Control;
    use std::convert::Infallible;
    use std::io;
    use std::path::Path;
    use std::sync::atomic::AtomicU32;
    use std::time::Duration;

    pub struct SharedMemory(Infallible);

    impl SharedMemory {
        pub fn new() -> io::Result<Self> {
            Err(io::ErrorKind::Unsupported.into())
        }
        pub fn control(&self) -> &Control {
            match self.0 {}
        }
        pub fn fd(&self) -> i32 {
            match self.0 {}
        }
    }

    pub fn futex_wake(_word: &AtomicU32) {}
    pub fn futex_wait(_word: &AtomicU32, _expected: u32, _timeout: Duration) {}
    pub fn spawn(_runner: &Path, _control: i32, _backing: i32) -> io::Result<i32> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub fn wait_for(_pid: i32, _block: bool) -> Option<Ended> {
        Some(Ended::Unknown)
    }
    pub fn kill(_pid: i32) {}
    pub fn send_preempt(_pid: i32, _thread: u32) {}
}
