// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-gdbstub`: GDB remote stub and 3DS host I/O.
//!
//! GDB over TCP, and file access of a debugged homebrew on the host that debugs it. `CpuEnv::breakpoint` and
//! `CpuEnv::debugging` of the run loop ask it; watchpoints go through `PageTable` pages marked as special.

use cal3ds_api::{ObjId, VAddr};
use std::io;

use crate::system::Backend;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Watch {
    Read,
    Write,
    Access,
}

pub struct GdbStub {
    _private: (),
}

impl GdbStub {
    pub fn listen(port: u16) -> io::Result<Self> {
        todo!("applets-misc-gdbstub")
    }
    pub fn is_connected(&self) -> bool {
        todo!("applets-misc-gdbstub")
    }
    pub fn has_breakpoint(&self, addr: VAddr) -> bool {
        todo!("applets-misc-gdbstub")
    }
    pub fn hits_watchpoint(&self, addr: VAddr, len: u32, access: Watch) -> bool {
        todo!("applets-misc-gdbstub")
    }
    /// Stops the console and tells GDB why.
    pub fn stop(&mut self, signal: i32) {
        todo!("applets-misc-gdbstub")
    }
    pub fn process_exited(&mut self, process: u32) {
        todo!("applets-misc-gdbstub")
    }
    pub fn thread_exited(&mut self, thread: u32) {
        todo!("applets-misc-gdbstub")
    }
    pub fn step_done(&mut self, thread: ObjId) {
        todo!("applets-misc-gdbstub")
    }
    /// `Hooks::debug_io`: the request block of the guest, for a file on the PC that debugs it.
    pub fn set_host_io(&mut self, process: ObjId, request: VAddr) {
        todo!("applets-misc-gdbstub")
    }
}

impl Backend {
    /// Answers what GDB sent. `false` while the console stands still.
    pub(crate) fn poll_gdb(&mut self) -> bool {
        todo!("applets-misc-gdbstub")
    }
}
