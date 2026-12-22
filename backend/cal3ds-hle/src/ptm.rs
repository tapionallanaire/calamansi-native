// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-d-system`: Small system services: ptm, ps, ssl, pm, pxi, qtm.
//!
//! `ptm:*`: battery, steps, play coins, power.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;
use cal3ds_common::files::UserDirs;

pub fn play_coins(dirs: &UserDirs) -> u16 {
    todo!("svc-d-system")
}
pub fn set_play_coins(dirs: &UserDirs, coins: u16) {
    todo!("svc-d-system")
}

pub struct Ptm {
    _private: (),
}
impl Module for Ptm {
    const NAME: &'static str = "PTM";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "ptm:gets", kind: PortKind::Service, max_sessions: 26, commands: PTM_GETS },
        Port { name: "ptm:play", kind: PortKind::Service, max_sessions: 26, commands: PTM_PLAY },
        Port { name: "ptm:s", kind: PortKind::Service, max_sessions: 26, commands: PTM_SYSM },
        Port { name: "ptm:sysm", kind: PortKind::Service, max_sessions: 26, commands: PTM_SYSM },
        Port { name: "ptm:sets", kind: PortKind::Service, max_sessions: 1, commands: PTM_SETS },
        Port { name: "ptm:u", kind: PortKind::Service, max_sessions: 26, commands: PTM_U },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-d-system")
    }
}
impl State for Ptm {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-d-system")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-d-system")
    }
}

static PTM_GETS: &[Command<Ptm>] = &[
    Command { id: 0x0001, name: "RegisterAlarmClient", run: None },
    Command { id: 0x0002, name: "SetRtcAlarm", run: None },
    Command { id: 0x0003, name: "GetRtcAlarm", run: None },
    Command { id: 0x0004, name: "CancelRtcAlarm", run: None },
    Command { id: 0x0005, name: "GetAdapterState", run: Some(Ptm::get_adapter_state) },
    Command { id: 0x0006, name: "GetShellState", run: Some(Ptm::get_shell_state) },
    Command { id: 0x0007, name: "GetBatteryLevel", run: Some(Ptm::get_battery_level) },
    Command { id: 0x0008, name: "GetBatteryChargeState", run: Some(Ptm::get_battery_charge_state) },
    Command { id: 0x0009, name: "GetPedometerState", run: None },
    Command { id: 0x000A, name: "GetStepHistoryEntry", run: None },
    Command { id: 0x000B, name: "GetStepHistory", run: Some(Ptm::get_step_history) },
    Command { id: 0x000C, name: "GetTotalStepCount", run: Some(Ptm::get_total_step_count) },
    Command { id: 0x000D, name: "SetPedometerRecordingMode", run: None },
    Command { id: 0x000E, name: "GetPedometerRecordingMode", run: None },
    Command { id: 0x000F, name: "GetStepHistoryAll", run: None },
    Command { id: 0x0401, name: "GetSystemTime", run: Some(Ptm::get_system_time) },
];

static PTM_PLAY: &[Command<Ptm>] = &[
    Command { id: 0x0001, name: "RegisterAlarmClient", run: None },
    Command { id: 0x0002, name: "SetRtcAlarm", run: None },
    Command { id: 0x0003, name: "GetRtcAlarm", run: None },
    Command { id: 0x0004, name: "CancelRtcAlarm", run: None },
    Command { id: 0x0005, name: "GetAdapterState", run: Some(Ptm::get_adapter_state) },
    Command { id: 0x0006, name: "GetShellState", run: Some(Ptm::get_shell_state) },
    Command { id: 0x0007, name: "GetBatteryLevel", run: Some(Ptm::get_battery_level) },
    Command { id: 0x0008, name: "GetBatteryChargeState", run: Some(Ptm::get_battery_charge_state) },
    Command { id: 0x0009, name: "GetPedometerState", run: None },
    Command { id: 0x000A, name: "GetStepHistoryEntry", run: None },
    Command { id: 0x000B, name: "GetStepHistory", run: Some(Ptm::get_step_history) },
    Command { id: 0x000C, name: "GetTotalStepCount", run: Some(Ptm::get_total_step_count) },
    Command { id: 0x000D, name: "SetPedometerRecordingMode", run: None },
    Command { id: 0x000E, name: "GetPedometerRecordingMode", run: None },
    Command { id: 0x000F, name: "GetStepHistoryAll", run: None },
    Command { id: 0x0807, name: "GetPlayHistory", run: None },
    Command { id: 0x0808, name: "GetPlayHistoryStart", run: None },
    Command { id: 0x0809, name: "GetPlayHistoryLength", run: None },
    Command { id: 0x080B, name: "CalcPlayHistoryStart", run: None },
];

