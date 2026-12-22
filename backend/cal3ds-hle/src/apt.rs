// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/apt/apt.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-apt-ipc`: APT:A/S/U and NS:C/S commands, shared font, BCFNT.
//!
//! `APT:A`, `APT:S` and `APT:U`. The state machine behind them is `applet_manager`.

use crate::am::Am;
use crate::am_install::{game_card_info, title_infos};
use crate::applet_manager::codes::INVALID_ARGUMENT;
use crate::applet_manager::{
    AppletAttributes, AppletId, AppletManager, AppletPos, CaptureBufferInfo, DeliverArg, JumpFlags, MessageParameter,
    SignalType,
};
use crate::cfg::Cfg;
use crate::fs::Fs;
use crate::{bcfnt, pm, ptm, title_launch};
use cal3ds_api::regions::{FCRAM_PADDR, LINEAR_HEAP_VADDR};
use cal3ds_api::{
    ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ResultCode, State, StateError, StateReader, StateWriter,
    VAddr,
};
use cal3ds_common::files::UserPath;
use cal3ds_fs::aes_keys::{self, CCM_MAC_SIZE, ccm_decrypt, ccm_encrypt, slot};
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::ncch_archive::read_shared_romfs;
use cal3ds_fs::romfs_file;
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::{Args, MappedBuffer, Request};
use cal3ds_kernel::process::{MemoryMode, RegionId, SharedMemory, perm};

const FONT_SIZE: u32 = 0x33_2000;
const SYS_MENU_ARG_SIZE: u32 = 0x40;
const MAX_WIRELESS_REBOOT_INFO: u32 = 0x10;

pub struct Apt {
    manager: AppletManager,
    font: KRef,
    font_loaded: bool,
    font_relocated: bool,
    /// Whether pictures of the title may be posted. What 0 means is not known.
    screen_capture_post_permission: u32,
    wireless_reboot_info: Vec<u8>,
}
impl Module for Apt {
    const NAME: &'static str = "APT";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "APT:A", kind: PortKind::Service, max_sessions: 2, commands: APT_A },
        Port { name: "APT:S", kind: PortKind::Service, max_sessions: 2, commands: APT_S },
        Port { name: "APT:U", kind: PortKind::Service, max_sessions: 2, commands: APT_U },
    ];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: true, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        let manager = AppletManager::new(m);
        let rw = perm::READ | perm::WRITE;
        let font = m.kernel.create_shared_memory(
            None,
            FONT_SIZE,
            rw,
            perm::READ,
            VAddr(0),
            RegionId::System,
            "APT:SharedFont",
        );
        Self {
            manager,
            font: font.expect("the system region is empty at the start"),
            font_loaded: false,
            font_relocated: false,
            screen_capture_post_permission: 0,
            wireless_reboot_info: Vec::new(),
        }
    }
}
impl State for Apt {
    fn save(&self, w: &mut StateWriter<'_>) {
        self.manager.save(w);
        w.object(Some(&self.font));
        w.flag(self.font_loaded);
        w.flag(self.font_relocated);
        w.pod(&self.screen_capture_post_permission);
        w.slice(&self.wireless_reboot_info);
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        self.manager.load(r)?;
        self.font = r.object()?.ok_or(StateError::Truncated)?;
        self.font_loaded = r.flag()?;
        self.font_relocated = r.flag()?;
        self.screen_capture_post_permission = r.pod()?;
        self.wireless_reboot_info = r.vec()?;
        Ok(())
    }
}
impl Apt {
    pub fn manager(&mut self) -> &mut AppletManager {
        &mut self.manager
    }
    /// What a chainloading title leaves behind for the next one; `Backend` carries it over a reset.
    pub fn wireless_reboot_info(&self) -> &[u8] {
        &self.wireless_reboot_info
    }
    pub fn set_wireless_reboot_info(&mut self, info: Vec<u8>) {
        self.wireless_reboot_info = info;
    }

    /// From the title of the NAND that has the font of the region, or from `shared_font.bin`, a dump of the shared memory.
    ///
    /// The console does this when it boots. Here the region may follow the title, so it waits until somebody asks.
    fn load_font(&mut self, m: &mut Machine) -> bool {
        const NAMES: [&str; 4] =
            ["cbf_std.bcfnt.lz", "cbf_zh-Hans-CN.bcfnt.lz", "cbf_ko-Hang-KR.bcfnt.lz", "cbf_zh-Hant-TW.bcfnt.lz"];
        let font = match m.with::<Cfg, _>(|cfg, m| cfg.region(m)) {
            Some(region @ 4..=6) => region as usize - 3,
            _ => 0,
        };
        let romfs = read_shared_romfs(&m.dirs, 0x0004_009B_0001_4002 | (font as u64) << 8).ok();
        let packed = romfs
            .as_ref()
            .and_then(|romfs| romfs_file::find(romfs, &[NAMES[font]]).or_else(|| romfs_file::find(romfs, &[NAMES[0]])));
        let unpacked = packed.and_then(|packed| bcfnt::unpack(packed, font as u32 + 1));
        let data = unpacked.or_else(|| {
            let dump = std::fs::read(m.dirs.path(UserPath::SysData).join("shared_font.bin")).ok()?;
            log::warn!("Loaded shared font by legacy method");
            Some(dump)
        });
        let Some(data) = data.filter(|data| data.len() <= FONT_SIZE as usize) else { return false };
        m.kernel.write_shared(self.font.id(), 0, &data);
        true
    }
}

fn app(args: &mut Args<'_>) -> KResult<AppletId> {
    args.raw().map(AppletId)
}
fn media(raw: u8) -> KResult<MediaType> {
    match raw {
        0 => Ok(MediaType::Nand),
        1 => Ok(MediaType::Sdmc),
        2 => Ok(MediaType::GameCard),
        _ => Err(INVALID_ARGUMENT),
    }
}
/// What most commands end with that hand something on: a size, which the buffer has as well, an object and a buffer.
fn message(args: &mut Args<'_>) -> KResult<(Option<KRef>, Vec<u8>)> {
    args.skip(1);
    Ok((args.object()?, args.static_buffer()?))
}
fn deliver_arg(args: &mut Args<'_>) -> KResult<DeliverArg> {
    let (param, hmac) = (args.static_buffer()?, args.static_buffer()?);
    Ok(DeliverArg { param, hmac, source_program_id: u64::MAX })
}
fn capture_buffer(data: &[u8]) -> KResult<CaptureBufferInfo> {
    let data = data.get(..size_of::<CaptureBufferInfo>()).ok_or(INVALID_ARGUMENT)?;
    Ok(bytemuck::pod_read_unaligned(data))
}
/// The size of what there is and a buffer of the size that was asked for.
fn reply_capture(r: &mut Request, info: Option<CaptureBufferInfo>, size: u32) {
    let mut data = info.map_or_else(Vec::new, |info| bytemuck::bytes_of(&info).to_vec());
    let real_size = size.min(data.len() as u32);
    data.resize(size as usize, 0);
    r.reply(ResultCode::SUCCESS, 2, 2).raw(real_size).static_buffer(0, data);
}
fn reply_parameter(r: &mut Request, parameter: MessageParameter, buffer_size: u32) {
    let mut buffer = parameter.buffer;
    let size = buffer_size.min(buffer.len() as u32);
    // The buffer always has the size that was asked for.
    buffer.resize(buffer_size as usize, 0);
    r.reply(ResultCode::SUCCESS, 4, 4)
        .raw(parameter.sender.0)
        .raw(parameter.signal as u32)
        .raw(size)
        .move_objects(vec![parameter.object])
        .static_buffer(0, buffer);
}
/// Sizes of the two buffers, and where the nonce is among the text.
fn wrap_arguments(r: &mut Request, wraps: bool) -> KResult<(MappedBuffer, MappedBuffer, u32, usize)> {
    let mut args = r.args();
    let [output_size, input_size, nonce_offset, nonce_size] = args.raw::<[u32; 4]>()?;
    let (input, output) = (args.mapped()?, args.mapped()?);
    let (text, wrapped) = if wraps { (input_size, output_size) } else { (output_size, input_size) };
    // The console rounds the size of the nonce down like this.
    let nonce_size = (nonce_size & !3).min(12);
    // The console does not check the sizes, and may write past the buffer. The C++ ends the program.
    let fits = u64::from(wrapped) == u64::from(text) + CCM_MAC_SIZE as u64
        && u64::from(nonce_offset) + u64::from(nonce_size) <= u64::from(text);
    if !fits || input.len() != input_size || output.len() != output_size {
        log::error!("{input_size:#X} bytes do not become {output_size:#X}, with {nonce_size} at {nonce_offset:#X}");
        return Err(INVALID_ARGUMENT);
    }
    Ok((input, output, nonce_offset, nonce_size as usize))
}

