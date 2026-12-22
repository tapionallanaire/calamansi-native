// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/nfc. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-c-nfc`: nfc:u and nfc:m with amiibo device, file formats and crypto.
//!
//! `nfc:u` and `nfc:m`: amiibo. `nfc/device.rs` is the reader with the tag on it, `nfc/tag.rs` what is on a tag.

mod device;
mod tag;
#[cfg(test)]
mod tests;

pub use device::WrittenTag;

use bytemuck::Zeroable;
use cal3ds_api::code_of;
use cal3ds_api::{KResult, ResultCode, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use device::{Device, DeviceState, INVALID_ARGUMENT_VALUE, INVALID_OPERATION, Source};
use std::path::{Path, PathBuf};
use tag::{AdminInfo, CommonInfo, ModelInfo, RegisterInfo, TagInfo, TagInfo2};

/// What the game opened the service for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
enum Mode {
    #[default]
    NotInitialized = 0,
    Ntag = 1,
    Amiibo = 2,
    /// Not implemented: the commands do nothing.
    TrainTag = 3,
}
impl Mode {
    fn of(raw: u8) -> Option<Self> {
        [Self::NotInitialized, Self::Ntag, Self::Amiibo, Self::TrainTag].into_iter().find(|mode| *mode as u8 == raw)
    }
}

pub struct Nfc {
    mode: Mode,
    device: Device,
}
impl Module for Nfc {
    const NAME: &'static str = "NFC";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "nfc:u", kind: PortKind::Service, max_sessions: 1, commands: NFC_U },
        Port { name: "nfc:m", kind: PortKind::Service, max_sessions: 1, commands: NFC_M },
    ];

    fn create(m: &mut Machine) -> Self {
        Self { mode: Mode::NotInitialized, device: Device::new(m) }
    }
}
impl State for Nfc {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"NFC ", 1, |w| {
            w.pod(&(self.mode as u8));
            self.device.save(w);
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"NFC ", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            self.mode = Mode::of(r.pod()?).ok_or(StateError::Invalid("unknown mode of nfc"))?;
            self.device.load(r)
        })
    }
}

