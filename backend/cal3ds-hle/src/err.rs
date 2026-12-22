// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/err. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-b-dsp-err-frd`: Small services: dsp::DSP, err:f, frd:u and frd:a.
//!
//! `err:f`: fatal errors of the guest. They end the emulation: `Hooks::guest_error` gets the report.

use cal3ds_api::{KResult, ResultCode, State, StateError, StateReader, StateWriter};
use cal3ds_common::math::local_unix_seconds;
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;

pub struct Err;
impl Module for Err {
    const NAME: &'static str = "ERR";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "err:f", kind: PortKind::Named, max_sessions: 1, commands: ERR_F }];

    fn create(_: &mut Machine) -> Self {
        Self
    }
}
/// There is nothing to keep.
impl State for Err {
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> {
        Ok(())
    }
}

/// `ErrInfo`, 0x80 bytes. The first 8 words are the same for every type:
///
/// | word | |
/// |---|---|
/// | 0 | type (8 bits), revision high (8) and low (16) |
/// | 1, 2, 3 | result, PC, process id |
/// | 4, 5 | title, low and high |
/// | 6, 7 | title of the application, low and high |
///
/// Then for an exception, from word 8: its type (8 bits), status register, address register, FPEXC, FPINST, FPINST2,
/// r0 to r15, CPSR. For a failure the rest is a message.
type ErrInfo = [u32; 32];
const EXCEPTION: u8 = 3;
const RESULT_FAILURE: u8 = 4;

/// The lines of the report.
fn report(info: &ErrInfo, local_seconds: i64) -> Vec<String> {
    let [head, result, pc, pid, title_low, title_high, app_low, app_high, ..] = *info;
    let kind = head as u8;
    let name = match kind {
        0 => "Generic",
        1 => "Corrupted",
        2 => "CardRemoved",
        EXCEPTION => "Exception",
        RESULT_FAILURE => "ResultFailure",
        5 => "Logged",
        _ => "Unknown Error Type",
    };
    let code = ResultCode(result);
    let mut lines = vec![
        format!("Fatal error type: {name}"),
        format!("PID: 0x{pid:08X}"),
        format!("REV: 0x{:08X}_0x{:08X}", head >> 8 & 0xFF, head >> 16),
        format!("TID: 0x{title_high:08X}_0x{title_low:08X}"),
        format!("AID: 0x{app_high:08X}_0x{app_low:08X}"),
        format!("ADR: 0x{pc:08X}"),
        format!("RSL: 0x{result:08X}"),
        format!("  Level: {}", result >> 27),
        format!("  Summary: {}", result >> 21 & 0x3F),
        format!("  Module: {}", code.module()),
        format!("  Desc: {}", code.description()),
    ];
    match kind {
        EXCEPTION => {
            let [cause, status, address, fpexc, fpinst, fpinst2] = info[8..14].try_into().unwrap();
            let registers = &info[14..30];
            lines.push("ARM Registers:".into());
            lines.extend(registers[..13].iter().enumerate().map(|(n, value)| format!("r{n}=0x{value:08X}")));
            lines
                .extend(["SP", "LR", "PC"].iter().zip(&registers[13..]).map(|(n, value)| format!("{n}=0x{value:08X}")));
            lines.push(format!("CPSR=0x{:08X}", info[30]));
            let (name, details) = match cause as u8 {
                0 => ("Prefetch Abort", vec![("IFSR", status), ("r15", address)]),
                1 => ("Data Abort", vec![("DFSR", status), ("DFAR", address)]),
                2 => ("Undefined Exception", vec![]),
                // The C++ shows FPINST in place of FPEXC.
                3 => {
                    ("Vector Floating Point Exception", vec![("FPEXC", fpexc), ("FINST", fpinst), ("FINST2", fpinst2)])
                }
                _ => ("Unknown Exception Type", vec![]),
            };
            lines.push(format!("EXCEPTION TYPE: {name}"));
            lines.extend(details.iter().map(|(name, value)| format!("{name}: 0x{value:08X}")));
        }
        RESULT_FAILURE => {
            let message: &[u8] = bytemuck::cast_slice(&info[8..]);
            let message = message.split(|byte| *byte == 0).next().unwrap_or_default();
            lines.push(format!("Failure Message: {}", String::from_utf8_lossy(message)));
        }
        0..=5 => {}
        _ => return lines,
    }
    lines.push(format!("Datetime: {}", date_and_time(local_seconds)));
    lines
}

