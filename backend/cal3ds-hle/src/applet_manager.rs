// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-apt-manager`: AppletManager and NS title launch.
//!
//! Which applets run, the messages between them, and the start and stop of titles. `apt` translates its commands to
//! these calls. A method that wakes or signals the guest takes the machine; `Apt` is off the stack of
//! `Machine::with` then, so an applet gets the manager as an argument.

use bytemuck::{Pod, Zeroable};
use cal3ds_api::{KRef, KResult, ObjId, State, StateError, StateReader, StateWriter};
use cal3ds_fs::archive::MediaType;
use cal3ds_kernel::Machine;

use crate::applets::HostReply;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u32)]
pub enum SignalType {
    #[default]
    None,
    Wakeup,
    Request,
    Response,
    Exit,
    Message,
    HomeButtonSingle,
    HomeButtonDouble,
    DspSleep,
    DspWakeup,
    WakeupByExit,
    WakeupByPause,
    WakeupByCancel,
    WakeupByCancelAll,
    WakeupByPowerButtonClick,
    WakeupToJumpHome,
    RequestForSysApplet,
    WakeupToLaunchApplication,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u32)]
pub enum Notification {
    #[default]
    None,
    HomeButtonSingle,
    HomeButtonDouble,
    SleepQuery,
    SleepCancelledByOpen,
    SleepAccepted,
    SleepAwake,
    Shutdown,
    PowerButtonClick,
    PowerButtonClear,
    TrySleep,
    OrderToClose,
}

/// Applet number. The guest can send any, so this is no enum.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Hash)]
#[repr(transparent)]
pub struct AppletId(pub u32);

impl AppletId {
    pub const NONE: Self = Self(0);
    pub const HOME_MENU: Self = Self(0x101);
    pub const ALTERNATE_MENU: Self = Self(0x103);
    pub const CAMERA: Self = Self(0x110);
    pub const FRIEND_LIST: Self = Self(0x112);
    pub const GAME_NOTES: Self = Self(0x113);
    pub const INTERNET_BROWSER: Self = Self(0x114);
    pub const INSTRUCTION_MANUAL: Self = Self(0x115);
    pub const NOTIFICATIONS: Self = Self(0x116);
    pub const MIIVERSE: Self = Self(0x117);
    pub const MIIVERSE_POST: Self = Self(0x118);
    pub const AMIIBO_SETTINGS: Self = Self(0x119);
    pub const SOFTWARE_KEYBOARD_1: Self = Self(0x201);
    pub const ED_1: Self = Self(0x202);
    pub const ERROR: Self = Self(0x206);
    pub const MINT: Self = Self(0x207);
    pub const APPLICATION: Self = Self(0x300);
    pub const TIGER: Self = Self(0x301);
    pub const SOFTWARE_KEYBOARD_2: Self = Self(0x401);
    pub const ED_2: Self = Self(0x402);
    pub const ERROR_2: Self = Self(0x406);
    pub const MINT_2: Self = Self(0x407);
    pub const ANY_SYSTEM: Self = Self(0x100);
    pub const ANY_SYSTEM_LIBRARY: Self = Self(0x200);
    pub const ANY_LIBRARY: Self = Self(0x400);

