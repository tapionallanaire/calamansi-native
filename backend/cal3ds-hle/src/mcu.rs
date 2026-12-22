// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-c-system-stubs`: news, nim, ndm, mcu and mvd system services.
//!
//! `mcu::HWC` and `mcu::RTC`.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

pub struct Mcu {
    _private: (),
}
impl Module for Mcu {
    const NAME: &'static str = "MCU";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "mcu::HWC", kind: PortKind::Service, max_sessions: 1, commands: MCU_HWC },
        Port { name: "mcu::RTC", kind: PortKind::Service, max_sessions: 1, commands: MCU_RTC },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-c-system-stubs")
    }
}
impl State for Mcu {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-c-system-stubs")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-c-system-stubs")
    }
}

static MCU_HWC: &[Command<Mcu>] = &[
    Command { id: 0x0001, name: "ReadRegister", run: None },
    Command { id: 0x0002, name: "WriteRegister", run: None },
    Command { id: 0x0003, name: "GetInfoRegisters", run: None },
    Command { id: 0x0004, name: "GetBatteryVoltage", run: Some(Mcu::get_battery_voltage) },
    Command { id: 0x0005, name: "GetBatteryLevel", run: Some(Mcu::get_battery_level) },
    Command { id: 0x0006, name: "SetPowerLEDPattern", run: None },
    Command { id: 0x0007, name: "SetWifiLEDState", run: None },
    Command { id: 0x0008, name: "SetCameraLEDPattern", run: None },
    Command { id: 0x0009, name: "Set3DLEDState", run: None },
    Command { id: 0x000A, name: "SetInfoLEDPattern", run: Some(Mcu::set_info_led_pattern_hwc) },
    Command { id: 0x000B, name: "GetSoundVolume", run: None },
    Command { id: 0x000C, name: "SetTopScreenFlicker", run: None },
    Command { id: 0x000D, name: "SetBottomScreenFlicker", run: None },
    Command { id: 0x000F, name: "GetRtcTime", run: None },
    Command { id: 0x0010, name: "GetMcuFwVerHigh", run: None },
    Command { id: 0x0011, name: "GetMcuFwVerLow", run: None },
];

static MCU_RTC: &[Command<Mcu>] = &[
    Command { id: 0x003B, name: "SetInfoLEDPattern", run: Some(Mcu::set_info_led_pattern_rtc) },
    Command { id: 0x003C, name: "SetInfoLEDPattern", run: Some(Mcu::set_info_led_pattern_header) },
    Command { id: 0x003D, name: "SetInfoLEDPattern", run: Some(Mcu::get_info_led_status) },
    Command { id: 0x0042, name: "SetBatteryEmptyLEDPattern", run: Some(Mcu::set_battery_empty_led_pattern) },
];

// Handlers of the tables above.
impl Mcu {
    fn get_battery_voltage(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_battery_level(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_info_led_pattern_hwc(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_info_led_pattern_rtc(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_info_led_pattern_header(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_info_led_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_battery_empty_led_pattern(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
}
