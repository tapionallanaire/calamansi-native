// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-apt-ipc`: APT:A/S/U and NS:C/S commands, shared font, BCFNT.
//!
//! `APT:A`, `APT:S` and `APT:U`. The state machine behind them is `applet_manager`.

use crate::applet_manager::AppletManager;
use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;

pub struct Apt {
    _private: (),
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
        todo!("svc-a-apt-ipc")
    }
}
impl State for Apt {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-a-apt-ipc")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-a-apt-ipc")
    }
}
impl Apt {
    pub fn manager(&mut self) -> &mut AppletManager {
        todo!("svc-a-apt-ipc")
    }
    /// What a chainloading title leaves behind for the next one; `Backend` carries it over a reset.
    pub fn wireless_reboot_info(&self) -> &[u8] {
        todo!("svc-a-apt-ipc")
    }
    pub fn set_wireless_reboot_info(&mut self, info: Vec<u8>) {
        todo!("svc-a-apt-ipc")
    }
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
        todo!("svc-a-apt-ipc")
    }
    fn initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn enable(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn finalize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn get_applet_man_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn get_applet_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn count_registered_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn is_registered(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn get_attribute(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn inquire_notification(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn send_parameter(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn receive_parameter(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn glance_parameter(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn cancel_parameter(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn map_program_id_for_debug(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn prepare_to_start_application(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn preload_library_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn finish_preloading_library_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn prepare_to_start_library_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn prepare_to_start_system_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn prepare_to_start_newest_home_menu(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn start_application(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn wakeup_application(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn cancel_application(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn start_library_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn start_system_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn start_newest_home_menu(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn order_to_close_application(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn prepare_to_close_application(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn prepare_to_close_library_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn prepare_to_close_system_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn close_application(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn close_library_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn close_system_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn order_to_close_system_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn prepare_to_jump_to_home_menu(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn jump_to_home_menu(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn prepare_to_leave_home_menu(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn leave_home_menu(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn prepare_to_do_application_jump(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn do_application_jump(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn get_program_id_on_application_jump(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn send_deliver_arg(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn receive_deliver_arg(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn load_sys_menu_arg(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn store_sys_menu_arg(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn cancel_library_applet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn send_dsp_sleep(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn send_dsp_wake_up(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn reply_sleep_query(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn reply_sleep_notification_complete(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn send_capture_buffer_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn receive_capture_buffer_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn notify_to_wait(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn get_shared_font(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn get_wireless_reboot_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn wrap(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn unwrap(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn get_program_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn reboot(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn get_capture_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn applet_utility(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn get_applet_program_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn hardware_reset_async(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn set_app_cpu_time_limit(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn get_app_cpu_time_limit(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn get_startup_argument(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn unknown54(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn set_screen_capture_post_permission(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn get_screen_capture_post_permission(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn wakeup_application2(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn get_program_id(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn get_target_platform(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn check_new3_ds(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn get_application_running_mode(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn is_standard_memory_layout(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn is_title_allowed(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
}
