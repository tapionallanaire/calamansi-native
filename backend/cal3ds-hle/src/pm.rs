// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/pm. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-d-system`: Small system services: ptm, ps, ssl, pm, pxi, qtm.
//!
//! `pm:app` and `pm:dbg`: the process manager. Of all it does on the console, only the CPU time of the application and
//! holding back a program for the debugger are here.

use cal3ds_api::{
    ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KResult, ResultCode, State, StateError, StateReader,
    StateWriter, code_of,
};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::objects::{LimitCategory, LimitType, ResourceLimit};
use cal3ds_kernel::process::DebugNextProcess;

/// For every limit but the CPU time.
const NOT_IMPLEMENTED: ResultCode = ResultCode::new(
    ErrorDescription::NotImplemented as u32,
    ErrorModule::PM,
    ErrorSummary::InvalidArgument,
    ErrorLevel::Permanent,
);

/// `UpdateResourceLimit` for the CPU time, also for `apt`. A value above the limit changes nothing and is no error.
///
/// Fails if the console's own module runs in place of this one, and so does [`app_cpu_time`].
pub fn set_app_cpu_time(m: &mut Machine, value: u32) -> KResult {
    let limit = app_limit(m)?;
    // Without a sign, so a negative value is above every limit.
    if value <= limit.max[LimitType::CpuTime as usize] as u32 {
        limit.current[LimitType::CpuTime as usize] = value as i32;
        m.kernel.update_core1_app_limit(&mut m.timing);
    }
    Ok(())
}
/// `GetResourceLimit` for the CPU time.
pub fn app_cpu_time(m: &mut Machine) -> KResult<u32> {
    Ok(app_limit(m)?.current[LimitType::CpuTime as usize] as u32)
}
fn app_limit(m: &mut Machine) -> KResult<&mut ResourceLimit> {
    let limit = m.module_id::<Pm>().and_then(|_| m.kernel.limit(LimitCategory::Application));
    limit.and_then(|limit| m.kernel.get_mut(limit)).ok_or_else(|| {
        log::error!(target: "Service.PM", "no pm:app here, or no limits");
        ResultCode::UNKNOWN
    })
}
fn check_is_cpu_time(what: u32) -> KResult {
    if what == LimitType::CpuTime as u32 { Ok(()) } else { Err(NOT_IMPLEMENTED) }
}

pub struct Pm;
impl Module for Pm {
    const NAME: &'static str = "PM";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "pm:app", kind: PortKind::Service, max_sessions: 3, commands: PM_APP },
        Port { name: "pm:dbg", kind: PortKind::Service, max_sessions: 3, commands: PM_DBG },
    ];

    fn create(_: &mut Machine) -> Self {
        Self
    }
}
impl State for Pm {
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> {
        Ok(())
    }
}

static PM_APP: &[Command<Pm>] = &[
    Command { id: 0x0001, name: "LaunchTitle", run: None },
    Command { id: 0x0002, name: "LaunchFIRM", run: None },
    Command { id: 0x0003, name: "TerminateApplication", run: None },
    Command { id: 0x0004, name: "TerminateTitle", run: None },
    Command { id: 0x0005, name: "TerminateProcess", run: None },
    Command { id: 0x0006, name: "PrepareForReboot", run: None },
    Command { id: 0x0007, name: "GetFIRMLaunchParams", run: None },
    Command { id: 0x0008, name: "GetTitleExheaderFlags", run: None },
    Command { id: 0x0009, name: "SetFIRMLaunchParams", run: None },
    Command { id: 0x000A, name: "SetAppResourceLimit", run: Some(Pm::set_app_resource_limit) },
    Command { id: 0x000B, name: "GetAppResourceLimit", run: Some(Pm::get_app_resource_limit) },
    Command { id: 0x000C, name: "UnregisterProcess", run: None },
    Command { id: 0x000D, name: "LaunchTitleUpdate", run: None },
];

static PM_DBG: &[Command<Pm>] = &[
    Command { id: 0x0001, name: "LaunchAppDebug", run: None },
    Command { id: 0x0002, name: "LaunchApp", run: None },
    Command { id: 0x0003, name: "RunQueuedProcess", run: None },
    Command { id: 0x0101, name: "DebugNextApplicationByForce", run: Some(Pm::debug_next_application_by_force) },
];

