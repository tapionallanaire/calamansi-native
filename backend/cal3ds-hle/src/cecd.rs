// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-cecd`: CECD (StreetPass).
//!
//! `cecd:u`, `cecd:s` and `cecd:ndm`: StreetPass.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;

pub struct Cecd {
    _private: (),
}
impl Module for Cecd {
    const NAME: &'static str = "CECD";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "cecd:ndm", kind: PortKind::Service, max_sessions: 10, commands: CECD_NDM },
        Port { name: "cecd:s", kind: PortKind::Service, max_sessions: 10, commands: CECD_S },
        Port { name: "cecd:u", kind: PortKind::Service, max_sessions: 10, commands: CECD_U },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-a-cecd")
    }
}
impl State for Cecd {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-a-cecd")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-a-cecd")
    }
}

static CECD_NDM: &[Command<Cecd>] = &[
    Command { id: 0x0001, name: "Initialize", run: None },
    Command { id: 0x0002, name: "Deinitialize", run: None },
    Command { id: 0x0003, name: "ResumeDaemon", run: None },
    Command { id: 0x0004, name: "SuspendDaemon", run: None },
];

static CECD_S: &[Command<Cecd>] = &[
    Command { id: 0x0001, name: "Open", run: Some(Cecd::open) },
    Command { id: 0x0002, name: "Read", run: Some(Cecd::read) },
    Command { id: 0x0003, name: "ReadMessage", run: Some(Cecd::read_message) },
    Command { id: 0x0004, name: "ReadMessageWithHMAC", run: Some(Cecd::read_message_with_hmac) },
    Command { id: 0x0005, name: "Write", run: Some(Cecd::write) },
    Command { id: 0x0006, name: "WriteMessage", run: Some(Cecd::write_message) },
    Command { id: 0x0007, name: "WriteMessageWithHMAC", run: Some(Cecd::write_message_with_hmac) },
    Command { id: 0x0008, name: "Delete", run: Some(Cecd::delete) },
    Command { id: 0x0009, name: "SetData", run: Some(Cecd::set_data) },
    Command { id: 0x000A, name: "ReadData", run: Some(Cecd::read_data) },
    Command { id: 0x000B, name: "Start", run: Some(Cecd::start) },
    Command { id: 0x000C, name: "Stop", run: Some(Cecd::stop) },
    Command { id: 0x000D, name: "GetCecInfoBuffer", run: Some(Cecd::get_cec_info_buffer) },
    Command { id: 0x000E, name: "GetCecdState", run: Some(Cecd::get_cecd_state) },
    Command { id: 0x000F, name: "GetCecInfoEventHandle", run: Some(Cecd::get_cec_info_event_handle) },
    Command { id: 0x0010, name: "GetChangeStateEventHandle", run: Some(Cecd::get_change_state_event_handle) },
    Command { id: 0x0011, name: "OpenAndWrite", run: Some(Cecd::open_and_write) },
    Command { id: 0x0012, name: "OpenAndRead", run: Some(Cecd::open_and_read) },
    Command { id: 0x001E, name: "GetEventLog", run: None },
    Command { id: 0x001F, name: "GetEventLogStart", run: None },
    Command { id: 0x0402, name: "GetCecInfoEventHandleSys", run: Some(Cecd::get_cec_info_event_handle_sys) },
];

static CECD_U: &[Command<Cecd>] = &[
    Command { id: 0x0001, name: "Open", run: Some(Cecd::open) },
    Command { id: 0x0002, name: "Read", run: Some(Cecd::read) },
    Command { id: 0x0003, name: "ReadMessage", run: Some(Cecd::read_message) },
    Command { id: 0x0004, name: "ReadMessageWithHMAC", run: Some(Cecd::read_message_with_hmac) },
    Command { id: 0x0005, name: "Write", run: Some(Cecd::write) },
    Command { id: 0x0006, name: "WriteMessage", run: Some(Cecd::write_message) },
    Command { id: 0x0007, name: "WriteMessageWithHMAC", run: Some(Cecd::write_message_with_hmac) },
    Command { id: 0x0008, name: "Delete", run: Some(Cecd::delete) },
    Command { id: 0x0009, name: "SetData", run: Some(Cecd::set_data) },
    Command { id: 0x000A, name: "ReadData", run: Some(Cecd::read_data) },
    Command { id: 0x000B, name: "Start", run: Some(Cecd::start) },
    Command { id: 0x000C, name: "Stop", run: Some(Cecd::stop) },
    Command { id: 0x000D, name: "GetCecInfoBuffer", run: Some(Cecd::get_cec_info_buffer) },
    Command { id: 0x000E, name: "GetCecdState", run: Some(Cecd::get_cecd_state) },
    Command { id: 0x000F, name: "GetCecInfoEventHandle", run: Some(Cecd::get_cec_info_event_handle) },
    Command { id: 0x0010, name: "GetChangeStateEventHandle", run: Some(Cecd::get_change_state_event_handle) },
    Command { id: 0x0011, name: "OpenAndWrite", run: Some(Cecd::open_and_write) },
    Command { id: 0x0012, name: "OpenAndRead", run: Some(Cecd::open_and_read) },
    Command { id: 0x001E, name: "GetEventLog", run: None },
    Command { id: 0x001F, name: "GetEventLogStart", run: None },
];

// Handlers of the tables above.
impl Cecd {
    fn open(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn read(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn read_message(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn read_message_with_hmac(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn write(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn write_message(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn write_message_with_hmac(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn delete(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn set_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn read_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn start(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn stop(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn get_cec_info_buffer(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn get_cecd_state(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn get_cec_info_event_handle(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn get_change_state_event_handle(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn open_and_write(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn open_and_read(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
    fn get_cec_info_event_handle_sys(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cecd")
    }
}