    pub const fn kind(self) -> u32 {
        self.0 & 0xF00
    }
    pub fn title_id(self, region: u32) -> Option<u64> {
        todo!("svc-a-apt-manager")
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum AppletPos {
    Application = 0,
    Library = 1,
    System = 2,
    SysLibrary = 3,
    Resident = 4,
    AutoLibrary = 5,
    Invalid = 0xFF,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct AppletAttributes(pub u32);

impl AppletAttributes {
    pub const fn position(self) -> u32 {
        self.0 & 7
    }
    pub const fn no_exit_on_system_applet(self) -> bool {
        self.0 >> 28 & 1 != 0
    }
    pub const fn is_home_menu(self) -> bool {
        self.0 >> 29 & 1 != 0
    }
}

/// One message. Holds a reference on the object it carries.
#[derive(Clone, Default)]
pub struct MessageParameter {
    pub sender: AppletId,
    pub destination: AppletId,
    pub signal: SignalType,
    pub object: Option<KRef>,
    pub buffer: Vec<u8>,
}

/// What a title leaves for the one it jumps to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliverArg {
    pub param: Vec<u8>,
    pub hmac: Vec<u8>,
    pub source_program_id: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum JumpFlags {
    UseInput,
    UseStored,
    UseCurrent,
}

/// Layout of the screens for the picture of a suspended title.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct CaptureBufferInfo {
    pub size: u32,
    pub is_3d: u8,
    pub padding: [u8; 3],
    pub top_left: u32,
    pub top_right: u32,
    pub top_format: u32,
    pub bottom_left: u32,
    pub bottom_right: u32,
    pub bottom_format: u32,
}
const _: () = assert!(size_of::<CaptureBufferInfo>() == 0x20);

#[derive(Clone, Copy, Debug)]
pub struct AppletInfo {
    pub title_id: u64,
    pub media: MediaType,
    pub registered: bool,
    pub loaded: bool,
    pub attributes: AppletAttributes,
}

#[derive(Clone, Copy, Debug)]
pub struct ManagerInfo {
    pub active_position: AppletPos,
    pub requested: AppletId,
    pub home_menu: AppletId,
    pub active: AppletId,
}

pub struct AppletManager {
    _private: (),
}

impl State for AppletManager {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-a-apt-manager")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-a-apt-manager")
    }
}

impl AppletManager {
    /// Also starts the two timing events: HLE applets, and the HOME and power buttons.
    pub fn new(m: &mut Machine) -> Self {
        todo!("svc-a-apt-manager")
    }
    /// The answer of the host to a keyboard or Mii request of an HLE applet.
    pub fn host_reply(&mut self, reply: HostReply) {
        todo!("svc-a-apt-manager")
    }
    pub fn take_host_reply(&mut self) -> Option<HostReply> {
        todo!("svc-a-apt-manager")
    }
    /// Work the guest cannot see in a state: no save state is taken while this holds.
    pub fn has_active_applet(&self) -> bool {
        todo!("svc-a-apt-manager")
    }

    pub fn send(&mut self, m: &mut Machine, parameter: MessageParameter) -> KResult {
        todo!("svc-a-apt-manager")
    }
    /// Replaces a message nobody took.
    pub fn cancel_and_send(&mut self, m: &mut Machine, parameter: MessageParameter) {
        todo!("svc-a-apt-manager")
    }
    pub fn glance(&mut self, m: &mut Machine, app: AppletId) -> KResult<MessageParameter> {
        todo!("svc-a-apt-manager")
    }
    pub fn receive(&mut self, m: &mut Machine, app: AppletId) -> KResult<MessageParameter> {
        todo!("svc-a-apt-manager")
    }
    pub fn cancel(&mut self, sender: Option<AppletId>, receiver: Option<AppletId>) -> bool {
        todo!("svc-a-apt-manager")
    }

    /// Attributes, state and the lock.
    pub fn lock_handle(
        &mut self,
        m: &mut Machine,
        attributes: AppletAttributes,
    ) -> KResult<(AppletAttributes, u32, ObjId)> {
        todo!("svc-a-apt-manager")
    }
    /// Notification and parameter event.
    pub fn initialize(
        &mut self,
        m: &mut Machine,
        app: AppletId,
        attributes: AppletAttributes,
    ) -> KResult<(ObjId, ObjId)> {
        todo!("svc-a-apt-manager")
    }
    pub fn enable(&mut self, m: &mut Machine, attributes: AppletAttributes) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn finalize(&mut self, m: &mut Machine, app: AppletId) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn registered_count(&self) -> u32 {
        todo!("svc-a-apt-manager")
    }
    pub fn is_registered(&self, app: AppletId) -> bool {
        todo!("svc-a-apt-manager")
    }
    pub fn attributes(&self, app: AppletId) -> KResult<AppletAttributes> {
        todo!("svc-a-apt-manager")
    }
    pub fn inquire_notification(&mut self, app: AppletId) -> KResult<Notification> {
        todo!("svc-a-apt-manager")
    }
    pub fn notify(&mut self, m: &mut Machine, notification: Notification) -> KResult {
        todo!("svc-a-apt-manager")
    }