static APT_A: &[Command<Apt>] = &[
    Command { id: 0x0001, name: "GetLockHandle", run: Some(Apt::get_lock_handle) },
    Command { id: 0x0002, name: "Initialize", run: Some(Apt::initialize) },
    Command { id: 0x0003, name: "Enable", run: Some(Apt::enable) },
    Command { id: 0x0004, name: "Finalize", run: Some(Apt::finalize) },
    Command { id: 0x0005, name: "GetAppletManInfo", run: Some(Apt::get_applet_man_info) },
    Command { id: 0x0006, name: "GetAppletInfo", run: Some(Apt::get_applet_info) },
    Command { id: 0x0007, name: "GetLastSignaledAppletId", run: None },
    Command { id: 0x0008, name: "CountRegisteredApplet", run: Some(Apt::count_registered_applet) },
    Command { id: 0x0009, name: "IsRegistered", run: Some(Apt::is_registered) },
    Command { id: 0x000A, name: "GetAttribute", run: Some(Apt::get_attribute) },
    Command { id: 0x000B, name: "InquireNotification", run: Some(Apt::inquire_notification) },
    Command { id: 0x000C, name: "SendParameter", run: Some(Apt::send_parameter) },
    Command { id: 0x000D, name: "ReceiveParameter", run: Some(Apt::receive_parameter) },
    Command { id: 0x000E, name: "GlanceParameter", run: Some(Apt::glance_parameter) },
    Command { id: 0x000F, name: "CancelParameter", run: Some(Apt::cancel_parameter) },
    Command { id: 0x0010, name: "DebugFunc", run: None },
    Command { id: 0x0011, name: "MapProgramIdForDebug", run: Some(Apt::map_program_id_for_debug) },
    Command { id: 0x0012, name: "SetHomeMenuAppletIdForDebug", run: None },
    Command { id: 0x0013, name: "GetPreparationState", run: None },
    Command { id: 0x0014, name: "SetPreparationState", run: None },
    Command { id: 0x0015, name: "PrepareToStartApplication", run: Some(Apt::prepare_to_start_application) },
    Command { id: 0x0016, name: "PreloadLibraryApplet", run: Some(Apt::preload_library_applet) },
    Command { id: 0x0017, name: "FinishPreloadingLibraryApplet", run: Some(Apt::finish_preloading_library_applet) },
    Command { id: 0x0018, name: "PrepareToStartLibraryApplet", run: Some(Apt::prepare_to_start_library_applet) },
    Command { id: 0x0019, name: "PrepareToStartSystemApplet", run: Some(Apt::prepare_to_start_system_applet) },
    Command { id: 0x001A, name: "PrepareToStartNewestHomeMenu", run: Some(Apt::prepare_to_start_newest_home_menu) },
    Command { id: 0x001B, name: "StartApplication", run: Some(Apt::start_application) },
    Command { id: 0x001C, name: "WakeupApplication", run: Some(Apt::wakeup_application) },
    Command { id: 0x001D, name: "CancelApplication", run: Some(Apt::cancel_application) },
    Command { id: 0x001E, name: "StartLibraryApplet", run: Some(Apt::start_library_applet) },
    Command { id: 0x001F, name: "StartSystemApplet", run: Some(Apt::start_system_applet) },
    Command { id: 0x0020, name: "StartNewestHomeMenu", run: Some(Apt::start_newest_home_menu) },
    Command { id: 0x0021, name: "OrderToCloseApplication", run: Some(Apt::order_to_close_application) },
    Command { id: 0x0022, name: "PrepareToCloseApplication", run: Some(Apt::prepare_to_close_application) },
    Command { id: 0x0023, name: "PrepareToJumpToApplication", run: None },
    Command { id: 0x0024, name: "JumpToApplication", run: None },
    Command { id: 0x0025, name: "PrepareToCloseLibraryApplet", run: Some(Apt::prepare_to_close_library_applet) },
    Command { id: 0x0026, name: "PrepareToCloseSystemApplet", run: Some(Apt::prepare_to_close_system_applet) },
    Command { id: 0x0027, name: "CloseApplication", run: Some(Apt::close_application) },
    Command { id: 0x0028, name: "CloseLibraryApplet", run: Some(Apt::close_library_applet) },
    Command { id: 0x0029, name: "CloseSystemApplet", run: Some(Apt::close_system_applet) },
    Command { id: 0x002A, name: "OrderToCloseSystemApplet", run: Some(Apt::order_to_close_system_applet) },
    Command { id: 0x002B, name: "PrepareToJumpToHomeMenu", run: Some(Apt::prepare_to_jump_to_home_menu) },
    Command { id: 0x002C, name: "JumpToHomeMenu", run: Some(Apt::jump_to_home_menu) },
    Command { id: 0x002D, name: "PrepareToLeaveHomeMenu", run: Some(Apt::prepare_to_leave_home_menu) },
    Command { id: 0x002E, name: "LeaveHomeMenu", run: Some(Apt::leave_home_menu) },
    Command { id: 0x002F, name: "PrepareToLeaveResidentApplet", run: None },
    Command { id: 0x0030, name: "LeaveResidentApplet", run: None },
    Command { id: 0x0031, name: "PrepareToDoApplicationJump", run: Some(Apt::prepare_to_do_application_jump) },
    Command { id: 0x0032, name: "DoApplicationJump", run: Some(Apt::do_application_jump) },
    Command { id: 0x0033, name: "GetProgramIdOnApplicationJump", run: Some(Apt::get_program_id_on_application_jump) },
    Command { id: 0x0034, name: "SendDeliverArg", run: Some(Apt::send_deliver_arg) },
    Command { id: 0x0035, name: "ReceiveDeliverArg", run: Some(Apt::receive_deliver_arg) },
    Command { id: 0x0036, name: "LoadSysMenuArg", run: Some(Apt::load_sys_menu_arg) },
    Command { id: 0x0037, name: "StoreSysMenuArg", run: Some(Apt::store_sys_menu_arg) },
    Command { id: 0x0038, name: "PreloadResidentApplet", run: None },
    Command { id: 0x0039, name: "PrepareToStartResidentApplet", run: None },
    Command { id: 0x003A, name: "StartResidentApplet", run: None },
    Command { id: 0x003B, name: "CancelLibraryApplet", run: Some(Apt::cancel_library_applet) },
    Command { id: 0x003C, name: "SendDspSleep", run: Some(Apt::send_dsp_sleep) },
    Command { id: 0x003D, name: "SendDspWakeUp", run: Some(Apt::send_dsp_wake_up) },
    Command { id: 0x003E, name: "ReplySleepQuery", run: Some(Apt::reply_sleep_query) },
    Command { id: 0x003F, name: "ReplySleepNotificationComplete", run: Some(Apt::reply_sleep_notification_complete) },
    Command { id: 0x0040, name: "SendCaptureBufferInfo", run: Some(Apt::send_capture_buffer_info) },
    Command { id: 0x0041, name: "ReceiveCaptureBufferInfo", run: Some(Apt::receive_capture_buffer_info) },
    Command { id: 0x0042, name: "SleepSystem", run: None },
    Command { id: 0x0043, name: "NotifyToWait", run: Some(Apt::notify_to_wait) },
    Command { id: 0x0044, name: "GetSharedFont", run: Some(Apt::get_shared_font) },
    Command { id: 0x0045, name: "GetWirelessRebootInfo", run: Some(Apt::get_wireless_reboot_info) },
    Command { id: 0x0046, name: "Wrap", run: Some(Apt::wrap) },
    Command { id: 0x0047, name: "Unwrap", run: Some(Apt::unwrap) },
    Command { id: 0x0048, name: "GetProgramInfo", run: Some(Apt::get_program_info) },
    Command { id: 0x0049, name: "Reboot", run: Some(Apt::reboot) },
    Command { id: 0x004A, name: "GetCaptureInfo", run: Some(Apt::get_capture_info) },
    Command { id: 0x004B, name: "AppletUtility", run: Some(Apt::applet_utility) },
    Command { id: 0x004C, name: "SetFatalErrDispMode", run: None },
    Command { id: 0x004D, name: "GetAppletProgramInfo", run: Some(Apt::get_applet_program_info) },
    Command { id: 0x004E, name: "HardwareResetAsync", run: Some(Apt::hardware_reset_async) },
    Command { id: 0x004F, name: "SetAppCpuTimeLimit", run: Some(Apt::set_app_cpu_time_limit) },
    Command { id: 0x0050, name: "GetAppCpuTimeLimit", run: Some(Apt::get_app_cpu_time_limit) },
    Command { id: 0x0051, name: "GetStartupArgument", run: Some(Apt::get_startup_argument) },
    Command { id: 0x0052, name: "Wrap1", run: None },
    Command { id: 0x0053, name: "Unwrap1", run: None },
    Command { id: 0x0054, name: "Unknown54", run: Some(Apt::unknown54) },
    Command { id: 0x0055, name: "SetScreenCapturePostPermission", run: Some(Apt::set_screen_capture_post_permission) },
    Command { id: 0x0056, name: "GetScreenCapturePostPermission", run: Some(Apt::get_screen_capture_post_permission) },
    Command { id: 0x0057, name: "WakeupApplication2", run: Some(Apt::wakeup_application2) },
    Command { id: 0x0058, name: "GetProgramId", run: Some(Apt::get_program_id) },
    Command { id: 0x0101, name: "GetTargetPlatform", run: Some(Apt::get_target_platform) },
    Command { id: 0x0102, name: "CheckNew3DS", run: Some(Apt::check_new3_ds) },
    Command { id: 0x0103, name: "GetApplicationRunningMode", run: Some(Apt::get_application_running_mode) },
    Command { id: 0x0104, name: "IsStandardMemoryLayout", run: Some(Apt::is_standard_memory_layout) },
    Command { id: 0x0105, name: "IsTitleAllowed", run: Some(Apt::is_title_allowed) },
];