/// For the host, on the emulation thread.
impl Nfc {
    /// The host has an amiibo dump on the reader. `false` if the game is not looking for one.
    ///
    /// What the game writes on it is left in [`Machine::ext`] as [`WrittenTag`]. A dump that is a file is better given
    /// to [`put_tag_file`](Self::put_tag_file).
    pub fn put_tag(&mut self, m: &mut Machine, dump: Vec<u8>) -> bool {
        self.device.put(m, Source::Memory(dump))
    }
    /// The same with a dump in a file, of the host or `content://`, which is written when the game writes on the tag.
    /// `false` also if there are no 540 bytes in it.
    pub fn put_tag_file(&mut self, m: &mut Machine, path: &Path) -> bool {
        self.device.put(m, Source::File(PathBuf::from(path)))
    }
    pub fn take_tag(&mut self, m: &mut Machine) {
        self.device.take(m);
    }
    pub fn is_searching(&self) -> bool {
        self.device.state() == DeviceState::SearchingForTag
    }
    pub fn is_tag_active(&self) -> bool {
        self.device.has_tag()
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

// Handlers of the tables above. Most commands about the tag also start the time anew after which it is taken away.
impl Nfc {
    fn is_train(&self) -> bool {
        let train = self.mode == Mode::TrainTag;
        if train {
            log::error!(target: "Service.NFC", "CommunicationMode TrainTag not implemented");
        }
        train
    }
    fn require_amiibo(&self) -> KResult {
        if self.mode == Mode::Amiibo { Ok(()) } else { Err(INVALID_OPERATION) }
    }

    /// Mode.
    fn initialize(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let raw: u8 = r.args().raw()?;
        log::info!(target: "Service.NFC", "Initialize called, communication_mode={raw}");
        if self.mode != Mode::NotInitialized {
            return Err(INVALID_OPERATION);
        }
        let mode = Mode::of(raw).filter(|mode| *mode != Mode::NotInitialized).ok_or(INVALID_ARGUMENT_VALUE)?;
        self.mode = mode;
        if !self.is_train() {
            self.device.initialize();
        }
        r.reply_ok();
        Ok(())
    }
    /// Mode, which has to be the one it was opened for.
    fn finalize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let raw: u8 = r.args().raw()?;
        log::info!(target: "Service.NFC", "Finalize called, communication_mode={raw}");
        if self.mode as u8 != raw {
            return Err(INVALID_OPERATION);
        }
        if self.mode == Mode::NotInitialized {
            return Err(INVALID_ARGUMENT_VALUE);
        }
        if !self.is_train() {
            self.device.finalize(m);
        }
        self.mode = Mode::NotInitialized;
        r.reply_ok();
        Ok(())
    }
    fn connect(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        if !self.is_train() {
            self.device.start_communication()?;
        }
        r.reply_ok();
        Ok(())
    }
    fn disconnect(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        if !self.is_train() {
            self.device.stop_communication()?;
        }
        r.reply_ok();
        Ok(())
    }
    /// 16 bits that probably say which protocols to look for.
    fn start_detection(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let protocols: u16 = r.args().raw()?;
        log::info!(target: "Service.NFC", "StartDetection called, in_val={protocols:04x}");
        match self.mode {
            Mode::Ntag | Mode::Amiibo => self.device.start_detection(m)?,
            // Another error than that of the other commands.
            Mode::NotInitialized | Mode::TrainTag => return Err(INVALID_ARGUMENT_VALUE),
        }
        r.reply_ok();
        Ok(())
    }
    fn stop_detection(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        match self.mode {
            Mode::NotInitialized => return Err(INVALID_OPERATION),
            _ if self.is_train() => {}
            _ => self.device.stop_detection(m)?,
        }
        r.reply_ok();
        Ok(())
    }
    fn mount(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.device.restart_removal(m);
        self.mount_as(DeviceState::TagMounted, r)
    }
    /// Only for what cannot be written: `GetIdentificationBlock`.
    fn mount_rom(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.mount_as(DeviceState::TagPartiallyMounted, r)
    }
    fn mount_as(&mut self, state: DeviceState, r: &mut Request) -> KResult {
        match self.mode {
            Mode::Ntag | Mode::Amiibo => self.device.mount(state)?,
            Mode::NotInitialized | Mode::TrainTag => return Err(INVALID_OPERATION),
        }
        r.reply_ok();
        Ok(())
    }
    fn unmount(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        match self.mode {
            Mode::Ntag | Mode::Amiibo => self.device.unmount()?,
            Mode::NotInitialized | Mode::TrainTag => return Err(INVALID_OPERATION),
        }
        r.reply_ok();
        Ok(())
    }
    fn flush(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        match self.mode {
            Mode::Ntag => log::error!(target: "Service.NFC", "CommunicationMode Ntag not implemented"),
            Mode::Amiibo => self.device.flush(m)?,
            Mode::NotInitialized | Mode::TrainTag => return Err(INVALID_OPERATION),
        }
        r.reply_ok();
        Ok(())
    }
    /// A tag was put on the reader.
    fn get_activate_event(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        if self.is_train() {
            return Err(INVALID_OPERATION);
        }
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&self.device.in_range);
        Ok(())
    }
    /// It was taken away.
    fn get_deactivate_event(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        if self.is_train() {
            return Err(INVALID_OPERATION);
        }
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&self.device.out_of_range);
        Ok(())
    }
    fn get_status(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let state = if self.is_train() { DeviceState::NotInitialized } else { self.device.state() };
        r.reply(ResultCode::SUCCESS, 2, 0).raw(state as u32);
        Ok(())
    }
    fn get_target_connection_status(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        const IDLE: u32 = 0;
        const INITIALIZED: u32 = 2;
        let connected = !self.is_train() && self.device.is_communicating();
        r.reply(ResultCode::SUCCESS, 2, 0).raw(if connected { INITIALIZED } else { IDLE });
        Ok(())
    }
    fn get_tag_info2(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.device.restart_removal(m);
        let info = if self.is_train() { TagInfo2::zeroed() } else { self.device.tag_info2() };
        r.reply(ResultCode::SUCCESS, 25, 0).raw(info);
        Ok(())
    }
    /// An error comes with the information as well, all zero. So it does in the commands below.
    fn get_tag_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.device.restart_removal(m);
        let info = if self.is_train() { Ok(TagInfo::zeroed()) } else { self.device.tag_info() };
        r.reply(code_of(&info), 12, 0).raw(info.unwrap_or_else(|_| TagInfo::zeroed()));
        Ok(())
    }
    fn get_connect_result(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.NFC", "(STUBBED) GetConnectResult called");
        r.reply(ResultCode::SUCCESS, 2, 0).raw(0u32);
        Ok(())
    }
    /// Id of the application area.
    fn open_application_area(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let id: u32 = r.args().raw()?;
        self.device.restart_removal(m);
        self.require_amiibo()?;
        self.device.open_application_area(id)?;
        r.reply_ok();
        Ok(())
    }
    /// Id, size and data. Of a buffer that is longer than the size, only so much counts.
    fn create_application_area(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [id, size]: [u32; 2] = args.raw()?;
        let mut data = args.static_buffer()?;
        data.truncate(size as usize);
        self.require_amiibo()?;
        self.device.create_application_area(m, id, &data)?;
        r.reply_ok();
        Ok(())
    }
    /// Size. The buffer of the reply is no larger than the area.
    fn read_application_area(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        /// A descriptor has 18 bits for the size.
        const MOST: u32 = (1 << 18) - 1;
        let size: u32 = r.args().raw()?;
        self.device.restart_removal(m);
        self.require_amiibo()?;
        let area = self.device.application_area();
        let code = code_of(&area);
        let data = match area {
            Ok(area) => area[..area.len().min(size as usize)].to_vec(),
            Err(_) => vec![0; size.min(MOST) as usize],
        };
        r.reply(code, 1, 2).static_buffer(0, data);
        Ok(())
    }
    /// Size, what `GetTagInfo` said, and data.
    fn write_application_area(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let size: u32 = args.raw()?;
        let _tag_info = args.static_buffer()?;
        let mut data = args.static_buffer()?;
        data.truncate(size as usize);
        self.require_amiibo()?;
        self.device.set_application_area(&data)?;
        r.reply_ok();
        Ok(())
    }
    fn get_nfp_register_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.device.restart_removal(m);
        self.require_amiibo()?;
        let info = self.device.register_info();
        let code = code_of(&info);
        r.reply(code, 43, 0).raw(info.unwrap_or_else(|_| RegisterInfo::zeroed())).raw([0u32; 11]);
        Ok(())
    }
    fn get_nfp_common_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.device.restart_removal(m);
        self.require_amiibo()?;
        let info = self.device.common_info();
        r.reply(code_of(&info), 17, 0).raw(info.unwrap_or_else(|_| CommonInfo::zeroed()));
        Ok(())
    }
    /// An empty structure for `CreateApplicationArea`.
    fn initialize_create_info(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.require_amiibo()?;
        r.reply(ResultCode::SUCCESS, 16, 0).raw([0u32; 15]);
        Ok(())
    }
    fn get_identification_block(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.device.restart_removal(m);
        self.require_amiibo()?;
        let info = self.device.model_info();
        r.reply(code_of(&info), 14, 0).raw(info.unwrap_or_else(|_| ModelInfo::zeroed()));
        Ok(())
    }
    /// Three words and a buffer that are not known. As in the C++ this is the one command that does not ask for the mode.
    fn format(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(3);
        args.static_buffer()?;
        log::warn!(target: "Service.NFC", "(STUBBED) Format called");
        self.device.format(m)?;
        r.reply_ok();
        Ok(())
    }
    fn get_admin_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.device.restart_removal(m);
        self.require_amiibo()?;
        let info = self.device.admin_info();
        r.reply(code_of(&info), 17, 0).raw(info.unwrap_or_else(|_| AdminInfo::zeroed()));
        Ok(())
    }
    fn get_empty_register_info(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.require_amiibo()?;
        r.reply(ResultCode::SUCCESS, 43, 0).raw([0u32; 42]);
        Ok(())
    }
    fn set_register_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let info = r.args().raw()?;
        self.require_amiibo()?;
        self.device.set_register_info(m, &info)?;
        r.reply_ok();
        Ok(())
    }
    fn delete_register_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.require_amiibo()?;
        self.device.delete_register_info(m)?;
        r.reply_ok();
        Ok(())
    }
    fn delete_application_area(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.require_amiibo()?;
        self.device.delete_application_area(m)?;
        r.reply_ok();
        Ok(())
    }
    fn exists_application_area(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.require_amiibo()?;
        let exists = self.device.has_application_area();
        r.reply(code_of(&exists), 2, 0).flag(exists.unwrap_or(false));
        Ok(())
    }
}