    pub fn prepare_library(&mut self, m: &mut Machine, app: AppletId) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn preload_library(&mut self, m: &mut Machine, app: AppletId) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn finish_preloading_library(&mut self, app: AppletId) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn start_library(&mut self, m: &mut Machine, app: AppletId, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn prepare_close_library(&mut self, not_pause: bool, exiting: bool, jump_home: bool) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn close_library(&mut self, m: &mut Machine, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn cancel_library(&mut self, m: &mut Machine, app_exiting: bool) -> KResult {
        todo!("svc-a-apt-manager")
    }

    pub fn dsp_sleep(&mut self, m: &mut Machine, from: AppletId, object: Option<KRef>) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn dsp_wake(&mut self, m: &mut Machine, from: AppletId, object: Option<KRef>) -> KResult {
        todo!("svc-a-apt-manager")
    }

    pub fn prepare_system(&mut self, app: AppletId) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn start_system(&mut self, m: &mut Machine, app: AppletId, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn prepare_close_system(&mut self) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn close_system(&mut self, m: &mut Machine, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn order_close_system(&mut self, m: &mut Machine) -> KResult {
        todo!("svc-a-apt-manager")
    }

    pub fn prepare_jump_home(&mut self) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn jump_home(&mut self, m: &mut Machine, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn prepare_leave_home(&mut self) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn leave_home(&mut self, m: &mut Machine, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        todo!("svc-a-apt-manager")
    }

    pub fn order_close_application(&mut self, m: &mut Machine) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn prepare_close_application(&mut self, m: &mut Machine, return_to_system: bool) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn close_application(&mut self, m: &mut Machine, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn prepare_jump(&mut self, m: &mut Machine, title_id: u64, media: MediaType, flags: JumpFlags) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn jump(&mut self, m: &mut Machine, arg: DeliverArg) -> KResult {
        todo!("svc-a-apt-manager")
    }
    /// Current title, next title.
    pub fn jump_parameters(&self) -> ((u64, MediaType), (u64, MediaType)) {
        todo!("svc-a-apt-manager")
    }
    pub fn prepare_application(&mut self, title_id: u64, media: MediaType) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn start_application(&mut self, m: &mut Machine, parameter: Vec<u8>, hmac: Vec<u8>, paused: bool) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn wake_application(&mut self, m: &mut Machine, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn cancel_application(&mut self) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn prepare_newest_home(&mut self) -> KResult {
        todo!("svc-a-apt-manager")
    }
    pub fn start_newest_home(&mut self, m: &mut Machine) -> KResult {
        todo!("svc-a-apt-manager")
    }

    pub fn manager_info(&self, position: AppletPos) -> KResult<ManagerInfo> {
        todo!("svc-a-apt-manager")
    }
    pub fn applet_info(&self, m: &Machine, app: AppletId) -> KResult<AppletInfo> {
        todo!("svc-a-apt-manager")
    }
    pub fn program_id_for_debug(&mut self, app: AppletId, title_id: u64, media: MediaType) {
        todo!("svc-a-apt-manager")
    }
    pub fn target_platform(&self, m: &Machine) -> u8 {
        todo!("svc-a-apt-manager")
    }
    pub fn running_mode(&self, m: &Machine) -> u8 {
        todo!("svc-a-apt-manager")
    }

    pub fn take_deliver_arg(&mut self) -> Option<DeliverArg> {
        todo!("svc-a-apt-manager")
    }
    pub fn set_deliver_arg(&mut self, arg: Option<DeliverArg>) {
        todo!("svc-a-apt-manager")
    }
    pub fn sys_menu_arg(&self) -> Option<[u8; 0x40]> {
        todo!("svc-a-apt-manager")
    }
    pub fn set_sys_menu_arg(&mut self, arg: Option<[u8; 0x40]>) {
        todo!("svc-a-apt-manager")
    }
    pub fn capture_info(&mut self) -> &mut Option<CaptureBufferInfo> {
        todo!("svc-a-apt-manager")
    }
    /// The one `APT:SendCaptureBufferInfo` keeps for a suspended title.
    pub fn suspended_capture_info(&mut self) -> &mut Option<CaptureBufferInfo> {
        todo!("svc-a-apt-manager")
    }
}