static APT_S: &[Command<Apt>] = &[
    Command { id: 0x0001, name: "GetLockHandle", run: Some(Apt::get_lock_handle) },
    Command { id: 0x0002, name: "Initialize", run: Some(Apt::initialize) },
    Command { id: 0x0003, name: "Enable", run: Some(Apt::enable) },
    Command { id: 0x0004, name: "Finalize", run: Some(Apt::finalize) },
    Command { id: 0x0005, name: "GetAppletManInfo", run: Some(Apt::get_applet_man_info) },
    Command { id: 0x0006, name: "GetAppletInfo", run: Some(Apt::get_applet_info) },
    Command { id: 0x0007, name: "GetLastSignaledAppletId", run: None },
    Command { id: 0x0008, name: "CountRegisteredApplet", run: Some(Apt::count_registered_applet) },
    Command { id: 0x0009, name: "IsRegistered", run: Some(Apt::is_registered) },
    Command { id: 0x000A, name: "GetAttribute", run: Some(Apt::get_attribute) },
    Command { id: 0x000B, name: "InquireNotification", run: Some(Apt::inquire_notification) },
    Command { id: 0x000C, name: "SendParameter", run: Some(Apt::send_parameter) },
    Command { id: 0x000D, name: "ReceiveParameter", run: Some(Apt::receive_parameter) },
    Command { id: 0x000E, name: "GlanceParameter", run: Some(Apt::glance_parameter) },
    Command { id: 0x000F, name: "CancelParameter", run: Some(Apt::cancel_parameter) },
    Command { id: 0x0010, name: "DebugFunc", run: None },
    Command { id: 0x0011, name: "MapProgramIdForDebug", run: Some(Apt::map_program_id_for_debug) },
    Command { id: 0x0012, name: "SetHomeMenuAppletIdForDebug", run: None },
    Command { id: 0x0013, name: "GetPreparationState", run: None },
    Command { id: 0x0014, name: "SetPreparationState", run: None },
    Command { id: 0x0015, name: "PrepareToStartApplication", run: Some(Apt::prepare_to_start_application) },
    Command { id: 0x0016, name: "PreloadLibraryApplet", run: Some(Apt::preload_library_applet) },
    Command { id: 0x0017, name: "FinishPreloadingLibraryApplet", run: Some(Apt::finish_preloading_library_applet) },
    Command { id: 0x0018, name: "PrepareToStartLibraryApplet", run: Some(Apt::prepare_to_start_library_applet) },
    Command { id: 0x0019, name: "PrepareToStartSystemApplet", run: Some(Apt::prepare_to_start_system_applet) },
    Command { id: 0x001A, name: "PrepareToStartNewestHomeMenu", run: Some(Apt::prepare_to_start_newest_home_menu) },
    Command { id: 0x001B, name: "StartApplication", run: Some(Apt::start_application) },
    Command { id: 0x001C, name: "WakeupApplication", run: Some(Apt::wakeup_application) },
    Command { id: 0x001D, name: "CancelApplication", run: Some(Apt::cancel_application) },
    Command { id: 0x001E, name: "StartLibraryApplet", run: Some(Apt::start_library_applet) },
    Command { id: 0x001F, name: "StartSystemApplet", run: Some(Apt::start_system_applet) },
    Command { id: 0x0020, name: "StartNewestHomeMenu", run: Some(Apt::start_newest_home_menu) },
    Command { id: 0x0021, name: "OrderToCloseApplication", run: Some(Apt::order_to_close_application) },
    Command { id: 0x0022, name: "PrepareToCloseApplication", run: Some(Apt::prepare_to_close_application) },
    Command { id: 0x0023, name: "PrepareToJumpToApplication", run: None },
    Command { id: 0x0024, name: "JumpToApplication", run: None },
    Command { id: 0x0025, name: "PrepareToCloseLibraryApplet", run: Some(Apt::prepare_to_close_library_applet) },
    Command { id: 0x0026, name: "PrepareToCloseSystemApplet", run: Some(Apt::prepare_to_close_system_applet) },
    Command { id: 0x0027, name: "CloseApplication", run: Some(Apt::close_application) },
    Command { id: 0x0028, name: "CloseLibraryApplet", run: Some(Apt::close_library_applet) },
    Command { id: 0x0029, name: "CloseSystemApplet", run: Some(Apt::close_system_applet) },
    Command { id: 0x002A, name: "OrderToCloseSystemApplet", run: Some(Apt::order_to_close_system_applet) },
    Command { id: 0x002B, name: "PrepareToJumpToHomeMenu", run: Some(Apt::prepare_to_jump_to_home_menu) },
    Command { id: 0x002C, name: "JumpToHomeMenu", run: Some(Apt::jump_to_home_menu) },
    Command { id: 0x002D, name: "PrepareToLeaveHomeMenu", run: Some(Apt::prepare_to_leave_home_menu) },
    Command { id: 0x002E, name: "LeaveHomeMenu", run: Some(Apt::leave_home_menu) },
    Command { id: 0x002F, name: "PrepareToLeaveResidentApplet", run: None },
    Command { id: 0x0030, name: "LeaveResidentApplet", run: None },
    Command { id: 0x0031, name: "PrepareToDoApplicationJump", run: Some(Apt::prepare_to_do_application_jump) },
    Command { id: 0x0032, name: "DoApplicationJump", run: Some(Apt::do_application_jump) },
    Command { id: 0x0033, name: "GetProgramIdOnApplicationJump", run: Some(Apt::get_program_id_on_application_jump) },
    Command { id: 0x0034, name: "SendDeliverArg", run: Some(Apt::send_deliver_arg) },
    Command { id: 0x0035, name: "ReceiveDeliverArg", run: Some(Apt::receive_deliver_arg) },
    Command { id: 0x0036, name: "LoadSysMenuArg", run: Some(Apt::load_sys_menu_arg) },
    Command { id: 0x0037, name: "StoreSysMenuArg", run: Some(Apt::store_sys_menu_arg) },
    Command { id: 0x0038, name: "PreloadResidentApplet", run: None },
    Command { id: 0x0039, name: "PrepareToStartResidentApplet", run: None },
    Command { id: 0x003A, name: "StartResidentApplet", run: None },
    Command { id: 0x003B, name: "CancelLibraryApplet", run: Some(Apt::cancel_library_applet) },
    Command { id: 0x003C, name: "SendDspSleep", run: Some(Apt::send_dsp_sleep) },
    Command { id: 0x003D, name: "SendDspWakeUp", run: Some(Apt::send_dsp_wake_up) },
    Command { id: 0x003E, name: "ReplySleepQuery", run: Some(Apt::reply_sleep_query) },
    Command { id: 0x003F, name: "ReplySleepNotificationComplete", run: Some(Apt::reply_sleep_notification_complete) },
    Command { id: 0x0040, name: "SendCaptureBufferInfo", run: Some(Apt::send_capture_buffer_info) },
    Command { id: 0x0041, name: "ReceiveCaptureBufferInfo", run: Some(Apt::receive_capture_buffer_info) },
    Command { id: 0x0042, name: "SleepSystem", run: None },
    Command { id: 0x0043, name: "NotifyToWait", run: Some(Apt::notify_to_wait) },
    Command { id: 0x0044, name: "GetSharedFont", run: Some(Apt::get_shared_font) },
    Command { id: 0x0045, name: "GetWirelessRebootInfo", run: Some(Apt::get_wireless_reboot_info) },
    Command { id: 0x0046, name: "Wrap", run: Some(Apt::wrap) },
    Command { id: 0x0047, name: "Unwrap", run: Some(Apt::unwrap) },
    Command { id: 0x0048, name: "GetProgramInfo", run: Some(Apt::get_program_info) },
    Command { id: 0x0049, name: "Reboot", run: Some(Apt::reboot) },
    Command { id: 0x004A, name: "GetCaptureInfo", run: Some(Apt::get_capture_info) },
    Command { id: 0x004B, name: "AppletUtility", run: Some(Apt::applet_utility) },
    Command { id: 0x004C, name: "SetFatalErrDispMode", run: None },
    Command { id: 0x004D, name: "GetAppletProgramInfo", run: Some(Apt::get_applet_program_info) },
    Command { id: 0x004E, name: "HardwareResetAsync", run: Some(Apt::hardware_reset_async) },
    Command { id: 0x004F, name: "SetAppCpuTimeLimit", run: Some(Apt::set_app_cpu_time_limit) },
    Command { id: 0x0050, name: "GetAppCpuTimeLimit", run: Some(Apt::get_app_cpu_time_limit) },
    Command { id: 0x0051, name: "GetStartupArgument", run: Some(Apt::get_startup_argument) },
    Command { id: 0x0052, name: "Wrap1", run: None },
    Command { id: 0x0053, name: "Unwrap1", run: None },
    Command { id: 0x0054, name: "Unknown54", run: Some(Apt::unknown54) },
    Command { id: 0x0055, name: "SetScreenCapturePostPermission", run: Some(Apt::set_screen_capture_post_permission) },
    Command { id: 0x0056, name: "GetScreenCapturePostPermission", run: Some(Apt::get_screen_capture_post_permission) },
    Command { id: 0x0057, name: "WakeupApplication2", run: Some(Apt::wakeup_application2) },
    Command { id: 0x0058, name: "GetProgramId", run: Some(Apt::get_program_id) },
    Command { id: 0x0101, name: "GetTargetPlatform", run: Some(Apt::get_target_platform) },
    Command { id: 0x0102, name: "CheckNew3DS", run: Some(Apt::check_new3_ds) },
    Command { id: 0x0103, name: "GetApplicationRunningMode", run: Some(Apt::get_application_running_mode) },
    Command { id: 0x0104, name: "IsStandardMemoryLayout", run: Some(Apt::is_standard_memory_layout) },
    Command { id: 0x0105, name: "IsTitleAllowed", run: Some(Apt::is_title_allowed) },
];

