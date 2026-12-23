// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/apt/applet_manager.cpp and errors.h. Copyright Citra / Azahar Emulator
// Project contributors.
//! Unit `svc-a-apt-manager`: AppletManager and NS title launch.
//!
//! Which applets run, the messages between them, and the start and stop of titles. `apt` translates its commands to
//! these calls. A method that wakes or signals the guest takes the machine; `Apt` is off the stack of
//! `Machine::with` then, so an applet gets the manager as an argument.
//!
//! There are four places: application, system applet, HOME menu and library applet. Each has the program that registered
//! itself for it, and one of them is active. A program that hands over to another prepares that, starts it with a message,
//! and is woken by a message when the other one closes. There is room for one message, which waits until its receiver takes
//! it. The library applets of this crate do not run in the console: they get their messages at once.
//!
//! Where this differs from the C++:
//!
//! - A command in the wrong order, or with values that do not exist, gets an error. The C++ ends the program.
//! - A library applet that closed, and is prepared again before the next update has removed it, is made anew. The C++ takes
//!   the old one, which has no place any more.
//! - The HOME and power buttons are not read in a frame of Run-Ahead, or a press would be lost with the frame. Nor does
//!   such a frame leave a request for the run loop.
//! - A state has the library applets of this crate too.

mod capture;
mod state;
#[cfg(test)]
mod tests;
mod titles;

use bytemuck::{Pod, Zeroable};
use cal3ds_api::host::button;
use cal3ds_api::{ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ObjId, ResultCode};
use cal3ds_common::speculation;
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::title_paths;
use cal3ds_kernel::machine::ShutdownRequest;
use cal3ds_kernel::process::{CodeSet, MemoryMode, Process};
use cal3ds_kernel::timing::us_to_cycles;
use cal3ds_kernel::{EventId, Machine, Reset};
use std::collections::VecDeque;

use crate::applets::{self, Applet, HostReply};
use crate::apt::Apt;
use crate::cfg::Cfg;
use crate::hid::Hid;
use crate::title_launch;

/// `Service::APT::ErrCodes`, and what else the manager answers.
pub mod codes {
    use super::*;

    const fn applet(description: u32, summary: ErrorSummary, level: ErrorLevel) -> ResultCode {
        ResultCode::new(description, ErrorModule::Applet, summary, level)
    }
    const fn state(description: u32) -> ResultCode {
        applet(description, ErrorSummary::InvalidState, ErrorLevel::Status)
    }
    /// A message still waits for its receiver.
    pub const PARAMETER_PRESENT: ResultCode = state(2);
    /// No program is in the place, or not one of the right kind.
    pub const INVALID_APPLET_SLOT: ResultCode = state(4);
    pub const INCORRECT_MEMORY_MODE: ResultCode = state(5);
    pub const APP_NOT_RUNNING: ResultCode = applet(11, ErrorSummary::InvalidState, ErrorLevel::Permanent);
    pub const ALREADY_EXISTS: ResultCode = state(ErrorDescription::AlreadyExists as u32);
    /// 0xC8A0CFF0: something else is being prepared.
    pub const BUSY: ResultCode = state(ErrorDescription::Busy as u32);
    pub const NO_DATA: ResultCode = state(ErrorDescription::NoData as u32);
    pub const NOT_FOUND: ResultCode =
        applet(ErrorDescription::NotFound as u32, ErrorSummary::NotFound, ErrorLevel::Status);
    /// For an applet that is not installed. What the console says is not known.
    pub const NO_SUCH_APPLET: ResultCode =
        applet(ErrorDescription::NotFound as u32, ErrorSummary::NotSupported, ErrorLevel::Permanent);
    /// Of command 0x54.
    pub const INVALID_ARGUMENT: ResultCode = applet(10, ErrorSummary::InvalidArgument, ErrorLevel::Usage);
}
use codes::*;

/// How often the applets of this crate and the buttons are looked after, in microseconds.
const UPDATE_INTERVAL_US: i64 = 16_666;

/// In `Machine::ext` while the title runs that sets the console up over Artic. The applets it starts are then those of the
/// console's region and not of the title's.
pub struct InitialSetup;