// Handlers of the tables above.
impl Pm {
    fn set_app_resource_limit(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let [_, what, value] = r.args().raw::<[u32; 3]>()?;
        check_is_cpu_time(what)?;
        set_app_cpu_time(m, value)?;
        r.reply_ok();
        Ok(())
    }
    fn get_app_resource_limit(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let [_, what] = r.args().raw::<[u32; 2]>()?;
        let value = check_is_cpu_time(what).and_then(|()| app_cpu_time(m));
        // An error has the value as well.
        r.reply(code_of(&value), 3, 0).raw(u64::from(value.unwrap_or(0)));
        Ok(())
    }
    /// Not a command of the console.
    fn debug_next_application_by_force(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        // Without a debugger the C++ takes the wish back at the next program and does nothing.
        if r.args().flag()? && m.settings.use_gdbstub {
            m.ext.insert(DebugNextProcess);
        } else {
            m.ext.take::<DebugNextProcess>();
        }
        r.reply_ok();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::testing::Rig;
    use cal3ds_api::Settings;
    use cal3ds_kernel::framework::install;
    use cal3ds_kernel::ipc::header;
    use cal3ds_kernel::objects::Core1Mode;

    const CPU_TIME: u32 = 9;

    #[test]
    fn cpu_time_of_the_application() {
        let mut rig = Rig::new();
        assert_eq!(app_cpu_time(&mut rig.m), Err(ResultCode::UNKNOWN), "without the module");
        install::<Pm>(&mut rig.m);
        app_limit(&mut rig.m).unwrap().max[LimitType::CpuTime as usize] = 80;
        let session = rig.connect("pm:app").unwrap();
        let mut set = |what, value| {
            let reply = rig.call(&session, &[header(0x0A, 5, 0), 0, what, value, 0, 0]);
            assert_eq!(reply[0], 0x000A_0040);
            let result = reply[1];
            let reply = rig.call(&session, &[header(0x0B, 5, 0), 0, what, 7, 7, 7]);
            assert_eq!((reply[0], reply[1], reply[3]), (0x000B_00C0, result, 0));
            (result, reply[2])
        };
        assert_eq!(set(CPU_TIME, 30), (0, 30));
        assert_eq!(set(CPU_TIME, 80), (0, 80));
        // Above the limit, and below zero.
        assert_eq!(set(CPU_TIME, 81), (0, 80));
        assert_eq!(set(CPU_TIME, u32::MAX), (0, 80));
        assert_eq!(set(CPU_TIME, 0), (0, 0));
        for what in [0, 1, 8, 10, u32::MAX] {
            assert_eq!(set(what, 1), (0xD8E0_5BF4, 0));
        }
        assert_eq!(set_app_cpu_time(&mut rig.m, 45), Ok(()));
        assert_eq!(app_cpu_time(&mut rig.m), Ok(45));
    }

    #[test]
    fn cpu_time_makes_core_1_take_turns() {
        let mut rig = Rig::new();
        install::<Pm>(&mut rig.m);
        app_limit(&mut rig.m).unwrap().max[LimitType::CpuTime as usize] = 80;
        rig.m.kernel.set_core1_mode(&mut rig.m.timing, Core1Mode::Multi);
        let session = rig.connect("pm:app").unwrap();
        let mut takes_turns_after = |value| {
            rig.call(&session, &[header(0x0A, 5, 0), 0, CPU_TIME, value, 0, 0]);
            // Core 1 takes in what another core has scheduled for it.
            rig.m.run_events(1);
            rig.m.timing.next_event(1).is_some_and(|(name, _)| name == "Kernel::CpuLimiterMulti::tick_event")
        };
        // What is above the limit leaves it as it was.
        assert_eq!([81, 30, 81, 0].map(&mut takes_turns_after), [false, true, true, false]);
    }

    #[test]
    fn the_next_program_waits_for_the_debugger() {
        let mut rig = Rig::new();
        install::<Pm>(&mut rig.m);
        let session = rig.connect("pm:dbg").unwrap();
        let mut waits_after = |enable| {
            assert_eq!(rig.call(&session, &[header(0x101, 1, 0), enable])[..2], [header(0x101, 1, 0), 0]);
            let waits = rig.m.ext.get::<DebugNextProcess>().is_some();
            rig.m.settings = Settings { use_gdbstub: true, ..Settings::default() }.into();
            waits
        };
        assert!(!waits_after(1), "there is no debugger");
        assert!(waits_after(1));
        assert!(!waits_after(0));
    }
}