static APT_U: &[Command<Apt>] = &[
    Command { id: 0x0001, name: "GetLockHandle", run: Some(Apt::get_lock_handle) },
    Command { id: 0x0002, name: "Initialize", run: Some(Apt::initialize) },
    Command { id: 0x0003, name: "Enable", run: Some(Apt::enable) },
    Command { id: 0x0004, name: "Finalize", run: Some(Apt::finalize) },
    Command { id: 0x0005, name: "GetAppletManInfo", run: Some(Apt::get_applet_man_info) },
    Command { id: 0x0006, name: "GetAppletInfo", run: Some(Apt::get_applet_info) },
    Command { id: 0x0007, name: "GetLastSignaledAppletId", run: None },
    Command { id: 0x0008, name: "CountRegisteredApplet", run: Some(Apt::count_registered_applet) },
    Command { id: 0x0009, name: "IsRegistered", run: Some(Apt::is_registered) },
    Command { id: 0x000A, name: "GetAttribute", run: Some(Apt::get_attribute) },
    Command { id: 0x000B, name: "InquireNotification", run: Some(Apt::inquire_notification) },
    Command { id: 0x000C, name: "SendParameter", run: Some(Apt::send_parameter) },
    Command { id: 0x000D, name: "ReceiveParameter", run: Some(Apt::receive_parameter) },
    Command { id: 0x000E, name: "GlanceParameter", run: Some(Apt::glance_parameter) },
    Command { id: 0x000F, name: "CancelParameter", run: Some(Apt::cancel_parameter) },
    Command { id: 0x0010, name: "DebugFunc", run: None },
    Command { id: 0x0011, name: "MapProgramIdForDebug", run: Some(Apt::map_program_id_for_debug) },
    Command { id: 0x0012, name: "SetHomeMenuAppletIdForDebug", run: None },
    Command { id: 0x0013, name: "GetPreparationState", run: None },
    Command { id: 0x0014, name: "SetPreparationState", run: None },
    Command { id: 0x0015, name: "PrepareToStartApplication", run: Some(Apt::prepare_to_start_application) },
    Command { id: 0x0016, name: "PreloadLibraryApplet", run: Some(Apt::preload_library_applet) },
    Command { id: 0x0017, name: "FinishPreloadingLibraryApplet", run: Some(Apt::finish_preloading_library_applet) },
    Command { id: 0x0018, name: "PrepareToStartLibraryApplet", run: Some(Apt::prepare_to_start_library_applet) },
    Command { id: 0x0019, name: "PrepareToStartSystemApplet", run: Some(Apt::prepare_to_start_system_applet) },
    Command { id: 0x001A, name: "PrepareToStartNewestHomeMenu", run: Some(Apt::prepare_to_start_newest_home_menu) },
    Command { id: 0x001B, name: "StartApplication", run: Some(Apt::start_application) },
    Command { id: 0x001C, name: "WakeupApplication", run: Some(Apt::wakeup_application) },
    Command { id: 0x001D, name: "CancelApplication", run: Some(Apt::cancel_application) },
    Command { id: 0x001E, name: "StartLibraryApplet", run: Some(Apt::start_library_applet) },
    Command { id: 0x001F, name: "StartSystemApplet", run: Some(Apt::start_system_applet) },
    Command { id: 0x0020, name: "StartNewestHomeMenu", run: Some(Apt::start_newest_home_menu) },
    Command { id: 0x0021, name: "OrderToCloseApplication", run: Some(Apt::order_to_close_application) },
    Command { id: 0x0022, name: "PrepareToCloseApplication", run: Some(Apt::prepare_to_close_application) },
    Command { id: 0x0023, name: "PrepareToJumpToApplication", run: None },
    Command { id: 0x0024, name: "JumpToApplication", run: None },
    Command { id: 0x0025, name: "PrepareToCloseLibraryApplet", run: Some(Apt::prepare_to_close_library_applet) },
    Command { id: 0x0026, name: "PrepareToCloseSystemApplet", run: Some(Apt::prepare_to_close_system_applet) },
    Command { id: 0x0027, name: "CloseApplication", run: Some(Apt::close_application) },
    Command { id: 0x0028, name: "CloseLibraryApplet", run: Some(Apt::close_library_applet) },
    Command { id: 0x0029, name: "CloseSystemApplet", run: Some(Apt::close_system_applet) },
    Command { id: 0x002A, name: "OrderToCloseSystemApplet", run: Some(Apt::order_to_close_system_applet) },
    Command { id: 0x002B, name: "PrepareToJumpToHomeMenu", run: Some(Apt::prepare_to_jump_to_home_menu) },
    Command { id: 0x002C, name: "JumpToHomeMenu", run: Some(Apt::jump_to_home_menu) },
    Command { id: 0x002D, name: "PrepareToLeaveHomeMenu", run: Some(Apt::prepare_to_leave_home_menu) },
    Command { id: 0x002E, name: "LeaveHomeMenu", run: Some(Apt::leave_home_menu) },
    Command { id: 0x002F, name: "PrepareToLeaveResidentApplet", run: None },
    Command { id: 0x0030, name: "LeaveResidentApplet", run: None },
    Command { id: 0x0031, name: "PrepareToDoApplicationJump", run: Some(Apt::prepare_to_do_application_jump) },
    Command { id: 0x0032, name: "DoApplicationJump", run: Some(Apt::do_application_jump) },
    Command { id: 0x0033, name: "GetProgramIdOnApplicationJump", run: Some(Apt::get_program_id_on_application_jump) },
    Command { id: 0x0034, name: "SendDeliverArg", run: Some(Apt::send_deliver_arg) },
    Command { id: 0x0035, name: "ReceiveDeliverArg", run: Some(Apt::receive_deliver_arg) },
    Command { id: 0x0036, name: "LoadSysMenuArg", run: Some(Apt::load_sys_menu_arg) },
    Command { id: 0x0037, name: "StoreSysMenuArg", run: Some(Apt::store_sys_menu_arg) },
    Command { id: 0x0038, name: "PreloadResidentApplet", run: None },
    Command { id: 0x0039, name: "PrepareToStartResidentApplet", run: None },
    Command { id: 0x003A, name: "StartResidentApplet", run: None },
    Command { id: 0x003B, name: "CancelLibraryApplet", run: Some(Apt::cancel_library_applet) },
    Command { id: 0x003C, name: "SendDspSleep", run: Some(Apt::send_dsp_sleep) },
    Command { id: 0x003D, name: "SendDspWakeUp", run: Some(Apt::send_dsp_wake_up) },
    Command { id: 0x003E, name: "ReplySleepQuery", run: Some(Apt::reply_sleep_query) },
    Command { id: 0x003F, name: "ReplySleepNotificationComplete", run: Some(Apt::reply_sleep_notification_complete) },
    Command { id: 0x0040, name: "SendCaptureBufferInfo", run: Some(Apt::send_capture_buffer_info) },
    Command { id: 0x0041, name: "ReceiveCaptureBufferInfo", run: Some(Apt::receive_capture_buffer_info) },
    Command { id: 0x0042, name: "SleepSystem", run: None },
    Command { id: 0x0043, name: "NotifyToWait", run: Some(Apt::notify_to_wait) },
    Command { id: 0x0044, name: "GetSharedFont", run: Some(Apt::get_shared_font) },
    Command { id: 0x0045, name: "GetWirelessRebootInfo", run: Some(Apt::get_wireless_reboot_info) },
    Command { id: 0x0046, name: "Wrap", run: Some(Apt::wrap) },
    Command { id: 0x0047, name: "Unwrap", run: Some(Apt::unwrap) },
    Command { id: 0x0048, name: "GetProgramInfo", run: Some(Apt::get_program_info) },
    Command { id: 0x0049, name: "Reboot", run: Some(Apt::reboot) },
    Command { id: 0x004A, name: "GetCaptureInfo", run: Some(Apt::get_capture_info) },
    Command { id: 0x004B, name: "AppletUtility", run: Some(Apt::applet_utility) },
    Command { id: 0x004C, name: "SetFatalErrDispMode", run: None },
    Command { id: 0x004D, name: "GetAppletProgramInfo", run: Some(Apt::get_applet_program_info) },
    Command { id: 0x004E, name: "HardwareResetAsync", run: Some(Apt::hardware_reset_async) },
    Command { id: 0x004F, name: "SetAppCpuTimeLimit", run: Some(Apt::set_app_cpu_time_limit) },
    Command { id: 0x0050, name: "GetAppCpuTimeLimit", run: Some(Apt::get_app_cpu_time_limit) },
    Command { id: 0x0051, name: "GetStartupArgument", run: Some(Apt::get_startup_argument) },
    Command { id: 0x0052, name: "Wrap1", run: None },
    Command { id: 0x0053, name: "Unwrap1", run: None },
    Command { id: 0x0054, name: "Unknown54", run: Some(Apt::unknown54) },
    Command { id: 0x0055, name: "SetScreenCapturePostPermission", run: Some(Apt::set_screen_capture_post_permission) },
    Command { id: 0x0056, name: "GetScreenCapturePostPermission", run: Some(Apt::get_screen_capture_post_permission) },
    Command { id: 0x0057, name: "WakeupApplication2", run: Some(Apt::wakeup_application2) },
    Command { id: 0x0058, name: "GetProgramId", run: Some(Apt::get_program_id) },
    Command { id: 0x0101, name: "GetTargetPlatform", run: Some(Apt::get_target_platform) },
    Command { id: 0x0102, name: "CheckNew3DS", run: Some(Apt::check_new3_ds) },
    Command { id: 0x0103, name: "GetApplicationRunningMode", run: Some(Apt::get_application_running_mode) },
    Command { id: 0x0104, name: "IsStandardMemoryLayout", run: Some(Apt::is_standard_memory_layout) },
    Command { id: 0x0105, name: "IsTitleAllowed", run: Some(Apt::is_title_allowed) },
];

