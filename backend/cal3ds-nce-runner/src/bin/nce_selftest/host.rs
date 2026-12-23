// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-nce-runner`: the least of the emulator's side that the test needs, written from the rules in `shared`
//! alone.

use super::shared::*;
use std::ffi::{c_char, c_int, c_long, c_void};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicU32, Ordering::*};
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn mmap(at: *mut c_void, length: usize, protection: c_int, flags: c_int, fd: c_int, offset: i64) -> *mut c_void;
    fn dup2(from: c_int, to: c_int) -> c_int;
    fn fcntl(fd: c_int, command: c_int, ...) -> c_int;
}

const SYS_FUTEX: c_long = 98;
const SYS_TGKILL: c_long = 131;
const SYS_MEMFD_CREATE: c_long = 279;
const FUTEX_WAKE: c_int = 1;
const F_DUPFD_CLOEXEC: c_int = 1030;
const SIGUSR2: c_int = 12;

/// Memory both processes see
pub struct Shared {
    file: File,
    pub at: *mut u8,
}

impl Shared {
    pub fn new(size: usize) -> Self {
        // (out of the way of the numbers the runner is to find them at, and closed on exec)
        let file = unsafe {
            let low = File::from_raw_fd(syscall(SYS_MEMFD_CREATE, c"nce-test".as_ptr() as *const c_char, 1) as c_int);
            File::from_raw_fd(fcntl(low.as_raw_fd(), F_DUPFD_CLOEXEC, 100))
        };
        file.set_len(size as u64).unwrap();
        let at = unsafe { mmap(std::ptr::null_mut(), size, 3, 1, file.as_raw_fd(), 0) };
        assert_ne!(at as isize, -1);
        Self { file, at: at.cast() }
    }

    pub fn write<T: Copy>(&self, offset: u32, value: T) {
        unsafe { self.at.add(offset as usize).cast::<T>().write_unaligned(value) }
    }

    pub fn read<T: Copy>(&self, offset: u32) -> T {
        unsafe { self.at.add(offset as usize).cast::<T>().read_unaligned() }
    }

    pub fn put(&self, offset: u32, words: &[u32]) {
        for (at, &word) in (offset..).step_by(4).zip(words) {
            self.write(at, word);
        }
    }
}

/// What the runner answers calls from
#[derive(Default, Clone, Copy)]
pub struct Answers {
    pub current_thread_id: u32,
    pub handles_usable: bool,
    pub tick_base: u64,
    pub ticks_per_count_q16: u32,
    pub ticks_per_cycle_q16: u32,
}

#[derive(Default, Debug)]
pub struct Stop {
    pub dead: bool,
    pub reason: u32,
    pub arg: u32,
    pub via_stub: bool,
    pub fpscr: u32,
    pub took: Duration,
}

pub struct Host {
    child: Child,
    memory: Shared,
    status: Option<ExitStatus>,
    clock: u64,
    /// Multiplies the time every run gets: an emulated processor is slow
    pub patience: u32,
}

