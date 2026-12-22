// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-interface-state`: the crash report of a guest program (`exception_handler.cpp`).

use cal3ds_api::{CpuState, VAddr};
use cal3ds_mem::AddressSpace;
use std::fmt::{self, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExceptionType {
    UnmappedRead,
    UnmappedWrite,
    DataAbort,
    PrefetchAbort,
    UndefinedInstruction,
    Break,
}

impl ExceptionType {
    /// What a core stopped for with `Halt::Fault` at `instruction`: a breakpoint instruction or one it cannot run.
    pub fn of_fault(thumb: bool, instruction: u32) -> Self {
        let breakpoint = if thumb {
            // A 32-bit instruction has its first halfword in the high 16 bits.
            instruction & 0xFFFF_FF00 == 0xBE00
        } else {
            // With a condition it is unpredictable, and the C++ lets the recompiler run it conditionally. The condition
            // "never" makes it undefined.
            instruction & 0x0FF0_00F0 == 0x0120_0070 && instruction >> 28 != 15
        };
        if breakpoint { Self::Break } else { Self::UndefinedInstruction }
    }
}

impl fmt::Display for ExceptionType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnmappedRead => "Unmapped Read",
            Self::UnmappedWrite => "Unmapped Write",
            Self::DataAbort => "Data Abort",
            Self::PrefetchAbort => "Prefetch Abort",
            Self::UndefinedInstruction => "Undefined Instruction",
            Self::Break => "Break",
        })
    }
}

/// The thread that ran, for the report.
#[derive(Clone, Copy, Debug)]
pub struct RunningThread<'a> {
    pub name: &'a str,
    pub id: u32,
    /// `None` if the process is gone.
    pub process: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Raised {
    /// The user chose to ignore exceptions: the guest goes on.
    Ignored,
    /// One was reported in this run of the loop already. Leave the slice all the same.
    AlreadyStopped,
    /// Leave the slice, stop emulation and show the report.
    Stop(String),
}

/// Decides whether an exception stops emulation. The run loop owns it.
#[derive(Debug, Default)]
pub struct ExceptionHandler {
    /// "Ignore for this session".
    pub ignore: bool,
    raised: bool,
}

impl ExceptionHandler {
    /// At the start of each run of the loop: the next exception is reported again.
    pub fn begin_run(&mut self) {
        self.raised = false;
    }

    /// Logs the report of the first exception in a run. Call it before the scheduler changes `state`.
    pub fn raise(
        &mut self,
        kind: ExceptionType,
        thread: Option<RunningThread<'_>>,
        state: &CpuState,
        space: &AddressSpace,
    ) -> Raised {
        self.raise_with(kind, thread, state, |addr| space.try_read(VAddr(addr)))
    }

    fn raise_with(
        &mut self,
        kind: ExceptionType,
        thread: Option<RunningThread<'_>>,
        state: &CpuState,
        read: impl Fn(u32) -> Option<u32>,
    ) -> Raised {
        if self.ignore {
            return Raised::Ignored;
        }
        if std::mem::replace(&mut self.raised, true) {
            return Raised::AlreadyStopped;
        }
        let mut report = String::new();
        write_report(&mut report, kind, thread, state, read).expect("a String takes everything");
        log::error!("\n{report}");
        Raised::Stop(report)
    }
}

fn write_report(
    out: &mut String,
    kind: ExceptionType,
    thread: Option<RunningThread<'_>>,
    state: &CpuState,
    read: impl Fn(u32) -> Option<u32>,
) -> fmt::Result {
    if let Some(thread) = thread {
        writeln!(out, "Thread: {} (ID: {})", thread.name, thread.id)?;
        if let Some(process) = thread.process {
            writeln!(out, "Process: {process}")?;
        }
    }
    writeln!(out, "Exception Type: {kind}\n")?;

    let ctx = &state.ctx;
    writeln!(out, "Registers:\n")?;
    write_registers(out, 'R', &ctx.r[..13])?;
    writeln!(out)?;
    writeln!(out, "    SP    0x{:08X}     LR    0x{:08X}     PC    0x{:08X}", ctx.r[13], ctx.r[14], ctx.r[15])?;
    writeln!(out, "    CPSR  0x{:08X}     FPEXC 0x{:08X}     FPSCR 0x{:08X}", ctx.cpsr, ctx.fpexc, ctx.fpscr)?;
    writeln!(out)?;
    write_registers(out, 'S', &ctx.fpr[..32])?;
    writeln!(out)?;

    writeln!(out, "Stack Dump:\n")?;
    for line in (0..256).step_by(16).map(|offset| ctx.r[13].wrapping_add(offset)) {
        write!(out, "    0x{line:08X}:  ")?;
        for addr in (0..16).step_by(4).map(|offset| line.wrapping_add(offset)) {
            match read(addr).map(u32::to_le_bytes) {
                Some([a, b, c, d]) => write!(out, "{a:02X} {b:02X} {c:02X} {d:02X}  ")?,
                None => out.push_str("?? ?? ?? ??  "),
            }
        }
        writeln!(out)?;
    }
    Ok(())
}