// Handlers of the tables above.
impl Apt {
    fn get_lock_handle(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let (attributes, state, lock) = self.manager.lock_handle(m, AppletAttributes(r.args().raw()?))?;
        let lock = m.kernel.strong(lock);
        r.reply(ResultCode::SUCCESS, 3, 2).raw(attributes.0).raw(state).copy_objects(&[lock]);
        Ok(())
    }
    fn initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (app, attributes) = (app(&mut args)?, AppletAttributes(args.raw()?));
        let (notification, parameter) = self.manager.initialize(m, app, attributes)?;
        let events = [m.kernel.strong(notification), m.kernel.strong(parameter)];
        r.reply(ResultCode::SUCCESS, 1, 3).copy_objects(&events);
        Ok(())
    }
    fn enable(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.manager.enable(m, AppletAttributes(r.args().raw()?))?;
        r.reply_ok();
        Ok(())
    }
    fn finalize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let app = app(&mut r.args())?;
        self.manager.finalize(m, app)?;
        r.reply_ok();
        Ok(())
    }
    fn get_applet_man_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let info = self.manager.manager_info(AppletPos::from_raw(r.args().raw()?))?;
        let active = info.active_position as u32;
        r.reply(ResultCode::SUCCESS, 5, 0).raw([active, info.requested.0, info.home_menu.0, info.active.0]);
        Ok(())
    }
    fn get_applet_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let info = self.manager.applet_info(m, app(&mut r.args())?)?;
        r.reply(ResultCode::SUCCESS, 7, 0)
            .raw(info.title_id)
            .raw(info.media as u8)
            .flag(info.registered)
            .flag(info.loaded)
            .raw(info.attributes.0);
        Ok(())
    }
    fn count_registered_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.manager.registered_count());
        Ok(())
    }
    fn is_registered(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let registered = self.manager.is_registered(app(&mut r.args())?);
        r.reply(ResultCode::SUCCESS, 2, 0).flag(registered);
        Ok(())
    }
    fn get_attribute(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let attributes = self.manager.attributes(app(&mut r.args())?)?;
        r.reply(ResultCode::SUCCESS, 2, 0).raw(attributes.0);
        Ok(())
    }
    fn inquire_notification(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let notification = self.manager.inquire_notification(app(&mut r.args())?)?;
        r.reply(ResultCode::SUCCESS, 2, 0).raw(notification as u32);
        Ok(())
    }
    fn send_parameter(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (sender, destination, signal) = (app(&mut args)?, app(&mut args)?, args.raw::<u32>()?);
        let (object, buffer) = message(&mut args)?;
        let signal = SignalType::from_raw(signal).ok_or(INVALID_ARGUMENT)?;
        self.manager.send(m, MessageParameter { sender, destination, signal, object, buffer })?;
        r.reply_ok();
        Ok(())
    }
    fn receive_parameter(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (app, size) = (app(&mut args)?, args.raw()?);
        let parameter = self.manager.receive(m, app)?;
        reply_parameter(r, parameter, size);
        Ok(())
    }
    fn glance_parameter(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (app, size) = (app(&mut args)?, args.raw()?);
        let parameter = self.manager.glance(m, app)?;
        reply_parameter(r, parameter, size);
        Ok(())
    }
    fn cancel_parameter(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let mut one = || Ok(if args.flag()? { Some(app(&mut args)?) } else { app(&mut args).map(|_| None)? });
        let (sender, receiver) = (one()?, one()?);
        let cancelled = self.manager.cancel(sender, receiver);
        r.reply(ResultCode::SUCCESS, 2, 0).flag(cancelled);
        Ok(())
    }
    fn map_program_id_for_debug(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        // The console does nothing any more. This is for programs that run here only, which put the medium into the highest
        // byte.
        let mut args = r.args();
        let (app, title_id) = (app(&mut args)?, args.raw::<u64>()?);
        self.manager.program_id_for_debug(app, title_id & !(0xFF << 56), media((title_id >> 56) as u8)?);
        r.reply_ok();
        Ok(())
    }
    fn prepare_to_start_application(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (title_id, medium) = (args.raw::<u64>()?, args.raw::<u8>()?);
        self.manager.prepare_application(m, title_id, media(medium)?)?;
        r.reply_ok();
        Ok(())
    }
    fn preload_library_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let app = app(&mut r.args())?;
        self.manager.preload_library(m, app)?;
        r.reply_ok();
        Ok(())
    }
    fn finish_preloading_library_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.manager.finish_preloading_library(app(&mut r.args())?)?;
        r.reply_ok();
        Ok(())
    }
    fn prepare_to_start_library_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let app = app(&mut r.args())?;
        self.manager.prepare_library(m, app)?;
        r.reply_ok();
        Ok(())
    }
    fn prepare_to_start_system_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.manager.prepare_system(app(&mut r.args())?)?;
        r.reply_ok();
        Ok(())
    }
    fn prepare_to_start_newest_home_menu(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.manager.prepare_newest_home(m)?;
        r.reply_ok();
        Ok(())
    }
    fn start_application(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(2);
        let (paused, arg) = (args.flag()?, deliver_arg(&mut args)?);
        self.manager.start_application(m, arg.param, arg.hmac, paused)?;
        r.reply_ok();
        Ok(())
    }
    fn wakeup_application(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.manager.wake_application(m, None, Vec::new())?;
        r.reply_ok();
        Ok(())
    }
    fn cancel_application(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.manager.cancel_application(m)?;
        r.reply_ok();
        Ok(())
    }
    fn start_library_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let app = app(&mut args)?;
        let (object, buffer) = message(&mut args)?;
        self.manager.start_library(m, app, object, buffer)?;
        r.reply_ok();
        Ok(())
    }
    fn start_system_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let app = app(&mut args)?;
        let (object, buffer) = message(&mut args)?;
        self.manager.start_system(m, app, object, buffer)?;
        r.reply_ok();
        Ok(())
    }
    fn start_newest_home_menu(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.manager.start_newest_home(m)?;
        r.reply_ok();
        Ok(())
    }
    fn order_to_close_application(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.manager.order_close_application(m)?;
        r.reply_ok();
        Ok(())
    }
    fn prepare_to_close_application(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let return_to_system = r.args().flag()?;
        self.manager.prepare_close_application(m, return_to_system)?;
        r.reply_ok();
        Ok(())
    }
    fn prepare_to_close_library_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (not_pause, exiting, jump_home) = (args.flag()?, args.flag()?, args.flag()?);
        self.manager.prepare_close_library(not_pause, exiting, jump_home)?;
        r.reply_ok();
        Ok(())
    }
    fn prepare_to_close_system_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.manager.prepare_close_system()?;
        r.reply_ok();
        Ok(())
    }
    fn close_application(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let (object, buffer) = message(&mut r.args())?;
        self.manager.close_application(m, object, buffer)?;
        r.reply_ok();
        Ok(())
    }
    fn close_library_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let (object, buffer) = message(&mut r.args())?;
        self.manager.close_library(m, object, buffer)?;
        r.reply_ok();
        Ok(())
    }
    fn close_system_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let (object, buffer) = message(&mut r.args())?;
        self.manager.close_system(m, object, buffer)?;
        r.reply_ok();
        Ok(())
    }
    fn order_to_close_system_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.manager.order_close_system(m)?;
        r.reply_ok();
        Ok(())
    }
    fn prepare_to_jump_to_home_menu(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.manager.prepare_jump_home(m)?;
        r.reply_ok();
        Ok(())
    }
    fn jump_to_home_menu(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let (object, buffer) = message(&mut r.args())?;
        self.manager.jump_home(m, object, buffer)?;
        r.reply_ok();
        Ok(())
    }
    fn prepare_to_leave_home_menu(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.manager.prepare_leave_home()?;
        r.reply_ok();
        Ok(())
    }
    fn leave_home_menu(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let (object, buffer) = message(&mut r.args())?;
        self.manager.leave_home(m, object, buffer)?;
        r.reply_ok();
        Ok(())
    }
    fn prepare_to_do_application_jump(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (flags, title_id, medium) = (args.raw::<u8>()?, args.raw::<u64>()?, args.raw::<u8>()?);
        let flags = match flags {
            0 => JumpFlags::UseInput,
            1 => JumpFlags::UseStored,
            2 => JumpFlags::UseCurrent,
            _ => return Err(INVALID_ARGUMENT),
        };
        // The medium may be anything where the title is not named.
        let medium = if flags == JumpFlags::UseInput { media(medium)? } else { MediaType::Nand };
        self.manager.prepare_jump(m, title_id, medium, flags)?;
        r.reply_ok();
        Ok(())
    }
    fn do_application_jump(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(2);
        let arg = deliver_arg(&mut args)?;
        self.manager.jump(m, arg)?;
        r.reply_ok();
        Ok(())
    }
    fn get_program_id_on_application_jump(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let ((current, current_media), (next, next_media)) = self.manager.jump_parameters();
        r.reply(ResultCode::SUCCESS, 7, 0).raw(current).raw(current_media as u8).raw(next).raw(next_media as u8);
        Ok(())
    }
    fn send_deliver_arg(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(2);
        self.manager.set_deliver_arg(Some(deliver_arg(&mut args)?));
        r.reply_ok();
        Ok(())
    }
    fn receive_deliver_arg(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let [param_size, hmac_size] = r.args().raw::<[u32; 2]>()?;
        let arg = self.manager.take_deliver_arg();
        let none = DeliverArg { param: Vec::new(), hmac: Vec::new(), source_program_id: u64::MAX };
        let DeliverArg { mut param, mut hmac, source_program_id } = arg.unwrap_or(none);
        param.resize(param_size as usize, 0);
        hmac.resize(hmac_size.min(0x20) as usize, 0);
        r.reply(ResultCode::SUCCESS, 4, 4)
            .raw(source_program_id)
            .raw(1u8)
            .static_buffer(0, param)
            .static_buffer(1, hmac);
        Ok(())
    }
    fn load_sys_menu_arg(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let size = r.args().raw::<u32>()?.min(SYS_MENU_ARG_SIZE) as usize;
        let mut data = self.manager.sys_menu_arg().unwrap_or([0; 0x40]).to_vec();
        data.truncate(size);
        r.reply(ResultCode::SUCCESS, 1, 2).static_buffer(0, data);
        Ok(())
    }
    fn store_sys_menu_arg(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(1);
        let mut data = args.static_buffer()?;
        data.resize(SYS_MENU_ARG_SIZE as usize, 0);
        self.manager.set_sys_menu_arg(data.try_into().ok());
        r.reply_ok();
        Ok(())
    }
    fn cancel_library_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let app_exiting = r.args().flag()?;
        self.manager.cancel_library(m, app_exiting)?;
        r.reply_ok();
        Ok(())
    }
    fn send_dsp_sleep(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (from, object) = (app(&mut args)?, args.object()?);
        self.manager.dsp_sleep(m, from, object)?;
        r.reply_ok();
        Ok(())
    }
    fn send_dsp_wake_up(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (from, object) = (app(&mut args)?, args.object()?);
        self.manager.dsp_wake(m, from, object)?;
        r.reply_ok();
        Ok(())
    }
    fn reply_sleep_query(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!("(STUBBED) called, app_id={:03X}", app(&mut r.args())?.0);
        r.reply_ok();
        Ok(())
    }
    fn reply_sleep_notification_complete(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!("(STUBBED) called, app_id={:03X}", app(&mut r.args())?.0);
        r.reply_ok();
        Ok(())
    }
    fn send_capture_buffer_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(1);
        *self.manager.capture_info() = Some(capture_buffer(&args.static_buffer()?)?);
        r.reply_ok();
        Ok(())
    }
    fn receive_capture_buffer_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let size = r.args().raw()?;
        reply_capture(r, self.manager.capture_info().take(), size);
        Ok(())
    }
    fn notify_to_wait(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!("(STUBBED) called, app_id={:03X}", app(&mut r.args())?.0);
        r.reply_ok();
        Ok(())
    }
    fn get_shared_font(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        if !self.font_loaded {
            self.font_loaded = self.load_font(m);
        }
        if !self.font_loaded {
            log::error!("shared font file missing - go dump it from your 3ds");
            r.reply(ResultCode(u32::MAX), 2, 2).raw(0u32).copy_objects(&[None]);
            for hook in m.hooks.guest_error.clone() {
                hook(m, None, "The shared font of the console is missing. It is part of the system files.");
            }
            return Ok(());
        }
        let block = m.kernel.get::<SharedMemory>(self.font.id()).and_then(|font| font.blocks.first());
        let physical = block.map_or(FCRAM_PADDR, |(address, _)| address.0);
        // In the region of old firmware whatever the title was made for: a title and an applet that differ in that can use
        // the font at the same time, and its pointers are for one address only.
        let address = physical - FCRAM_PADDR + LINEAR_HEAP_VADDR;
        if !self.font_relocated {
            let mut font = vec![0; FONT_SIZE as usize];
            m.kernel.read_shared(self.font.id(), 0, &mut font);
            if bcfnt::relocate(&mut font, address).is_none() {
                log::error!("The shared font is damaged");
            }
            m.kernel.write_shared(self.font.id(), 0, &font);
            self.font_relocated = true;
        }
        // (The console finds the address with svcQueryMemory, by the size of the block.)
        r.reply(ResultCode::SUCCESS, 2, 2).raw(address).copy_object(&self.font);
        Ok(())
    }
    fn get_wireless_reboot_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let size = r.args().raw::<u32>()?.min(MAX_WIRELESS_REBOOT_INFO);
        let mut data = self.wireless_reboot_info.clone();
        data.resize(size as usize, 0);
        r.reply(ResultCode::SUCCESS, 1, 2).static_buffer(0, data);
        Ok(())
    }
    fn wrap(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let (input, output, nonce_offset, nonce_size) = wrap_arguments(r, true)?;
        let mut text = input.read_all()?;
        let at = nonce_offset as usize;
        let mut nonce = [0; 12];
        nonce[..nonce_size].copy_from_slice(&text.drain(at..at + nonce_size).collect::<Vec<_>>());
        let key = aes_keys::keys().normal(slot::APT_WRAP).unwrap_or_else(|| {
            log::error!("The key of slot {:#04X} is missing", slot::APT_WRAP);
            [0; 16]
        });
        // The nonce goes to the beginning.
        output.write(0, &nonce[..nonce_size])?;
        output.write(nonce_size as u32, &ccm_encrypt(&key, &nonce, &text))?;
        r.reply(ResultCode::SUCCESS, 1, 4).mapped(&input).mapped(&output);
        Ok(())
    }
    fn unwrap(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        const CANNOT_DECRYPT: ResultCode =
            ResultCode::new(1, ErrorModule::PS, ErrorSummary::WrongArgument, ErrorLevel::Status);
        let (input, output, nonce_offset, nonce_size) = wrap_arguments(r, false)?;
        let data = input.read_all()?;
        let (start, cipher) = data.split_at(nonce_size);
        let mut nonce = [0; 12];
        nonce[..nonce_size].copy_from_slice(start);
        let key = aes_keys::keys().normal(slot::APT_WRAP).unwrap_or_default();
        let mut text = ccm_decrypt(&key, &nonce, cipher);
        let code = if text.is_empty() {
            log::error!("Failed to decrypt data");
            CANNOT_DECRYPT
        } else {
            let at = nonce_offset as usize;
            text.splice(at..at, start.iter().copied());
            output.write(0, &text)?;
            ResultCode::SUCCESS
        };
        r.reply(code, 1, 4).mapped(&input).mapped(&output);
        Ok(())
    }
    fn get_program_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (title_id, medium) = (args.raw::<u64>()?, media(args.raw()?)?);
        // TODO of the C++: the right codes.
        let failed = |error| {
            log::error!("No memory mode or core version of title {title_id:016X}: {error:?}");
            ResultCode::UNKNOWN
        };
        let mut loader = title_launch::open(m, medium, title_id).map_err(failed)?;
        let mode = loader.memory_mode().map_err(failed)?.ok_or(ResultCode::UNKNOWN)?;
        let version = loader.core_version().map_err(failed)?.ok_or(ResultCode::UNKNOWN)?;
        r.reply(ResultCode::SUCCESS, 3, 0).raw(mode as u8).raw(version);
        Ok(())
    }
    fn reboot(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (title_id, medium) = (args.raw::<u64>()?, media(args.raw()?)?);
        args.skip(1);
        // TODO of the C++: the lower half of the title id of the firmware comes after it.
        let mode = MemoryMode::from_raw(args.raw()?);
        title_launch::reboot(m, medium, title_id, mode);
        r.reply_ok();
        Ok(())
    }
    fn get_capture_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let size = r.args().raw()?;
        reply_capture(r, *self.manager.suspended_capture_info(), size);
        Ok(())
    }
    fn applet_utility(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [command, input_size, output_size] = args.raw::<[u32; 3]>()?;
        log::warn!(
            "(STUBBED) called command={command:#010X}, input_size={input_size:#X}, output_size={output_size:#X}"
        );
        let mut out = vec![0u8; output_size as usize];
        // TryLockTransition says whether it did. There are no locks here.
        if command == 6
            && let Some(locked) = out.first_mut()
        {
            *locked = 1;
        }
        r.reply(ResultCode::SUCCESS, 2, 2).raw(ResultCode::SUCCESS.0).static_buffer(0, out);
        Ok(())
    }
    fn get_applet_program_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        const ON_NAND: u32 = 1;
        const ON_SD: u32 = 1 << 1;
        const ON_CARD: u32 = 1 << 2;
        const IS_APPLET: u32 = 1 << 4;
        const IS_NO_APPLET: u32 = 1 << 5;
        const IS_SYSTEM_TITLE: u32 = 1 << 8;
        let [program, flags] = r.args().raw::<[u32; 2]>()?;
        let title_id = if flags & IS_APPLET != 0 {
            let region = m.with::<Cfg, _>(|cfg, m| cfg.region_of_console(m)).unwrap_or_default();
            AppletId(program).title_id_on(region, m.settings.is_new_3ds)
        } else if flags & IS_NO_APPLET != 0 {
            let high: u64 = if flags & IS_SYSTEM_TITLE != 0 { 0x0004_0010 } else { 0x0004_0000 };
            Some(high << 32 | u64::from(program))
        } else {
            None
        };
        // TODO of the C++: the right codes.
        let mut version = Err(ResultCode::UNKNOWN);
        if let Some(title_id) = title_id {
            let bundle = m.with::<Am, _>(|am, _| am.bundle().clone()).unwrap_or_default();
            let installed = |medium| title_infos(&m.dirs, &bundle, medium, &[title_id]).map(|infos| infos[0].version);
            for (_, medium) in
                [(ON_NAND, MediaType::Nand), (ON_SD, MediaType::Sdmc)].iter().filter(|on| flags & on.0 != 0)
            {
                version = version.or_else(|_| installed(*medium));
            }
            if version.is_err() && flags & ON_CARD != 0 {
                let card = m.with::<Fs, _>(|fs, _| fs.registered_gamecard().map(|path| path.to_path_buf())).flatten();
                version = game_card_info(card.as_deref(), title_id).map(|info| info.version);
            }
        }
        let code = version.err().unwrap_or(ResultCode::SUCCESS);
        r.reply(code, 2, 0).raw(version.unwrap_or_default());
        Ok(())
    }
    fn hardware_reset_async(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        title_launch::reset(m);
        r.reply_ok();
        Ok(())
    }
    fn set_app_cpu_time_limit(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let [one, value] = r.args().raw::<[u32; 2]>()?;
        if one != 1 {
            log::error!("This value should be one, but is actually {one}!");
        }
        pm::set_app_cpu_time(m, value)?;
        r.reply_ok();
        Ok(())
    }
    fn get_app_cpu_time_limit(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let one = r.args().raw::<u32>()?;
        if one != 1 {
            log::error!("This value should be one, but is actually {one}!");
        }
        let limit = pm::app_cpu_time(m);
        r.reply(limit.err().unwrap_or(ResultCode::SUCCESS), 2, 0).raw(limit.unwrap_or_default());
        Ok(())
    }
    fn get_startup_argument(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        const OTHER_APP: u8 = 0;
        const RESTART: u8 = 1;
        const OTHER_MEDIUM: u8 = 2;
        let mut args = r.args();
        let (size, kind) = (args.raw::<u32>()?, args.raw::<u8>()?);
        // TODO of the C++: that it depends on the jump like this is a guess.
        let ((current, current_media), (next, next_media)) = self.manager.jump_parameters();
        let has_jumped = current != u64::MAX && next != u64::MAX;
        let arg = if has_jumped { self.manager.take_deliver_arg() } else { None };
        let exists = arg.is_some()
            && match kind {
                OTHER_APP => current != next && current_media == next_media,
                RESTART => current == next,
                OTHER_MEDIUM => current_media != next_media,
                _ => false,
            };
        let mut param = arg.map_or_else(Vec::new, |arg| arg.param);
        param.resize(size.min(0x1000) as usize, 0);
        r.reply(ResultCode::SUCCESS, 2, 2).flag(exists).static_buffer(0, param);
        Ok(())
    }
    fn unknown54(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let medium = self.manager.unknown54(r.args().raw()?)?;
        r.reply(ResultCode::SUCCESS, 2, 0).raw(medium as u32);
        Ok(())
    }
    fn set_screen_capture_post_permission(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.screen_capture_post_permission = r.args().raw::<u32>()? & 0xF;
        r.reply_ok();
        Ok(())
    }
    fn get_screen_capture_post_permission(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.screen_capture_post_permission);
        Ok(())
    }
    fn wakeup_application2(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let (object, buffer) = message(&mut r.args())?;
        self.manager.wake_application(m, object, buffer)?;
        r.reply_ok();
        Ok(())
    }
    fn get_program_id(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let process = r.args().pid()?;
        // 0, and no error, for one that is not known.
        let title = m.with::<Fs, _>(|fs, _| fs.program(process).map(|program| program.program_id)).flatten();
        r.reply(ResultCode::SUCCESS, 3, 0).raw(title.unwrap_or_default());
        Ok(())
    }
    fn get_target_platform(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.manager.target_platform(m));
        Ok(())
    }
    fn check_new3_ds(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        ptm::check_new_3ds(m, r);
        Ok(())
    }
    fn get_application_running_mode(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.manager.running_mode(m));
        Ok(())
    }
    fn is_standard_memory_layout(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mode = m.kernel.memory.mode;
        // 178 MB on a New 3DS are not, and all but 64 MB on an Old 3DS.
        let standard = if m.settings.is_new_3ds { mode != MemoryMode::NewDev1 } else { mode == MemoryMode::Prod };
        r.reply(ResultCode::SUCCESS, 2, 0).flag(standard);
        Ok(())
    }
    fn is_title_allowed(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        // All are.
        r.reply(ResultCode::SUCCESS, 2, 0).flag(true);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::testing::Rig;
    use cal3ds_api::VAddr;
    use cal3ds_kernel::ipc::{copy_handles, header, static_buffer};

    const APPLICATION: u32 = 0x300;
    const REQUEST: u32 = SignalType::Request as u32;

    #[test]
    fn an_application_registers_is_woken_and_gets_its_parameters_once() {
        let mut rig = Rig::new();
        cal3ds_kernel::framework::install::<Apt>(&mut rig.m);
        let apt = rig.connect("APT:U").unwrap();
        let at = rig.memory();
        let registered = |rig: &mut Rig| rig.call(&apt, &[header(9, 1, 0), APPLICATION])[1..3].to_vec();
        assert_eq!(registered(&mut rig), [0, 0]);

        let reply = rig.call(&apt, &[header(2, 2, 0), APPLICATION, 0]);
        assert_eq!((reply[1], reply[2]), (0, copy_handles(2)), "{reply:08X?}");
        assert!(reply[3] != 0 && reply[4] != 0 && reply[3] != reply[4]);
        assert_eq!(registered(&mut rig), [0, 1]);
        assert_ne!(rig.call(&apt, &[header(2, 2, 0), APPLICATION, 0])[1], 0, "the slot is taken");

        // The first one to register is woken by the module itself. A glance leaves the parameter there.
        let out = VAddr(at.0 + 0x800);
        rig.receive_static(0, 0x20, out);
        for command in [0xE, 0xE, 0xD] {
            let reply = rig.call(&apt, &[header(command, 2, 0), APPLICATION, 0x20]);
            assert_eq!(reply[1..5], [0, 0, SignalType::Wakeup as u32, 0], "{command:X}");
        }
        assert_ne!(rig.call(&apt, &[header(0xD, 2, 0), APPLICATION, 0x20])[1], 0, "it was received");

        // The reply has the size asked for, and says how much of it was sent.
        rig.space().write_block(at, &[0xAB; 16]);
        rig.space().write_block(out, &[0xFF; 0x20]);
        let message = [header(0xC, 4, 4), APPLICATION, APPLICATION, REQUEST, 16, copy_handles(1), 0];
        let send = [&message[..], &[static_buffer(16, 0), at.0]].concat();
        assert_eq!(rig.call(&apt, &send)[1], 0);
        assert_ne!(rig.call(&apt, &send)[1], 0, "one waits already");
        let reply = rig.call(&apt, &[header(0xD, 2, 0), APPLICATION, 0x20]);
        assert_eq!(reply[1..5], [0, APPLICATION, REQUEST, 16]);
        let mut data = [0; 0x20];
        rig.space().read_block(out, &mut data);
        assert_eq!((data[..16].to_vec(), data[16..].to_vec()), (vec![0xAB; 16], vec![0; 16]));
        let unknown = [&[message[0], APPLICATION, APPLICATION, 0x99], &send[4..]].concat();
        assert_eq!(rig.call(&apt, &unknown)[1], INVALID_ARGUMENT.0);
    }
}
