// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-c-nfc`: nfc:u and nfc:m with amiibo device, file formats and crypto.
//!
//! `nfc:u` and `nfc:m`: amiibo. The device, its formats and its crypto go in the folder `nfc/`.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

pub struct Nfc {
    _private: (),
}
impl Module for Nfc {
    const NAME: &'static str = "NFC";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "nfc:u", kind: PortKind::Service, max_sessions: 1, commands: NFC_U },
        Port { name: "nfc:m", kind: PortKind::Service, max_sessions: 1, commands: NFC_M },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-c-nfc")
    }
}
impl State for Nfc {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-c-nfc")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-c-nfc")
    }
}
impl Nfc {
    /// The host has an amiibo dump on the reader. `false` if the game is not looking for one.
    pub fn put_tag(&mut self, m: &mut Machine, dump: Vec<u8>) -> bool {
        todo!("svc-c-nfc")
    }
    pub fn take_tag(&mut self, m: &mut Machine) {
        todo!("svc-c-nfc")
    }
    pub fn is_searching(&self) -> bool {
        todo!("svc-c-nfc")
    }
    pub fn is_tag_active(&self) -> bool {
        todo!("svc-c-nfc")
    }
}

static NFC_U: &[Command<Nfc>] = &[
    Command { id: 0x0001, name: "Initialize", run: Some(Nfc::initialize) },
    Command { id: 0x0002, name: "Finalize", run: Some(Nfc::finalize) },
    Command { id: 0x0003, name: "Connect", run: Some(Nfc::connect) },
    Command { id: 0x0004, name: "Disconnect", run: Some(Nfc::disconnect) },
    Command { id: 0x0005, name: "StartDetection", run: Some(Nfc::start_detection) },
    Command { id: 0x0006, name: "StopDetection", run: Some(Nfc::stop_detection) },
    Command { id: 0x0007, name: "Mount", run: Some(Nfc::mount) },
    Command { id: 0x0008, name: "Unmount", run: Some(Nfc::unmount) },
    Command { id: 0x0009, name: "Flush", run: Some(Nfc::flush) },
    Command { id: 0x000A, name: "Restore", run: None },
    Command { id: 0x000B, name: "GetActivateEvent", run: Some(Nfc::get_activate_event) },
    Command { id: 0x000C, name: "GetDeactivateEvent", run: Some(Nfc::get_deactivate_event) },
    Command { id: 0x000D, name: "GetStatus", run: Some(Nfc::get_status) },
    Command { id: 0x000E, name: "Unknown0x0E", run: None },
    Command { id: 0x000F, name: "GetTargetConnectionStatus", run: Some(Nfc::get_target_connection_status) },
    Command { id: 0x0010, name: "GetTagInfo2", run: Some(Nfc::get_tag_info2) },
    Command { id: 0x0011, name: "GetTagInfo", run: Some(Nfc::get_tag_info) },
    Command { id: 0x0012, name: "GetConnectResult", run: Some(Nfc::get_connect_result) },
    Command { id: 0x0013, name: "OpenApplicationArea", run: Some(Nfc::open_application_area) },
    Command { id: 0x0014, name: "CreateApplicationArea", run: Some(Nfc::create_application_area) },
    Command { id: 0x0015, name: "ReadApplicationArea", run: Some(Nfc::read_application_area) },
    Command { id: 0x0016, name: "WriteApplicationArea", run: Some(Nfc::write_application_area) },
    Command { id: 0x0017, name: "GetNfpRegisterInfo", run: Some(Nfc::get_nfp_register_info) },
    Command { id: 0x0018, name: "GetNfpCommonInfo", run: Some(Nfc::get_nfp_common_info) },
    Command { id: 0x0019, name: "InitializeCreateInfo", run: Some(Nfc::initialize_create_info) },
    Command { id: 0x001A, name: "MountRom", run: Some(Nfc::mount_rom) },
    Command { id: 0x001B, name: "GetIdentificationBlock", run: Some(Nfc::get_identification_block) },
    Command { id: 0x001C, name: "Unknown0x1C", run: None },
    Command { id: 0x001D, name: "Unknown0x1D", run: None },
    Command { id: 0x001E, name: "Unknown0x1E", run: None },
    Command { id: 0x001F, name: "Unknown0x1F", run: None },
    Command { id: 0x0020, name: "Unknown0x20", run: None },
    Command { id: 0x0021, name: "Unknown0x21", run: None },
    Command { id: 0x0022, name: "Unknown0x22", run: None },
];

