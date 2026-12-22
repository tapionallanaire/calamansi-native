// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-b-hid`: hid:USER and hid:SPVR (pad, touch, motion, input override, run-ahead input).
//!
//! `hid:USER` and `hid:SPVR`: buttons, touch, motion.

use cal3ds_api::host::InputState;
use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;
use cal3ds_net::artic::{Client, UdpStream};
use std::sync::Arc;

/// Buttons of a console that runs the Artic setup, for `hid` and `ir`.
pub struct ArticController {
    pub stream: UdpStream,
}

impl ArticController {
    pub fn open(client: &Arc<Client>) -> Option<Arc<Self>> {
        todo!("svc-b-hid")
    }
    pub fn input(&self) -> Option<InputState> {
        todo!("svc-b-hid")
    }
}

/// Up, down, left and right of a circle pad position.
pub fn stick_directions(x: i16, y: i16) -> [bool; 4] {
    todo!("svc-b-hid")
}

pub struct Hid {
    _private: (),
}
impl Module for Hid {
    const NAME: &'static str = "HID";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "hid:USER", kind: PortKind::Service, max_sessions: 6, commands: HID_USER },
        Port { name: "hid:SPVR", kind: PortKind::Service, max_sessions: 6, commands: HID_SPVR },
    ];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: true, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        todo!("svc-b-hid")
    }
}
impl State for Hid {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-b-hid")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-b-hid")
    }
}
impl Hid {
    /// Buttons held by the RPC server or a test, instead of the player's.
    pub fn set_override(&mut self, pad: Option<u32>) {
        todo!("svc-b-hid")
    }
    pub fn pad(&self) -> u32 {
        todo!("svc-b-hid")
    }
    /// Run-ahead reads the input once and shows the speculative frames that one.
    pub fn sample(&mut self, m: &mut Machine) -> InputState {
        todo!("svc-b-hid")
    }
    pub fn freeze(&mut self, input: Option<InputState>) {
        todo!("svc-b-hid")
    }
    pub fn use_artic_controller(&mut self, controller: Arc<ArticController>) {
        todo!("svc-b-hid")
    }
}

static HID_USER: &[Command<Hid>] = &[
    Command { id: 0x0001, name: "CalibrateTouchScreen", run: None },
    Command { id: 0x0002, name: "UpdateTouchConfig", run: None },
    Command { id: 0x000A, name: "GetIPCHandles", run: Some(Hid::get_ipc_handles) },
    Command { id: 0x000B, name: "StartAnalogStickCalibration", run: None },
    Command { id: 0x000E, name: "GetAnalogStickCalibrateParam", run: None },
    Command { id: 0x0011, name: "EnableAccelerometer", run: Some(Hid::enable_accelerometer) },
    Command { id: 0x0012, name: "DisableAccelerometer", run: Some(Hid::disable_accelerometer) },
    Command { id: 0x0013, name: "EnableGyroscopeLow", run: Some(Hid::enable_gyroscope_low) },
    Command { id: 0x0014, name: "DisableGyroscopeLow", run: Some(Hid::disable_gyroscope_low) },
    Command {
        id: 0x0015,
        name: "GetGyroscopeLowRawToDpsCoefficient",
        run: Some(Hid::get_gyroscope_low_raw_to_dps_coefficient),
    },
    Command { id: 0x0016, name: "GetGyroscopeLowCalibrateParam", run: Some(Hid::get_gyroscope_low_calibrate_param) },
    Command { id: 0x0017, name: "GetSoundVolume", run: Some(Hid::get_sound_volume) },
];

static HID_SPVR: &[Command<Hid>] = &[
    Command { id: 0x0001, name: "CalibrateTouchScreen", run: None },
    Command { id: 0x0002, name: "UpdateTouchConfig", run: None },
    Command { id: 0x000A, name: "GetIPCHandles", run: Some(Hid::get_ipc_handles) },
    Command { id: 0x000B, name: "StartAnalogStickCalibration", run: None },
    Command { id: 0x000E, name: "GetAnalogStickCalibrateParam", run: None },
    Command { id: 0x0011, name: "EnableAccelerometer", run: Some(Hid::enable_accelerometer) },
    Command { id: 0x0012, name: "DisableAccelerometer", run: Some(Hid::disable_accelerometer) },
    Command { id: 0x0013, name: "EnableGyroscopeLow", run: Some(Hid::enable_gyroscope_low) },
    Command { id: 0x0014, name: "DisableGyroscopeLow", run: Some(Hid::disable_gyroscope_low) },
    Command {
        id: 0x0015,
        name: "GetGyroscopeLowRawToDpsCoefficient",
        run: Some(Hid::get_gyroscope_low_raw_to_dps_coefficient),
    },
    Command { id: 0x0016, name: "GetGyroscopeLowCalibrateParam", run: Some(Hid::get_gyroscope_low_calibrate_param) },
    Command { id: 0x0017, name: "GetSoundVolume", run: Some(Hid::get_sound_volume) },
];

// Handlers of the tables above.
impl Hid {
    fn get_ipc_handles(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-hid")
    }
    fn enable_accelerometer(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-hid")
    }
    fn disable_accelerometer(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-hid")
    }
    fn enable_gyroscope_low(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-hid")
    }
    fn disable_gyroscope_low(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-hid")
    }
    fn get_gyroscope_low_raw_to_dps_coefficient(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-hid")
    }
    fn get_gyroscope_low_calibrate_param(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-hid")
    }
    fn get_sound_volume(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-hid")
    }
}