/// `2026/01/31 23:59:59` for seconds since 1970.
fn date_and_time(seconds: i64) -> String {
    // Years that start in March, so that the day of a leap year comes last ("civil_from_days" by Howard Hinnant).
    let (days, time) = (seconds.div_euclid(86400) + 719_468, seconds.rem_euclid(86400));
    let (era, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (day - day / 1460 + day / 36524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let march_month = (5 * day + 2) / 153;
    let day = day - (153 * march_month + 2) / 5 + 1;
    let month = if march_month < 10 { march_month + 3 } else { march_month - 9 };
    let year = year + era * 400 + i64::from(month <= 2);
    format!("{year:04}/{month:02}/{day:02} {:02}:{:02}:{:02}", time / 3600, time / 60 % 60, time % 60)
}

static ERR_F: &[Command<Err>] = &[
    Command { id: 0x0001, name: "ThrowFatalError", run: Some(Err::throw_fatal_error) },
    Command { id: 0x0002, name: "SetUserString", run: None },
];

// Handlers of the table above.
impl Err {
    /// Replies as if nothing was, but the emulation ends after the slice.
    fn throw_fatal_error(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let info: ErrInfo = r.args().raw()?;
        let lines = report(&info, local_unix_seconds());
        for line in &lines {
            log::error!(target: "Service.ERR", "{line}");
        }
        let text = lines.join("\n");
        for hook in m.hooks.guest_error.clone() {
            hook(m, Some(info[1]), &text);
        }
        // So that the run loop sees it soon.
        m.kernel.reschedule = true;
        r.reply_ok();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::testing::Rig;
    use cal3ds_kernel::framework::install;
    use cal3ds_kernel::ipc::header;

    /// Sends the error to the service and gives back what the hook hears.
    fn throw(info: ErrInfo) -> Vec<String> {
        struct Heard(String);
        let mut rig = Rig::new();
        install::<Err>(&mut rig.m);
        rig.m.hooks.guest_error.push(|m, code, text| {
            assert_eq!(code, Some(0xD8E0_07F7));
            m.ext.insert(Heard(text.into()));
        });
        let session = rig.connect("err:f").unwrap();
        let mut command = vec![header(1, 32, 0)];
        assert_eq!(command[0], 0x0001_0800);
        command.extend(info);
        assert_eq!(rig.call(&session, &command)[..2], [header(1, 1, 0), 0]);
        rig.m.ext.get::<Heard>().unwrap().0.lines().map(String::from).collect()
    }
    fn info(kind: u32) -> ErrInfo {
        let mut info = std::array::from_fn(|word| 0xA0_0000 + word as u32);
        info[0] = 0x5678_1200 | kind;
        info[1] = 0xD8E0_07F7;
        info
    }

    #[test]
    fn what_all_errors_have() {
        let lines = throw(info(0));
        let known = [
            "Fatal error type: Generic",
            "PID: 0x00A00003",
            "REV: 0x00000012_0x00005678",
            "TID: 0x00A00005_0x00A00004",
            "AID: 0x00A00007_0x00A00006",
            "ADR: 0x00A00002",
            "RSL: 0xD8E007F7",
            "  Level: 27",
            "  Summary: 7",
            "  Module: 1",
            "  Desc: 1015",
        ];
        assert_eq!(lines[..11], known);
        assert!(lines[11].starts_with("Datetime: ") && lines.len() == 12);
        for (kind, name) in [(1, "Corrupted"), (2, "CardRemoved"), (5, "Logged")] {
            let lines = report(&info(kind), 0);
            assert_eq!((&*lines[0], lines.len()), (&*format!("Fatal error type: {name}"), 12));
        }
        // Without the time, as in the C++.
        assert_eq!(report(&info(6), 0).len(), 11);
    }

    #[test]
    fn exceptions_show_their_registers() {
        let details = |cause: u32| {
            let mut info = info(3);
            info[8] = 0xFFFF_FF00 | cause;
            let lines = report(&info, 0);
            assert_eq!(lines[11..14], ["ARM Registers:", "r0=0x00A0000E", "r1=0x00A0000F"]);
            assert_eq!(
                lines[24..29],
                ["r12=0x00A0001A", "SP=0x00A0001B", "LR=0x00A0001C", "PC=0x00A0001D", "CPSR=0x00A0001E"]
            );
            assert_eq!(lines.last().unwrap(), "Datetime: 1970/01/01 00:00:00");
            lines[29..lines.len() - 1].join(", ")
        };
        assert_eq!(details(0), "EXCEPTION TYPE: Prefetch Abort, IFSR: 0x00A00009, r15: 0x00A0000A");
        assert_eq!(details(1), "EXCEPTION TYPE: Data Abort, DFSR: 0x00A00009, DFAR: 0x00A0000A");
        assert_eq!(details(2), "EXCEPTION TYPE: Undefined Exception");
        let floats = "FPEXC: 0x00A0000B, FINST: 0x00A0000C, FINST2: 0x00A0000D";
        assert_eq!(details(3), format!("EXCEPTION TYPE: Vector Floating Point Exception, {floats}"));
        assert_eq!(details(4), "EXCEPTION TYPE: Unknown Exception Type");
    }

    #[test]
    fn failures_have_a_message() {
        let mut info = info(4);
        bytemuck::cast_slice_mut(&mut info[8..])[..6].copy_from_slice(b"oh no\0");
        assert_eq!(throw(info)[11], "Failure Message: oh no");
        // One that fills its place has no end.
        info[8..].fill(u32::from_le_bytes(*b"long"));
        assert_eq!(throw(info)[11], format!("Failure Message: {}", "long".repeat(24)));
    }

    #[test]
    fn dates() {
        let known = [
            (951_782_400, "2000/02/29 00:00:00"),
            (1_767_225_599, "2025/12/31 23:59:59"),
            (4_107_542_400, "2100/03/01 00:00:00"),
            (-1, "1969/12/31 23:59:59"),
        ];
        for (seconds, text) in known {
            assert_eq!(date_and_time(seconds), text);
        }
    }
}