impl Host {
    /// Starts the runner; `set` fills in what a test has of its own.
    pub fn start(path: &str, backing: &Shared, set: impl FnOnce(&Control)) -> Result<Self, String> {
        let memory = Shared::new(CONTROL_SIZE);
        let fds = [(memory.file.as_raw_fd(), FD_CONTROL), (backing.file.as_raw_fd(), FD_BACKING)];
        let control = unsafe { &*memory.at.cast::<Control>() };
        control.magic.store(MAGIC, Relaxed);
        control.version.store(VERSION, Relaxed);
        control.num_cores.store(2, Relaxed);
        set(control);
        let mut command = Command::new(path);
        command.env_clear();
        unsafe {
            command.pre_exec(move || {
                for (from, to) in fds {
                    if dup2(from, to) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let child = command.spawn().map_err(|e| e.to_string())?;
        let mut host = Self { child, memory, status: None, clock: 0, patience: 1 };
        let until = Instant::now() + Duration::from_secs(20);
        while host.control().runner_state.load(SeqCst) == runner_state::STARTING
            && host.alive()
            && Instant::now() < until
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        if host.control().runner_state.load(SeqCst) != runner_state::READY {
            std::thread::sleep(Duration::from_millis(100));
            host.alive();
            return Err(format!("not ready: {} ({:?})", host.message(), host.status));
        }
        Ok(host)
    }

    /// (the memory is never unmapped)
    pub fn control(&self) -> &'static Control {
        unsafe { &*self.memory.at.cast::<Control>() }
    }

    pub fn core(&self, index: usize) -> &'static Core {
        &self.control().cores[index]
    }

    pub fn message(&self) -> String {
        let bytes: Vec<u8> = self.control().message.iter().map(|b| b.load(Relaxed)).take_while(|&b| b != 0).collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub fn alive(&mut self) -> bool {
        if self.status.is_none() {
            self.status = self.child.try_wait().unwrap();
        }
        self.status.is_none()
    }

    /// How the runner ended, which it is about to
    pub fn end(&mut self) -> ExitStatus {
        self.child.wait().unwrap()
    }

    /// As a crash of the runner would
    pub fn kill(&mut self) {
        self.child.kill().unwrap();
    }

    fn wake(&self, word: &AtomicU32) {
        unsafe { syscall(SYS_FUTEX, word.as_ptr(), FUTEX_WAKE, c_int::MAX, 0usize, 0usize, 0) };
        #[cfg(target_arch = "aarch64")]
        unsafe {
            std::arch::asm!("sev")
        };
    }

    pub fn run(&mut self, index: usize, ms: u64, answers: Answers) -> Stop {
        let hand = &self.control().hand;
        hand.current_thread_id.store(answers.current_thread_id, Relaxed);
        hand.thread_handles_usable.store(answers.handles_usable.into(), Relaxed);
        hand.tick_base.store(answers.tick_base, Relaxed);
        hand.ticks_per_count_q16.store(answers.ticks_per_count_q16, Relaxed);
        hand.ticks_per_cycle_q16.store(answers.ticks_per_cycle_q16, Relaxed);
        hand.command_at.store(self.clock, Relaxed);
        hand.core.store(index as u32, Relaxed);
        let command = hand.command.load(Relaxed).wrapping_add(1);
        hand.command.store(command, SeqCst);
        self.wake(&hand.command);
        let start = Instant::now();
        let mut signal_at = Duration::from_millis(ms) * self.patience;
        let mut clock = self.clock;
        while hand.status.load(Acquire) != command {
            clock += 1;
            hand.clock.store(clock, Relaxed);
            std::hint::spin_loop();
            if clock % 64 != 0 || start.elapsed() < signal_at {
                continue;
            }
            // (again until it stops: the signal is lost where it meets the runner answering a call itself)
            signal_at = start.elapsed() + Duration::from_micros(30) * self.patience;
            hand.preempt_command.store(command, SeqCst);
            let thread = hand.thread_id.load(Relaxed) as c_int;
            unsafe { syscall(SYS_TGKILL, self.child.id() as c_int, thread, SIGUSR2) };
            if self.status.is_some() || self.child.try_wait().unwrap().is_some() {
                return Stop { dead: true, ..Stop::default() };
            }
        }
        let stop = Stop {
            dead: false,
            reason: hand.stop_reason.load(Relaxed),
            arg: hand.stop_arg.load(Relaxed),
            via_stub: hand.stopped_in_stub.load(Relaxed) != 0,
            fpscr: hand.stop_fpscr.load(Relaxed),
            took: start.elapsed(),
        };
        self.clock = clock;
        stop
    }

    /// Sends changes of the address space, `[kind, address, length, backing_offset, flags]` each. Returns whether
    /// all were made.
    pub fn change(&mut self, ops: &[[u32; 5]]) -> bool {
        let control = self.control();
        let failed = control.ops_failed.load(Relaxed);
        for (to, &[kind, address, length, backing_offset, flags]) in control.ops.iter().zip(ops) {
            to.kind.store(kind, Relaxed);
            to.address.store(address, Relaxed);
            to.length.store(length, Relaxed);
            to.backing_offset.store(backing_offset, Relaxed);
            to.flags.store(flags, Relaxed);
        }
        control.ops_count.store(ops.len() as u32, Relaxed);
        let request = control.ops_request.load(Relaxed).wrapping_add(1);
        control.ops_request.store(request, SeqCst);
        self.wake(&control.ops_request);
        while self.control().ops_done.load(SeqCst) != request {
            if !self.alive() {
                return false;
            }
            std::thread::yield_now();
        }
        self.control().ops_failed.load(Relaxed) == failed
    }

    pub fn map(&mut self, address: u32, backing_offset: u32, length: u32, writable: bool) -> bool {
        self.change(&[[op::MAP, address, length, backing_offset, writable.into()]])
    }

    pub fn unmap(&mut self, address: u32, length: u32) -> bool {
        self.change(&[[op::UNMAP, address, length, 0, 0]])
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