/// Three to a line.
fn write_registers(out: &mut String, prefix: char, values: &[u32]) -> fmt::Result {
    for (line, values) in values.chunks(3).enumerate() {
        out.push_str("    ");
        for (i, value) in values.iter().enumerate() {
            write!(out, "{prefix}{:<3}  0x{value:08X}     ", line * 3 + i)?;
        }
        writeln!(out)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> CpuState {
        let mut state = CpuState::default();
        for (i, r) in state.ctx.r.iter_mut().enumerate() {
            *r = 0x1000_0000 + i as u32;
        }
        for (i, r) in state.ctx.fpr.iter_mut().enumerate() {
            *r = 0x2000_0000 + i as u32;
        }
        state.ctx.r[13] = 0xFFFF_FFE0;
        state.ctx.cpsr = 0x6000_0010;
        state.ctx.fpscr = 0x03C0_0000;
        state.ctx.fpexc = 0x4000_0000;
        state
    }

    #[test]
    fn the_report_has_the_layout_of_the_cpp() {
        let thread = RunningThread { name: "main", id: 7, process: Some("game") };
        let read = |addr: u32| (addr != 0xFFFF_FFE4).then_some(0x0403_0201);
        let Raised::Stop(report) =
            ExceptionHandler::default().raise_with(ExceptionType::UnmappedRead, Some(thread), &state(), read)
        else {
            panic!("not reported");
        };
        let lines: Vec<_> = report.lines().collect();
        assert_eq!(
            lines[..5],
            ["Thread: main (ID: 7)", "Process: game", "Exception Type: Unmapped Read", "", "Registers:"]
        );
        assert_eq!(lines[6], "    R0    0x10000000     R1    0x10000001     R2    0x10000002     ");
        assert_eq!(lines[10], "    R12   0x1000000C     ");
        assert_eq!(lines[12], "    SP    0xFFFFFFE0     LR    0x1000000E     PC    0x1000000F");
        assert_eq!(lines[13], "    CPSR  0x60000010     FPEXC 0x40000000     FPSCR 0x03C00000");
        assert_eq!(lines[25], "    S30   0x2000001E     S31   0x2000001F     ");
        assert_eq!(lines[27], "Stack Dump:");
        assert_eq!(lines[29], "    0xFFFFFFE0:  01 02 03 04  ?? ?? ?? ??  01 02 03 04  01 02 03 04  ");
        // The stack pointer may be anything, so the addresses wrap.
        assert!(lines[31].starts_with("    0x00000000:  "));
        assert_eq!(lines.len(), 29 + 16);
    }

    #[test]
    fn one_report_per_run_unless_ignored() {
        let mut handler = ExceptionHandler::default();
        let raise = |handler: &mut ExceptionHandler| handler.raise_with(ExceptionType::Break, None, &state(), |_| None);
        assert!(matches!(raise(&mut handler), Raised::Stop(report) if report.starts_with("Exception Type: Break\n\n")));
        assert_eq!(raise(&mut handler), Raised::AlreadyStopped);
        handler.begin_run();
        assert!(matches!(raise(&mut handler), Raised::Stop(_)));
        handler.ignore = true;
        assert_eq!(raise(&mut handler), Raised::Ignored);
    }

    #[test]
    fn a_fault_is_a_break_only_at_a_breakpoint_instruction() {
        assert_eq!(ExceptionType::of_fault(false, 0xE120_0070), ExceptionType::Break);
        assert_eq!(ExceptionType::of_fault(false, 0xE12F_FF7F), ExceptionType::Break);
        assert_eq!(ExceptionType::of_fault(false, 0x0120_0070), ExceptionType::Break);
        assert_eq!(ExceptionType::of_fault(false, 0xF120_0070), ExceptionType::UndefinedInstruction);
        assert_eq!(ExceptionType::of_fault(false, 0xE7F0_00F0), ExceptionType::UndefinedInstruction);
        assert_eq!(ExceptionType::of_fault(true, 0xBE12), ExceptionType::Break);
        assert_eq!(ExceptionType::of_fault(true, 0xDE00), ExceptionType::UndefinedInstruction);
    }
}