static PTM_SYSM: &[Command<Ptm>] = &[
    Command { id: 0x0001, name: "RegisterAlarmClient", run: None },
    Command { id: 0x0002, name: "SetRtcAlarm", run: None },
    Command { id: 0x0003, name: "GetRtcAlarm", run: None },
    Command { id: 0x0004, name: "CancelRtcAlarm", run: None },
    Command { id: 0x0005, name: "GetAdapterState", run: Some(Ptm::get_adapter_state) },
    Command { id: 0x0006, name: "GetShellState", run: Some(Ptm::get_shell_state) },
    Command { id: 0x0007, name: "GetBatteryLevel", run: Some(Ptm::get_battery_level) },
    Command { id: 0x0008, name: "GetBatteryChargeState", run: Some(Ptm::get_battery_charge_state) },
    Command { id: 0x0009, name: "GetPedometerState", run: None },
    Command { id: 0x000A, name: "GetStepHistoryEntry", run: None },
    Command { id: 0x000B, name: "GetStepHistory", run: Some(Ptm::get_step_history) },
    Command { id: 0x000C, name: "GetTotalStepCount", run: Some(Ptm::get_total_step_count) },
    Command { id: 0x000D, name: "SetPedometerRecordingMode", run: None },
    Command { id: 0x000E, name: "GetPedometerRecordingMode", run: None },
    Command { id: 0x000F, name: "GetStepHistoryAll", run: None },
    Command { id: 0x0401, name: "SetRtcAlarmEx", run: None },
    Command { id: 0x0402, name: "ReplySleepQuery", run: None },
    Command { id: 0x0403, name: "NotifySleepPreparationComplete", run: None },
    Command { id: 0x0404, name: "SetWakeupTrigger", run: None },
    Command { id: 0x0405, name: "GetAwakeReason", run: None },
    Command { id: 0x0406, name: "RequestSleep", run: None },
    Command { id: 0x0407, name: "ShutdownAsync", run: None },
    Command { id: 0x0408, name: "Awake", run: None },
    Command { id: 0x0409, name: "RebootAsync", run: None },
    Command { id: 0x040A, name: "CheckNew3DS", run: Some(Ptm::check_new3_ds) },
    Command { id: 0x0801, name: "SetInfoLEDPattern", run: Some(Ptm::set_info_led_pattern) },
    Command { id: 0x0802, name: "SetInfoLEDPatternHeader", run: Some(Ptm::set_info_led_pattern_header) },
    Command { id: 0x0803, name: "GetInfoLEDStatus", run: Some(Ptm::get_info_led_status) },
    Command { id: 0x0804, name: "SetBatteryEmptyLEDPattern", run: Some(Ptm::set_battery_empty_led_pattern) },
    Command { id: 0x0805, name: "ClearStepHistory", run: None },
    Command { id: 0x0806, name: "SetStepHistory", run: None },
    Command { id: 0x0807, name: "GetPlayHistory", run: None },
    Command { id: 0x0808, name: "GetPlayHistoryStart", run: None },
    Command { id: 0x0809, name: "GetPlayHistoryLength", run: None },
    Command { id: 0x080A, name: "ClearPlayHistory", run: None },
    Command { id: 0x080B, name: "CalcPlayHistoryStart", run: None },
    Command { id: 0x080C, name: "SetUserTime", run: None },
    Command { id: 0x080D, name: "InvalidateSystemTime", run: None },
    Command { id: 0x080E, name: "NotifyPlayEvent", run: None },
    Command { id: 0x080F, name: "GetSoftwareClosedFlag", run: Some(Ptm::get_software_closed_flag) },
    Command { id: 0x0810, name: "ClearSoftwareClosedFlag", run: None },
    Command { id: 0x0811, name: "GetShellState", run: Some(Ptm::get_shell_state) },
    Command { id: 0x0812, name: "IsShutdownByBatteryEmpty", run: None },
    Command { id: 0x0813, name: "FormatSavedata", run: None },
    Command { id: 0x0814, name: "GetLegacyJumpProhibitedFlag", run: None },
    Command { id: 0x0818, name: "ConfigureNew3DSCPU", run: None },
];

static PTM_SETS: &[Command<Ptm>] = &[
    Command { id: 0x0001, name: "SetSystemTime", run: None },
];

static PTM_U: &[Command<Ptm>] = &[
    Command { id: 0x0001, name: "RegisterAlarmClient", run: None },
    Command { id: 0x0002, name: "SetRtcAlarm", run: None },
    Command { id: 0x0003, name: "GetRtcAlarm", run: None },
    Command { id: 0x0004, name: "CancelRtcAlarm", run: None },
    Command { id: 0x0005, name: "GetAdapterState", run: Some(Ptm::get_adapter_state) },
    Command { id: 0x0006, name: "GetShellState", run: Some(Ptm::get_shell_state) },
    Command { id: 0x0007, name: "GetBatteryLevel", run: Some(Ptm::get_battery_level) },
    Command { id: 0x0008, name: "GetBatteryChargeState", run: Some(Ptm::get_battery_charge_state) },
    Command { id: 0x0009, name: "GetPedometerState", run: Some(Ptm::get_pedometer_state) },
    Command { id: 0x000A, name: "GetStepHistoryEntry", run: None },
    Command { id: 0x000B, name: "GetStepHistory", run: Some(Ptm::get_step_history) },
    Command { id: 0x000C, name: "GetTotalStepCount", run: Some(Ptm::get_total_step_count) },
    Command { id: 0x000D, name: "SetPedometerRecordingMode", run: None },
    Command { id: 0x000E, name: "GetPedometerRecordingMode", run: None },
    Command { id: 0x000F, name: "GetStepHistoryAll", run: None },
];

// Handlers of the tables above.
impl Ptm {
    fn get_adapter_state(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn get_shell_state(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn get_battery_level(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn get_battery_charge_state(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn get_step_history(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn get_total_step_count(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn get_system_time(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn check_new3_ds(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn set_info_led_pattern(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn set_info_led_pattern_header(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn get_info_led_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn set_battery_empty_led_pattern(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn get_software_closed_flag(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn get_pedometer_state(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
}
