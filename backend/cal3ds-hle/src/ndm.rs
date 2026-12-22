// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-c-system-stubs`: news, nim, ndm, mcu and mvd system services.
//!
//! `ndm:u`: which wireless daemons run.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

pub struct Ndm {
    _private: (),
}
impl Module for Ndm {
    const NAME: &'static str = "NDM";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "ndm:u", kind: PortKind::Service, max_sessions: 6, commands: NDM_U },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-c-system-stubs")
    }
}
impl State for Ndm {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-c-system-stubs")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-c-system-stubs")
    }
}

static NDM_U: &[Command<Ndm>] = &[
    Command { id: 0x0001, name: "EnterExclusiveState", run: Some(Ndm::enter_exclusive_state) },
    Command { id: 0x0002, name: "LeaveExclusiveState", run: Some(Ndm::leave_exclusive_state) },
    Command { id: 0x0003, name: "QueryExclusiveMode", run: Some(Ndm::query_exclusive_mode) },
    Command { id: 0x0004, name: "LockState", run: Some(Ndm::lock_state) },
    Command { id: 0x0005, name: "UnlockState", run: Some(Ndm::unlock_state) },
    Command { id: 0x0006, name: "SuspendDaemons", run: Some(Ndm::suspend_daemons) },
    Command { id: 0x0007, name: "ResumeDaemons", run: Some(Ndm::resume_daemons) },
    Command { id: 0x0008, name: "SuspendScheduler", run: Some(Ndm::suspend_scheduler) },
    Command { id: 0x0009, name: "ResumeScheduler", run: Some(Ndm::resume_scheduler) },
    Command { id: 0x000A, name: "GetCurrentState", run: None },
    Command { id: 0x000B, name: "GetTargetState", run: None },
    Command { id: 0x000C, name: "<Stubbed>", run: None },
    Command { id: 0x000D, name: "QueryStatus", run: Some(Ndm::query_status) },
    Command { id: 0x000E, name: "GetDaemonDisableCount", run: Some(Ndm::get_daemon_disable_count) },
    Command { id: 0x000F, name: "GetSchedulerDisableCount", run: Some(Ndm::get_scheduler_disable_count) },
    Command { id: 0x0010, name: "SetScanInterval", run: Some(Ndm::set_scan_interval) },
    Command { id: 0x0011, name: "GetScanInterval", run: Some(Ndm::get_scan_interval) },
    Command { id: 0x0012, name: "SetRetryInterval", run: Some(Ndm::set_retry_interval) },
    Command { id: 0x0013, name: "GetRetryInterval", run: Some(Ndm::get_retry_interval) },
    Command { id: 0x0014, name: "OverrideDefaultDaemons", run: Some(Ndm::override_default_daemons) },
    Command { id: 0x0015, name: "ResetDefaultDaemons", run: Some(Ndm::reset_default_daemons) },
    Command { id: 0x0016, name: "GetDefaultDaemons", run: Some(Ndm::get_default_daemons) },
    Command { id: 0x0017, name: "ClearHalfAwakeMacFilter", run: Some(Ndm::clear_half_awake_mac_filter) },
];

// Handlers of the tables above.
impl Ndm {
    fn enter_exclusive_state(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn leave_exclusive_state(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn query_exclusive_mode(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn lock_state(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn unlock_state(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn suspend_daemons(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn resume_daemons(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn suspend_scheduler(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn resume_scheduler(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn query_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_daemon_disable_count(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_scheduler_disable_count(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_scan_interval(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_scan_interval(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_retry_interval(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_retry_interval(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn override_default_daemons(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn reset_default_daemons(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_default_daemons(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn clear_half_awake_mac_filter(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
}