/// In `Machine::ext`: the timing events, for when `Apt` is not in the machine.
#[derive(Clone, Copy)]
struct UpdateEvents {
    applet: EventId,
    button: EventId,
}
/// An event came while a call into `Apt` was on the stack. It must not be the last one.
fn try_again(m: &mut Machine, which: fn(&UpdateEvents) -> EventId, data: u64, late: i64) {
    if let Some(event) = m.ext.get::<UpdateEvents>().map(which) {
        m.timing.schedule(us_to_cycles(UPDATE_INTERVAL_US) - late, event, data, None);
    }
}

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
impl SignalType {
    const ALL: [Self; 18] = [
        Self::None,
        Self::Wakeup,
        Self::Request,
        Self::Response,
        Self::Exit,
        Self::Message,
        Self::HomeButtonSingle,
        Self::HomeButtonDouble,
        Self::DspSleep,
        Self::DspWakeup,
        Self::WakeupByExit,
        Self::WakeupByPause,
        Self::WakeupByCancel,
        Self::WakeupByCancelAll,
        Self::WakeupByPowerButtonClick,
        Self::WakeupToJumpHome,
        Self::RequestForSysApplet,
        Self::WakeupToLaunchApplication,
    ];
    pub fn from_raw(raw: u32) -> Option<Self> {
        Self::ALL.get(raw as usize).copied()
    }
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
impl Notification {
    const ALL: [Self; 12] = [
        Self::None,
        Self::HomeButtonSingle,
        Self::HomeButtonDouble,
        Self::SleepQuery,
        Self::SleepCancelledByOpen,
        Self::SleepAccepted,
        Self::SleepAwake,
        Self::Shutdown,
        Self::PowerButtonClick,
        Self::PowerButtonClear,
        Self::TrySleep,
        Self::OrderToClose,
    ];
    pub fn from_raw(raw: u32) -> Option<Self> {
        Self::ALL.get(raw as usize).copied()
    }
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
impl AppletPos {
    /// Numbers that do not exist are `Invalid`.
    pub const fn from_raw(raw: u32) -> Self {
        match raw {
            0 => Self::Application,
            1 => Self::Library,
            2 => Self::System,
            3 => Self::SysLibrary,
            4 => Self::Resident,
            5 => Self::AutoLibrary,
            _ => Self::Invalid,
        }
    }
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
    const fn pos(self) -> AppletPos {
        AppletPos::from_raw(self.position())
    }
    const fn with_pos(self, pos: AppletPos) -> Self {
        Self(self.0 & !7 | pos as u32)
    }
    /// The place it is for. `None` for a resident applet and for numbers that do not exist.
    fn slot(self) -> Option<Slot> {
        match self.pos() {
            AppletPos::Application => Some(Slot::Application),
            AppletPos::Library | AppletPos::SysLibrary | AppletPos::AutoLibrary => Some(Slot::LibraryApplet),
            // The HOME menu is a system applet, but it runs beside others.
            AppletPos::System if self.is_home_menu() => Some(Slot::HomeMenu),
            AppletPos::System => Some(Slot::SystemApplet),
            AppletPos::Resident | AppletPos::Invalid => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
enum Slot {
    Application,
    SystemApplet,
    HomeMenu,
    LibraryApplet,
}
impl Slot {
    const ALL: [Self; 4] = [Self::Application, Self::SystemApplet, Self::HomeMenu, Self::LibraryApplet];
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
    /// `u64::MAX` if no title jumped.
    pub source_program_id: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum JumpFlags {
    /// Into the title that is named.
    #[default]
    UseInput,
    /// Not implemented, as in the C++.
    UseStored,
    /// Into the running title.
    UseCurrent,
}

/// Layout of the screens for the picture of a suspended title.
///
/// The offsets are into the memory of APT that the picture goes to. The formats are 0 to 4 for R8G8B8A8, R8G8B8, R5G6B5,
/// R5G5B5A1 and R4G4B4A4, and `u32::MAX` if the screen does not matter.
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

/// `None` in `media` is for an application that `start_application` did not start.
struct Place {
    id: AppletId,
    title_id: u64,
    media: Option<MediaType>,
    registered: bool,
    loaded: bool,
    attributes: AppletAttributes,
    notification: Notification,
    notification_event: KRef,
    parameter_event: KRef,
}
impl Place {
    fn new(m: &mut Machine) -> Self {
        Self {
            id: AppletId::NONE,
            title_id: 0,
            media: Some(MediaType::Nand),
            registered: false,
            loaded: false,
            attributes: AppletAttributes(0),
            notification: Notification::None,
            notification_event: m.kernel.create_event(Reset::OneShot, "APT:Notification"),
            parameter_event: m.kernel.create_event(Reset::OneShot, "APT:Parameter"),
        }
    }
    /// The program is gone.
    fn reset(&mut self) {
        self.id = AppletId::NONE;
        self.registered = false;
        self.title_id = 0;
        self.attributes = AppletAttributes(0);
    }
    /// A guess for what APT did not start.
    fn media(&self) -> MediaType {
        self.media.unwrap_or_else(|| title_paths::media_type(self.title_id))
    }
}

/// Current and next title of a jump. `u64::MAX` for none.
#[derive(Clone, Copy)]
struct Jump {
    next: (u64, MediaType),
    flags: JumpFlags,
    current: (u64, MediaType),
}
impl Default for Jump {
    fn default() -> Self {
        let none = (u64::MAX, MediaType::Nand);
        Self { next: none, flags: JumpFlags::UseInput, current: none }
    }
}

/// A library applet of this crate.
struct HostApplet {
    parent: AppletId,
    applet: Box<dyn Applet>,
}

pub struct AppletManager {
    lock: KRef,
    /// By [`Slot`].
    places: [Place; 4],
    active: Option<Slot>,

    /// For the next `glance` or `receive`.
    next_parameter: Option<MessageParameter>,
    /// For a program that has not registered itself yet.
    delayed_parameter: Option<MessageParameter>,

    jump: Jump,
    /// The application that is prepared.
    start: Option<(u64, MediaType)>,
    deliver_arg: Option<DeliverArg>,
    sys_menu_arg: Option<[u8; 0x40]>,
    home_menu_to_start: Option<u64>,
    /// Where the next application that registers itself was started from.
    next_app_media: Option<MediaType>,

    capture_info: Option<CaptureBufferInfo>,
    suspended_capture_info: Option<CaptureBufferInfo>,
    /// Picture of the suspended title. Empty until one was taken, because most games never need it.
    picture: Vec<u8>,

    library_launcher: Option<Slot>,
    library_closing_signal: SignalType,
    prepared_library: AppletId,
    system_launcher: Option<Slot>,
    jumped_home_from: Option<Slot>,
    closing_system: bool,
    closing_application: bool,
    application_cancelled: bool,
    /// Who goes on when the application has closed.
    application_close_target: Option<Slot>,
    /// Nothing sets it yet, as in the C++.
    new_3ds_mode_blocked: bool,

    applets: Vec<HostApplet>,
    host_replies: VecDeque<HostReply>,
    applet_event: EventId,

    button_event: EventId,
    /// HOME and power at the last look. `None` while nobody wants them. Belongs to the devices of the host, so it is not
    /// part of a state.
    buttons: Option<[bool; 2]>,
}

/// Whether this is a frame of Run-Ahead, which has to be emulated again then: what follows cannot be undone.
fn aborts_speculation() -> bool {
    let active = speculation::is_active();
    if active {
        speculation::note_abort();
    }
    active
}

pub(crate) fn request_shutdown(m: &mut Machine) {
    if !aborts_speculation() {
        m.ext.insert(ShutdownRequest);
    }
}

/// Starts the applet that a program asks for, if it is installed on the console.
fn launch_applet(m: &mut Machine, app: AppletId) -> bool {
    let of_console = m.ext.get::<InitialSetup>().is_some();
    launch_applet_of(m, app, of_console)
}
/// The one of the console's region, or of the title's.
fn launch_applet_of(m: &mut Machine, app: AppletId, of_console: bool) -> bool {
    let region = m.with::<Cfg, _>(|cfg, m| if of_console { cfg.region_of_console(m) } else { cfg.region(m) });
    // `cfg` can be the console's own.
    let region = region.unwrap_or(m.settings.region_value.max(0) as u32);
    match app.title_id_on(region, m.settings.is_new_3ds) {
        Some(title) => title_launch::launch(m, MediaType::Nand, title).is_ok(),
        None => {
            log::error!("There is no title for the applet {:03X} in region {region}", app.0);
            false
        }
    }
}

impl AppletManager {
    /// Also starts the two timing events: HLE applets, and the HOME and power buttons.
    pub fn new(m: &mut Machine) -> Self {
        let applet_event = m.register_event("HLE Applet Update Event", |m, id, late| {
            if m.with::<Apt, _>(|apt, m| apt.manager().update_applet(m, AppletId(id as u32), late)).is_none() {
                try_again(m, |events| events.applet, id, late);
            }
        });
        let button_event = m.register_event("APT Button Update Event", |m, _, late| {
            if m.with::<Apt, _>(|apt, m| apt.manager().update_buttons(m, late)).is_none() {
                try_again(m, |events| events.button, 0, late);
            }
        });
        m.ext.insert(UpdateEvents { applet: applet_event, button: button_event });
        m.timing.schedule(us_to_cycles(UPDATE_INTERVAL_US), button_event, 0, None);
        Self {
            lock: m.kernel.create_mutex(None, "APT_U:Lock"),
            places: Slot::ALL.map(|_| Place::new(m)),
            active: None,
            next_parameter: None,
            delayed_parameter: None,
            jump: Jump::default(),
            start: None,
            deliver_arg: None,
            sys_menu_arg: None,
            home_menu_to_start: None,
            next_app_media: None,
            capture_info: None,
            suspended_capture_info: None,
            picture: Vec::new(),
            library_launcher: None,
            library_closing_signal: SignalType::None,
            prepared_library: AppletId::NONE,
            system_launcher: None,
            jumped_home_from: None,
            closing_system: false,
            closing_application: false,
            application_cancelled: false,
            application_close_target: None,
            new_3ds_mode_blocked: false,
            applets: Vec::new(),
            host_replies: VecDeque::new(),
            applet_event,
            button_event,
            buttons: None,
        }
    }
    /// The answer of the host to a keyboard or Mii request of an HLE applet.
    pub fn host_reply(&mut self, reply: HostReply) {
        self.host_replies.push_back(reply);
    }
    pub fn take_host_reply(&mut self) -> Option<HostReply> {
        self.host_replies.pop_front()
    }
    /// Work the guest cannot see in a state: no save state is taken while this holds.
    pub fn has_active_applet(&self) -> bool {
        !self.applets.is_empty()
            || self.place(Slot::LibraryApplet).registered
            || self.place(Slot::SystemApplet).registered
            || !matches!(self.active, Some(Slot::Application) | None)
    }

    fn place(&self, slot: Slot) -> &Place {
        &self.places[slot as usize]
    }
    fn place_mut(&mut self, slot: Slot) -> &mut Place {
        &mut self.places[slot as usize]
    }
    fn id_in(&self, slot: Option<Slot>) -> AppletId {
        slot.map_or(AppletId::NONE, |slot| self.place(slot).id)
    }
    fn is_taken(&self, slot: Slot) -> bool {
        self.place(slot).id != AppletId::NONE
    }
    /// `GetAppletSlotFromId`. An applet that has no program yet has no place.
    fn slot_of(&self, app: AppletId) -> Option<Slot> {
        let taken = |slot| self.is_taken(slot).then_some(slot);
        match app {
            AppletId::APPLICATION => taken(Slot::Application),
            // The HOME menu is one too, but has its own place, so that it can run beside another.
            AppletId::ANY_SYSTEM => taken(Slot::SystemApplet).or(taken(Slot::HomeMenu)),
            AppletId::HOME_MENU | AppletId::ALTERNATE_MENU => taken(Slot::HomeMenu),
            AppletId::ANY_LIBRARY | AppletId::ANY_SYSTEM_LIBRARY => {
                let wanted = if app == AppletId::ANY_LIBRARY { AppletPos::Library } else { AppletPos::SysLibrary };
                taken(Slot::LibraryApplet).filter(|slot| self.place(*slot).attributes.pos() == wanted)
            }
            // `NONE` finds the first empty place, as in the C++.
            _ => Slot::ALL.into_iter().find(|slot| self.place(*slot).id == app),
        }
    }
    fn slot_at(&self, position: AppletPos) -> Option<Slot> {
        self.slot_of(match position {
            AppletPos::Application => AppletId::APPLICATION,
            AppletPos::Library => AppletId::ANY_LIBRARY,
            AppletPos::System => AppletId::ANY_SYSTEM,
            AppletPos::SysLibrary => AppletId::ANY_SYSTEM_LIBRARY,
            AppletPos::Resident | AppletPos::AutoLibrary | AppletPos::Invalid => return None,
        })
    }
    /// The place of `app`, if its program has registered itself.
    fn registered(&self, app: AppletId) -> KResult<Slot> {
        self.slot_of(app).filter(|slot| self.place(*slot).registered).ok_or(NOT_FOUND)
    }
    /// The position of the active program.
    fn active_position(&self) -> Option<AppletPos> {
        self.active.filter(|slot| self.is_taken(*slot)).map(|slot| self.place(slot).attributes.pos())
    }
    fn needs_no_parameter(&self) -> KResult {
        if self.next_parameter.is_some() { Err(PARAMETER_PRESENT) } else { Ok(()) }
    }

    pub fn send(&mut self, m: &mut Machine, parameter: MessageParameter) -> KResult {
        self.needs_no_parameter().inspect_err(|_| {
            let (from, to) = (parameter.sender.0, parameter.destination.0);
            log::warn!("Parameter from {from:03X} to {to:03X} blocked by pending parameter.");
        })?;
        self.cancel_and_send(m, parameter);
        Ok(())
    }
    /// Replaces a message nobody took.
    pub fn cancel_and_send(&mut self, m: &mut Machine, parameter: MessageParameter) {
        log::debug!(
            "Sending parameter from {:03X} to {:03X} with signal {:?} and size {:#X}",
            parameter.sender.0,
            parameter.destination.0,
            parameter.signal,
            parameter.buffer.len()
        );
        // An applet of this crate gets it at once. It has the manager meanwhile, so it is out of its place.
        if let Some(mut host) = self.take_applet(parameter.destination) {
            let _ = host.applet.receive(self, m, parameter);
            self.applets.push(host);
            return;
        }

        let mut parameter = parameter;
        if parameter.signal == SignalType::RequestForSysApplet {
            // APT answers this one itself.
            log::debug!("Replying to RequestForSysApplet from {:03X}", parameter.sender.0);
            if let Some(info) = parameter.buffer.get(..size_of::<CaptureBufferInfo>()) {
                let info = bytemuck::pod_read_unaligned(info);
                self.suspended_capture_info = Some(info);
                capture::take(m, &info, &mut self.picture);
                capture::show(m, &mut self.picture);
            }
            parameter = MessageParameter {
                sender: parameter.destination,
                destination: parameter.sender,
                signal: SignalType::Response,
                ..Default::default()
            };
        } else if parameter.sender.kind() == AppletId::ANY_SYSTEM.0
            && parameter.destination.kind() == AppletId::APPLICATION.0
        {
            // A system applet cannot give an application an object: APT makes the handle 0.
            parameter.object = None;
        }

        match self.slot_of(parameter.destination) {
            Some(slot) => m.signal(self.place(slot).parameter_event.id()),
            None => log::debug!("No applet was registered with ID {:03X}", parameter.destination.0),
        }
        self.next_parameter = Some(parameter);
    }
    pub fn glance(&mut self, _m: &mut Machine, app: AppletId) -> KResult<MessageParameter> {
        let parameter = self.next_parameter.as_ref().ok_or(NO_DATA)?;
        if parameter.destination != app {
            return Err(NOT_FOUND);
        }
        // NS takes these two away even here.
        if matches!(parameter.signal, SignalType::DspSleep | SignalType::DspWakeup) {
            return self.next_parameter.take().ok_or(NO_DATA);
        }
        Ok(parameter.clone())
    }
    pub fn receive(&mut self, m: &mut Machine, app: AppletId) -> KResult<MessageParameter> {
        let parameter = self.glance(m, app)?;
        log::debug!(
            "Received parameter from {:03X} to {:03X} with signal {:?} and size {:#X}",
            parameter.sender.0,
            parameter.destination.0,
            parameter.signal,
            parameter.buffer.len()
        );
        self.next_parameter = None;
        Ok(parameter)
    }
    pub fn cancel(&mut self, sender: Option<AppletId>, receiver: Option<AppletId>) -> bool {
        let is_it = |parameter: &mut MessageParameter| {
            sender.is_none_or(|sender| parameter.sender == sender)
                && receiver.is_none_or(|receiver| parameter.destination == receiver)
        };
        self.next_parameter.take_if(is_it).is_some()
    }
    /// Sends the message, or keeps it until the program registers itself. The console waits on a thread of its own.
    fn send_after_registration(&mut self, m: &mut Machine, parameter: MessageParameter) {
        if self.registered(parameter.destination).is_ok() {
            self.cancel_and_send(m, parameter);
        } else {
            self.delayed_parameter = Some(parameter);
        }
    }

    /// Attributes, state and the lock.
    pub fn lock_handle(
        &mut self,
        _m: &mut Machine,
        attributes: AppletAttributes,
    ) -> KResult<(AppletAttributes, u32, ObjId)> {
        Ok((self.corrected(attributes), 0, self.lock.id()))
    }
    /// A library applet belongs to who started it.
    fn corrected(&self, attributes: AppletAttributes) -> AppletAttributes {
        if attributes.slot() != Some(Slot::LibraryApplet) {
            return attributes;
        }
        let for_application = self.library_launcher == Some(Slot::Application);
        attributes.with_pos(if for_application { AppletPos::Library } else { AppletPos::SysLibrary })
    }
    /// Notification and parameter event.
    pub fn initialize(
        &mut self,
        m: &mut Machine,
        app: AppletId,
        attributes: AppletAttributes,
    ) -> KResult<(ObjId, ObjId)> {
        // The console does not check them and reads past its table.
        let slot = attributes.slot().ok_or(INVALID_APPLET_SLOT).inspect_err(|_| {
            log::error!("Invalid attributes {:08X} of applet {:03X}", attributes.0, app.0);
        })?;
        if self.place(slot).registered {
            log::warn!("Applet {:03X} attempted to register in occupied slot {slot:?}", app.0);
            return Err(ALREADY_EXISTS);
        }
        log::debug!("Initializing applet with ID {:03X} and attributes {:08X}.", app.0, attributes.0);
        let process = m.kernel.current_process().and_then(|process| m.kernel.get::<Process>(process));
        let code = process.and_then(|process| m.kernel.get::<CodeSet>(process.code_set.id()));
        // On the console `StartApplication` sets the title.
        let title_id = code.map_or(0, |code| code.program_id);
        let app_media = if app == AppletId::APPLICATION { Some(self.next_app_media.take()) } else { None };
        let place = self.place_mut(slot);
        place.id = app;
        place.title_id = title_id;
        if let Some(media) = app_media {
            place.media = media;
        }
        place.attributes = attributes;
        let events = (place.notification_event.id(), place.parameter_event.id());

        // An application starts once it is woken, which the HOME menu does with `WakeupApplication`. The first program has
        // nobody who would, and is enabled as well.
        if self.active.is_none() {
            self.active = Some(slot);
            let _ = self.enable(m, attributes);
            let _ =
                self.send(m, MessageParameter { destination: app, signal: SignalType::Wakeup, ..Default::default() });
        }
        Ok(events)
    }
    pub fn enable(&mut self, m: &mut Machine, attributes: AppletAttributes) -> KResult {
        let slot = attributes.slot().ok_or(INVALID_APPLET_SLOT).inspect_err(|_| {
            log::warn!("Attempted to register with attributes {:08X}, but could not find slot.", attributes.0);
        })?;
        log::debug!("Registering applet with attributes {:08X}.", attributes.0);
        let place = self.place_mut(slot);
        place.registered = true;
        if place.id != AppletId::NONE && place.attributes.slot() == Some(Slot::HomeMenu) {
            place.attributes.0 |= attributes.0;
        }
        let id = place.id;
        // TODO of the C++: the console tries again until the message before has been taken.
        if let Some(parameter) = self.delayed_parameter.take_if(|parameter| parameter.destination == id) {
            self.cancel_and_send(m, parameter);
        }
        Ok(())
    }
    pub fn finalize(&mut self, _m: &mut Machine, app: AppletId) -> KResult {
        let slot = self.slot_of(app).ok_or(NOT_FOUND)?;
        self.place_mut(slot).reset();
        if self.active_position().is_none() {
            self.active = self.slot_at(AppletPos::System);
        }
        Ok(())
    }
    pub fn registered_count(&self) -> u32 {
        self.places.iter().filter(|place| place.registered).count() as u32
    }
    pub fn is_registered(&self, app: AppletId) -> bool {
        self.registered(app).is_ok()
    }
    pub fn attributes(&self, app: AppletId) -> KResult<AppletAttributes> {
        Ok(self.place(self.registered(app)?).attributes)
    }
    pub fn inquire_notification(&mut self, app: AppletId) -> KResult<Notification> {
        let slot = self.registered(app)?;
        Ok(std::mem::take(&mut self.place_mut(slot).notification))
    }
    /// To the active program.
    pub fn notify(&mut self, m: &mut Machine, notification: Notification) -> KResult {
        let slot = self.active.filter(|slot| self.place(*slot).registered).ok_or(NOT_FOUND)?;
        self.notify_place(m, slot, notification);
        Ok(())
    }
    fn notify_place(&mut self, m: &mut Machine, slot: Slot, notification: Notification) {
        let place = self.place_mut(slot);
        place.notification = notification;
        m.signal(place.notification_event.id());
    }

    pub fn prepare_library(&mut self, m: &mut Machine, app: AppletId) -> KResult {
        if aborts_speculation() {
            return Ok(());
        }
        self.needs_no_parameter()?;
        self.load_library(m, app, false)
    }
    pub fn preload_library(&mut self, m: &mut Machine, app: AppletId) -> KResult {
        if aborts_speculation() {
            return Ok(());
        }
        self.load_library(m, app, true)
    }
    fn load_library(&mut self, m: &mut Machine, app: AppletId, preload: bool) -> KResult {
        if self.place(Slot::LibraryApplet).registered {
            return Err(ALREADY_EXISTS);
        }
        self.library_launcher = self.active;
        self.prepared_library = app;
        if m.settings.lle_applets && launch_applet(m, app) {
            return Ok(());
        }

        // Without the console's own applet, one of this crate.
        if let Some(host) = self.take_applet(app) {
            if host.applet.is_running() {
                log::warn!("Applet has already been started id={:03X}", app.0);
                self.applets.push(host);
                return Ok(());
            }
            m.timing.unschedule(self.applet_event, app.0.into());
        }
        let parent = self.id_in(self.library_launcher);
        log::debug!("Creating HLE applet {:03X} with parent {:03X}", app.0, parent.0);
        let applet = applets::create(app, parent, preload).ok_or(NO_SUCH_APPLET)?;
        self.applets.push(HostApplet { parent, applet });
        let attributes = self.corrected(AppletAttributes(0).with_pos(AppletPos::AutoLibrary));
        let _ = self.initialize(m, app, attributes);
        let _ = self.enable(m, attributes);
        if preload {
            let _ = self.finish_preloading_library(app);
        }
        m.timing.schedule(us_to_cycles(UPDATE_INTERVAL_US), self.applet_event, app.0.into(), None);
        Ok(())
    }
    pub fn finish_preloading_library(&mut self, _app: AppletId) -> KResult {
        // TODO of the C++: it should fail if the applet was not prepared.
        self.place_mut(Slot::LibraryApplet).loaded = true;
        Ok(())
    }
    pub fn start_library(&mut self, m: &mut Machine, app: AppletId, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        if aborts_speculation() {
            return Ok(());
        }
        self.active = Some(Slot::LibraryApplet);
        let sender = self.id_in(self.library_launcher);
        let parameter = MessageParameter { sender, destination: app, signal: SignalType::Wakeup, object, buffer };
        self.send(m, parameter).inspect_err(|_| self.active = self.library_launcher)
    }
    pub fn prepare_close_library(&mut self, not_pause: bool, exiting: bool, jump_home: bool) -> KResult {
        self.needs_no_parameter()?;
        self.library_closing_signal = match (not_pause, jump_home, exiting) {
            (false, ..) => SignalType::WakeupByPause,
            (_, true, _) => SignalType::WakeupToJumpHome,
            (_, _, true) => SignalType::WakeupByCancel,
            _ => SignalType::WakeupByExit,
        };
        Ok(())
    }
    pub fn close_library(&mut self, m: &mut Machine, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        self.active = self.library_launcher;
        let parameter = MessageParameter {
            sender: self.place(Slot::LibraryApplet).id,
            destination: self.id_in(self.library_launcher),
            signal: self.library_closing_signal,
            object,
            buffer,
        };
        if self.library_closing_signal == SignalType::WakeupByPause {
            let _ = self.send(m, parameter);
        } else {
            self.cancel_and_send(m, parameter);
            // TODO of the C++: end the program of the applet.
            self.place_mut(Slot::LibraryApplet).reset();
        }
        // TODO of the C++: this is not right for the theme shop, which is an application, when it shows an error.
        if self.library_launcher == Some(Slot::SystemApplet) && self.is_taken(Slot::Application) {
            capture::show(m, &mut self.picture);
        }
        Ok(())
    }
    pub fn cancel_library(&mut self, m: &mut Machine, _app_exiting: bool) -> KResult {
        self.needs_no_parameter()?;
        let place = self.place(Slot::LibraryApplet);
        if !place.registered {
            return Err(INVALID_APPLET_SLOT);
        }
        let (sender, destination) = (self.id_in(self.library_launcher), place.id);
        self.send(m, MessageParameter { sender, destination, signal: SignalType::WakeupByCancel, ..Default::default() })
    }

    pub fn dsp_sleep(&mut self, m: &mut Machine, from: AppletId, object: Option<KRef>) -> KResult {
        self.tell_about_dsp(m, from, object);
        Ok(())
    }
    /// Sends `DspSleep` as well, like the C++. Real APT may send `DspWakeup`.
    pub fn dsp_wake(&mut self, m: &mut Machine, from: AppletId, object: Option<KRef>) -> KResult {
        self.tell_about_dsp(m, from, object);
        Ok(())
    }
    /// From a library applet to who started it.
    fn tell_about_dsp(&mut self, m: &mut Machine, from: AppletId, object: Option<KRef>) {
        let destination = if from == self.id_in(self.slot_at(AppletPos::Library)) {
            AppletId::APPLICATION
        } else if from == self.id_in(self.slot_at(AppletPos::SysLibrary)) {
            self.id_in(self.slot_at(AppletPos::System))
        } else {
            return;
        };
        let signal = SignalType::DspSleep;
        let _ = self.send(m, MessageParameter { sender: from, destination, signal, object, buffer: Vec::new() });
    }

    pub fn prepare_system(&mut self, _app: AppletId) -> KResult {
        if aborts_speculation() {
            return Ok(());
        }
        self.needs_no_parameter()?;
        self.system_launcher = self.active;
        Ok(())
    }
    pub fn start_system(&mut self, m: &mut Machine, app: AppletId, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        if aborts_speculation() {
            return Ok(());
        }
        let mut sender = AppletId::APPLICATION;
        if let Some(slot) = self.system_launcher {
            let launcher = self.place_mut(slot);
            sender = launcher.id;
            // APT ends who starts a system applet, or a system applet that starts another would wait for ever.
            // TODO of the C++: the console makes no exception for applications. Without one here, games that start a system
            // applet are gone, and the emulation crashes. And the program should end.
            if !launcher.registered || slot != Slot::Application && !launcher.attributes.no_exit_on_system_applet() {
                launcher.reset();
            }
        }
        let slot = if app == AppletId::HOME_MENU { Slot::HomeMenu } else { Slot::SystemApplet };
        if !self.place(slot).registered && !launch_applet(m, app) {
            return Err(NO_SUCH_APPLET);
        }
        self.active = Some(slot);
        let parameter = MessageParameter { sender, destination: app, signal: SignalType::Wakeup, object, buffer };
        self.send_after_registration(m, parameter);
        Ok(())
    }
    pub fn prepare_close_system(&mut self) -> KResult {
        self.needs_no_parameter()
    }
    pub fn close_system(&mut self, m: &mut Machine, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        let slot = self.active.filter(|slot| matches!(slot, Slot::HomeMenu | Slot::SystemApplet));
        let slot = slot.ok_or(INVALID_APPLET_SLOT).inspect_err(|_| {
            log::error!("Attempting to close a system applet from a non-system applet.");
        })?;
        let sender = self.place(slot).id;
        self.active = self.system_launcher;
        self.place_mut(slot).reset();
        if std::mem::take(&mut self.closing_system) {
            self.active = Some(Slot::Application);
            let (destination, signal) = (AppletId::APPLICATION, SignalType::WakeupByExit);
            self.cancel_and_send(m, MessageParameter { sender, destination, signal, object, buffer });
        }
        // TODO of the C++: end the program of the applet.
        Ok(())
    }
    pub fn order_close_system(&mut self, m: &mut Machine) -> KResult {
        if self.active_position() != Some(AppletPos::Application) {
            return Err(INVALID_APPLET_SLOT);
        }
        let slot = self.registered(AppletId::ANY_SYSTEM)?;
        self.closing_system = true;
        self.active = Some(slot);
        let parameter = MessageParameter {
            sender: AppletId::APPLICATION,
            destination: self.place(slot).id,
            signal: SignalType::WakeupByCancel,
            ..Default::default()
        };
        let _ = self.send(m, parameter);
        Ok(())
    }

    pub fn prepare_jump_home(&mut self, m: &mut Machine) -> KResult {
        self.needs_no_parameter()?;
        self.jumped_home_from = self.active;
        self.capture_info = None;
        if self.active == Some(Slot::Application) {
            self.ensure_home_menu(m);
        }
        Ok(())
    }
    pub fn jump_home(&mut self, m: &mut Machine, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        if aborts_speculation() {
            return Ok(());
        }
        let Some(slot) = self.jumped_home_from.filter(|slot| self.is_taken(*slot)) else { return Ok(()) };
        let Place { id, attributes, .. } = *self.place(slot);
        // An applet is told to make way itself.
        let (sender, destination, signal) = match attributes.pos() {
            AppletPos::Application => {
                self.active = Some(Slot::HomeMenu);
                (AppletId::APPLICATION, AppletId::HOME_MENU, SignalType::WakeupByPause)
            }
            AppletPos::Library => (id, id, SignalType::WakeupByCancel),
            AppletPos::System if attributes.is_home_menu() => (id, id, SignalType::WakeupToJumpHome),
            AppletPos::SysLibrary if self.place(Slot::SystemApplet).registered => (id, id, SignalType::WakeupByCancel),
            AppletPos::SysLibrary => (id, id, SignalType::WakeupToJumpHome),
            _ => return Ok(()),
        };
        let _ = self.send(m, MessageParameter { sender, destination, signal, object, buffer });
        Ok(())
    }
    pub fn prepare_leave_home(&mut self) -> KResult {
        if !self.place(Slot::Application).registered {
            return Err(INVALID_APPLET_SLOT);
        }
        self.needs_no_parameter()
    }
    pub fn leave_home(&mut self, m: &mut Machine, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        self.active = Some(Slot::Application);
        let (sender, destination) = (AppletId::HOME_MENU, AppletId::APPLICATION);
        let signal = SignalType::WakeupByPause;
        let _ = self.send(m, MessageParameter { sender, destination, signal, object, buffer });
        Ok(())
    }
    fn ensure_home_menu(&mut self, m: &mut Machine) {
        // TODO of the C++: the console sends the system applet a WakeupByCancel, waits for its end, and starts the HOME menu.
        if self.place(Slot::SystemApplet).registered {
            log::error!("A system applet is already running, the HOME menu is not started");
        } else if !self.place(Slot::HomeMenu).registered && !launch_applet_of(m, AppletId::HOME_MENU, false) {
            log::warn!("The Home Menu failed to launch, application jumping will not work.");
        }
    }

    pub fn order_close_application(&mut self, m: &mut Machine) -> KResult {
        if self.active_position() != Some(AppletPos::System) {
            return Err(INVALID_APPLET_SLOT);
        }
        self.closing_application = true;
        self.active = Some(Slot::Application);
        let (sender, destination) = (AppletId::HOME_MENU, AppletId::APPLICATION);
        let signal = SignalType::WakeupByCancel;
        let _ = self.send(m, MessageParameter { sender, destination, signal, ..Default::default() });
        Ok(())
    }
    pub fn prepare_close_application(&mut self, _m: &mut Machine, return_to_system: bool) -> KResult {
        if self.active_position() != Some(AppletPos::Application) {
            return Err(INVALID_APPLET_SLOT);
        }
        let has_system = self.place(Slot::SystemApplet).registered;
        // TODO of the C++: a click on the power button counts here.
        self.application_close_target = match !self.application_cancelled && return_to_system {
            true if self.closing_application && has_system => Some(Slot::SystemApplet),
            true => Some(Slot::HomeMenu),
            false => None,
        };
        if self.application_close_target != Some(Slot::HomeMenu)
            && !has_system
            && !self.place(Slot::HomeMenu).registered
        {
            return Err(INVALID_APPLET_SLOT);
        }
        // The console starts the HOME menu here if it does not run. A user who started the game without it goes back to
        // the list of games, see `close_application`.
        self.needs_no_parameter()
    }
    pub fn close_application(&mut self, m: &mut Machine, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        self.closing_application = false;
        self.application_cancelled = false;
        self.place_mut(Slot::Application).reset();
        match self.application_close_target {
            Some(Slot::HomeMenu) if !self.place(Slot::HomeMenu).registered => request_shutdown(m),
            Some(slot) => {
                self.active = Some(slot);
                let (sender, destination) = (AppletId::APPLICATION, self.place(slot).id);
                let signal = SignalType::WakeupByExit;
                self.cancel_and_send(m, MessageParameter { sender, destination, signal, object, buffer });
            }
            None => {}
        }
        // TODO of the C++: end the program.
        Ok(())
    }

    /// A program cannot start another application, whose place it has itself. On the console the HOME menu does it.
    pub fn prepare_jump(&mut self, m: &mut Machine, title_id: u64, media: MediaType, flags: JumpFlags) -> KResult {
        let current = self.place(Slot::Application);
        let current = (current.title_id, current.media());
        let next = match flags {
            JumpFlags::UseInput => (Self::convert_title_id(m, title_id), media),
            JumpFlags::UseCurrent => current,
            JumpFlags::UseStored => {
                log::error!("Unimplemented application jump flags 1");
                return Err(ResultCode::unimplemented(ErrorModule::Applet));
            }
        };
        self.jump = Jump { next, flags, current };
        // The console starts the HOME menu here, which is not needed: see `jump`.
        Ok(())
    }
    fn convert_title_id(m: &mut Machine, title_id: u64) -> u64 {
        match m.with::<Cfg, _>(|cfg, m| cfg.region(m)) {
            Some(region) => titles::convert(title_id, region),
            None => title_id,
        }
    }
    pub fn jump(&mut self, m: &mut Machine, arg: DeliverArg) -> KResult {
        let application = self.place_mut(Slot::Application);
        let source_program_id = application.title_id;
        application.reset();
        self.deliver_arg = Some(match self.jump.flags {
            JumpFlags::UseCurrent => arg,
            _ => DeliverArg { source_program_id, ..arg },
        });
        if self.place(Slot::HomeMenu).registered {
            // It asks for the title with GetProgramIdOnApplicationJump, and prepares and starts it.
            self.active = Some(Slot::HomeMenu);
            let (sender, destination) = (AppletId::APPLICATION, AppletId::HOME_MENU);
            let signal = SignalType::WakeupToLaunchApplication;
            let _ = self.send(m, MessageParameter { sender, destination, signal, ..Default::default() });
            // TODO of the C++: the console ends the application here. Most end by themselves.
        } else {
            // The console says 0xC8A0CFF0 without a HOME menu. Here the title starts all the same, on a console that is
            // reset, because the old program could not be ended.
            let (title_id, media) = self.jump.next;
            title_launch::reboot(m, media, title_id, None);
        }
        Ok(())
    }
    /// Current title, next title. Both are `u64::MAX` if there was no jump.
    pub fn jump_parameters(&self) -> ((u64, MediaType), (u64, MediaType)) {
        (self.jump.current, self.jump.next)
    }

    pub fn prepare_application(&mut self, m: &mut Machine, title_id: u64, media: MediaType) -> KResult {
        if aborts_speculation() {
            return Ok(());
        }
        if self.active_position() != Some(AppletPos::System) {
            return Err(INVALID_APPLET_SLOT);
        }
        if self.place(Slot::Application).registered {
            return Err(ALREADY_EXISTS);
        }
        let title_id = Self::convert_title_id(m, title_id);
        self.next_app_media = Some(media);
        // TODO of the C++: the right error codes for these two.
        let mut loader = title_launch::open(m, media, title_id).map_err(|error| {
            log::error!("Could not find .app for title {title_id:016X}: {error:?}");
            ResultCode::UNKNOWN
        })?;
        let Ok(Some(mode)) = loader.memory_mode() else {
            // It cannot come to this on the console.
            log::error!("Could not determine memory mode");
            return Err(ResultCode::UNKNOWN);
        };
        // The memory of a New 3DS has room for the titles of all modes. There APT only refuses mode 1, which does not exist,
        // and which `MemoryMode` cannot be.
        let current = m.kernel.memory.mode;
        if mode != current && current != MemoryMode::NewProd {
            return Err(INCORRECT_MEMORY_MODE);
        }
        if self.start.is_some() {
            log::error!("Trying to prepare an application when another is already prepared");
            return Err(BUSY);
        }
        self.start = Some((title_id, media));
        self.capture_info = None;
        (self.jump.current.0, self.jump.next.0) = (u64::MAX, u64::MAX);
        Ok(())
    }
    pub fn start_application(&mut self, m: &mut Machine, parameter: Vec<u8>, hmac: Vec<u8>, paused: bool) -> KResult {
        if aborts_speculation() {
            return Ok(());
        }
        self.deliver_arg = Some(DeliverArg { param: parameter, hmac, source_program_id: u64::MAX });
        // The console says 0xC8A12403 for a demo that was started too often. That is left out on purpose.
        // TODO of the C++: what else it checks, by the flags of the title's header and by lists of titles.
        let Some((title_id, media)) = self.start.take() else {
            // The console starts NATIVE_FIRM, or fails later.
            log::error!("Trying to start an application without preparing it first.");
            return Err(INVALID_APPLET_SLOT);
        };
        self.active = Some(Slot::Application);
        if title_launch::launch(m, media, title_id).is_err() {
            log::error!("Failed to launch title during application start, exiting.");
            request_shutdown(m);
        }
        if paused { Ok(()) } else { self.wake_application(m, None, Vec::new()) }
    }
    pub fn wake_application(&mut self, m: &mut Machine, object: Option<KRef>, buffer: Vec<u8>) -> KResult {
        let (sender, destination) = (AppletId::HOME_MENU, AppletId::APPLICATION);
        let signal = SignalType::Wakeup;
        self.send_after_registration(m, MessageParameter { sender, destination, signal, object, buffer });
        Ok(())
    }
    pub fn cancel_application(&mut self, m: &mut Machine) -> KResult {
        if !self.is_taken(Slot::Application) {
            return Err(INVALID_APPLET_SLOT);
        }
        self.application_cancelled = true;
        let parameter = MessageParameter {
            sender: self.id_in(self.active),
            destination: AppletId::APPLICATION,
            signal: SignalType::WakeupByCancel,
            ..Default::default()
        };
        self.send_after_registration(m, parameter);
        Ok(())
    }
    pub fn prepare_newest_home(&mut self, m: &Machine) -> KResult {
        let active = self.active.filter(|_| self.active_position() == Some(AppletPos::System));
        let active = active.ok_or(INVALID_APPLET_SLOT)?;
        // A HOME menu for a layout of memory that some titles need: 178 MB for the application on a New 3DS, and all but
        // 64 MB on an Old 3DS.
        let mode = m.kernel.memory.mode;
        let is_standard = if m.settings.is_new_3ds { mode != MemoryMode::NewDev1 } else { mode == MemoryMode::Prod };
        if is_standard {
            return Err(ALREADY_EXISTS);
        }
        self.home_menu_to_start = Some(self.place(active).title_id).filter(|title| *title != 0);
        Ok(())
    }
    pub fn start_newest_home(&mut self, m: &mut Machine) -> KResult {
        let title_id = self.home_menu_to_start.take().ok_or(ALREADY_EXISTS)?;
        title_launch::reboot(m, MediaType::Nand, title_id, None);
        Ok(())
    }

    pub fn manager_info(&self, position: AppletPos) -> KResult<ManagerInfo> {
        let requested = self.slot_at(position).filter(|slot| self.place(*slot).registered);
        Ok(ManagerInfo {
            active_position: self.active_position().unwrap_or(AppletPos::Invalid),
            requested: self.id_in(requested),
            home_menu: AppletId::HOME_MENU,
            active: self.id_in(self.active),
        })
    }
    pub fn applet_info(&self, _m: &Machine, app: AppletId) -> KResult<AppletInfo> {
        let place = self.place(self.registered(app)?);
        Ok(AppletInfo {
            title_id: place.title_id,
            media: place.media(),
            registered: place.registered,
            loaded: place.loaded,
            attributes: place.attributes,
        })
    }
    /// Command 0x54, whose name is not known. It has to do with where the application, or its update, is installed.
    pub fn unknown54(&self, parameter: u32) -> KResult<MediaType> {
        if !self.is_taken(Slot::Application) {
            return Err(APP_NOT_RUNNING);
        }
        if parameter >= 0x80 {
            return Err(INVALID_ARGUMENT);
        }
        let target = if parameter >= 0x40 { MediaType::GameCard } else { MediaType::Sdmc };
        let application = self.place(Slot::Application);
        let update = title_paths::media_type(title_paths::update_id(application.title_id));
        let is_there = application.media() == target || matches!(parameter, 0x01 | 0x42) && update == target;
        Ok(if is_there { MediaType::Sdmc } else { MediaType::Nand })
    }
    pub fn program_id_for_debug(&mut self, app: AppletId, title_id: u64, media: MediaType) {
        if let Some(slot) = self.slot_of(app) {
            let place = self.place_mut(slot);
            place.title_id = title_id;
            place.media = Some(media);
        }
    }
    /// 0 for an Old 3DS, 1 for a New 3DS.
    pub fn target_platform(&self, m: &Machine) -> u8 {
        (m.settings.is_new_3ds && !self.new_3ds_mode_blocked).into()
    }
    /// 0 without an application. 1 and 2 for one that is registered, in the mode of the Old and of the New 3DS, and 3 and 4
    /// for one that is not.
    pub fn running_mode(&self, m: &Machine) -> u8 {
        if !self.is_taken(Slot::Application) {
            return 0;
        }
        let new_mode = self.target_platform(m) == 1 && m.kernel.running_804mhz();
        let registered = self.place(Slot::Application).registered;
        1 + u8::from(new_mode) + if registered { 0 } else { 2 }
    }

    pub fn take_deliver_arg(&mut self) -> Option<DeliverArg> {
        self.deliver_arg.take()
    }
    pub fn set_deliver_arg(&mut self, arg: Option<DeliverArg>) {
        self.deliver_arg = arg;
    }
    pub fn sys_menu_arg(&self) -> Option<[u8; 0x40]> {
        self.sys_menu_arg
    }
    pub fn set_sys_menu_arg(&mut self, arg: Option<[u8; 0x40]>) {
        self.sys_menu_arg = arg;
    }
    /// Of `APT:SendCaptureBufferInfo`, for `ReceiveCaptureBufferInfo`, which takes it.
    pub fn capture_info(&mut self) -> &mut Option<CaptureBufferInfo> {
        &mut self.capture_info
    }
    /// Of the application that asked for a system applet, for `APT:GetCaptureInfo`.
    pub fn suspended_capture_info(&mut self) -> &mut Option<CaptureBufferInfo> {
        &mut self.suspended_capture_info
    }

    fn take_applet(&mut self, app: AppletId) -> Option<HostApplet> {
        let at = self.applets.iter().position(|host| host.applet.id() == app)?;
        Some(self.applets.swap_remove(at))
    }
    /// The timing event of an applet of this crate. It ends with the applet.
    fn update_applet(&mut self, m: &mut Machine, app: AppletId, late: i64) {
        let Some(mut host) = self.take_applet(app) else {
            return log::warn!("Attempted to update missing applet id={:03X}", app.0);
        };
        if host.applet.is_active() {
            host.applet.update(self, m);
        }
        if host.applet.is_running() {
            self.applets.push(host);
            m.timing.schedule(us_to_cycles(UPDATE_INTERVAL_US) - late, self.applet_event, app.0.into(), None);
        }
    }

    /// The timing event of the HOME and power buttons.
    ///
    /// They only count once the HOME menu has registered itself, so for users who started it. It would be possible to start
    /// it here, but suspending a game has bugs, and somebody who presses HOME by accident would have a game that hangs.
    fn update_buttons(&mut self, m: &mut Machine, late: i64) {
        if speculation::is_active() {
            // The real frame looks.
        } else if !self.place(Slot::HomeMenu).registered {
            self.buttons = None;
        } else {
            let before = self.buttons.unwrap_or_else(|| {
                // A press of before the HOME menu was there still waits.
                Self::read_buttons(m);
                [false; 2]
            });
            let now = Self::read_buttons(m);
            self.buttons = Some(now);
            if now[0] && !before[0] {
                let _ = self.notify(m, Notification::HomeButtonSingle);
            }
            if now[1] && !before[1] {
                for slot in Slot::ALL {
                    if self.place(slot).registered {
                        self.notify_place(m, slot, Notification::PowerButtonClick);
                    }
                }
            }
        }
        m.timing.schedule(us_to_cycles(UPDATE_INTERVAL_US) - late, self.button_event, 0, None);
    }
    fn read_buttons(m: &mut Machine) -> [bool; 2] {
        let read = m.with::<Hid, _>(|hid, m| {
            let forced = hid.input_override();
            (hid.read_host(m, button::HOME | button::POWER).buttons, [forced.home, forced.power])
        });
        // `hid` can be the console's own.
        let (buttons, [home, power]) = read.unwrap_or_else(|| (m.host.input().buttons, [false; 2]));
        [home || buttons & button::HOME != 0, power || buttons & button::POWER != 0]
    }
}