static NFC_M: &[Command<Nfc>] = &[
    Command { id: 0x0001, name: "Initialize", run: Some(Nfc::initialize) },
    Command { id: 0x0002, name: "Finalize", run: Some(Nfc::finalize) },
    Command { id: 0x0003, name: "Connect", run: Some(Nfc::connect) },
    Command { id: 0x0004, name: "Disconnect", run: Some(Nfc::disconnect) },
    Command { id: 0x0005, name: "StartDetection", run: Some(Nfc::start_detection) },
    Command { id: 0x0006, name: "StopDetection", run: Some(Nfc::stop_detection) },
    Command { id: 0x0007, name: "Mount", run: Some(Nfc::mount) },
    Command { id: 0x0008, name: "Unmount", run: Some(Nfc::unmount) },
    Command { id: 0x0009, name: "Flush", run: Some(Nfc::flush) },
    Command { id: 0x000A, name: "Restore", run: None },
    Command { id: 0x000B, name: "GetActivateEvent", run: Some(Nfc::get_activate_event) },
    Command { id: 0x000C, name: "GetDeactivateEvent", run: Some(Nfc::get_deactivate_event) },
    Command { id: 0x000D, name: "GetStatus", run: Some(Nfc::get_status) },
    Command { id: 0x000E, name: "Unknown0x0E", run: None },
    Command { id: 0x000F, name: "GetTargetConnectionStatus", run: Some(Nfc::get_target_connection_status) },
    Command { id: 0x0010, name: "GetTagInfo2", run: Some(Nfc::get_tag_info2) },
    Command { id: 0x0011, name: "GetTagInfo", run: Some(Nfc::get_tag_info) },
    Command { id: 0x0012, name: "GetConnectResult", run: Some(Nfc::get_connect_result) },
    Command { id: 0x0013, name: "OpenApplicationArea", run: Some(Nfc::open_application_area) },
    Command { id: 0x0014, name: "CreateApplicationArea", run: Some(Nfc::create_application_area) },
    Command { id: 0x0015, name: "ReadApplicationArea", run: Some(Nfc::read_application_area) },
    Command { id: 0x0016, name: "WriteApplicationArea", run: Some(Nfc::write_application_area) },
    Command { id: 0x0017, name: "GetNfpRegisterInfo", run: Some(Nfc::get_nfp_register_info) },
    Command { id: 0x0018, name: "GetNfpCommonInfo", run: Some(Nfc::get_nfp_common_info) },
    Command { id: 0x0019, name: "InitializeCreateInfo", run: Some(Nfc::initialize_create_info) },
    Command { id: 0x001A, name: "MountRom", run: Some(Nfc::mount_rom) },
    Command { id: 0x001B, name: "GetIdentificationBlock", run: Some(Nfc::get_identification_block) },
    Command { id: 0x0401, name: "Format", run: Some(Nfc::format) },
    Command { id: 0x0402, name: "GetAdminInfo", run: Some(Nfc::get_admin_info) },
    Command { id: 0x0403, name: "GetEmptyRegisterInfo", run: Some(Nfc::get_empty_register_info) },
    Command { id: 0x0404, name: "SetRegisterInfo", run: Some(Nfc::set_register_info) },
    Command { id: 0x0405, name: "DeleteRegisterInfo", run: Some(Nfc::delete_register_info) },
    Command { id: 0x0406, name: "DeleteApplicationArea", run: Some(Nfc::delete_application_area) },
    Command { id: 0x0407, name: "ExistsApplicationArea", run: Some(Nfc::exists_application_area) },
];

// Handlers of the tables above.
impl Nfc {
    fn initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn finalize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn connect(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn disconnect(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn start_detection(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn stop_detection(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn mount(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn unmount(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn flush(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn get_activate_event(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn get_deactivate_event(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn get_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn get_target_connection_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn get_tag_info2(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn get_tag_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn get_connect_result(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn open_application_area(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn create_application_area(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn read_application_area(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn write_application_area(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn get_nfp_register_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn get_nfp_common_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn initialize_create_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn mount_rom(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn get_identification_block(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn format(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn get_admin_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn get_empty_register_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn set_register_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn delete_register_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn delete_application_area(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
    fn exists_application_area(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nfc")
    }
}
