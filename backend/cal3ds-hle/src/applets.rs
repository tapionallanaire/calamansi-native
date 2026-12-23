// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/applets and src/core/frontend/applets. Copyright Citra / Azahar Emulator Project
// contributors.
//! Unit `applets-misc-hle-applets`: HLE library applets (swkbd, Mii selector, ErrEula, mint) and their frontend interfaces.
//!
//! The library applets drawn by the host: software keyboard, Mii selector, error display, eShop. The manager keeps
//! one, calls `update` from a timing event, and passes the answers of the host on.
//!
//! The dialogs of the C++ hold the emulation up until the user is through. Here an applet asks with a `HostEvent` and
//! looks for the answer in each `update`, so the game goes on meanwhile, as on the console.

mod keyboard;
mod mii_selector;
#[cfg(test)]
mod tests;

pub use keyboard::{ValidationError, validate, validate_filters};
pub use mii_selector::load_miis;

use cal3ds_api::host::HostEvent;
use cal3ds_api::{KRef, KResult, ResultCode, State, StateError, StateMode, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::process::perm;

use crate::applet_manager::{AppletId, AppletManager, CaptureBufferInfo, MessageParameter, SignalType};
use keyboard::Keyboard;
use mii_selector::MiiSelector;

/// `HostCommand::Keyboard` and `HostCommand::Mii`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostReply {
    Keyboard {
        text: String,
        button: usize,
    },
    /// `None` is cancel.
    Mii(Option<usize>),
}

pub trait Applet: State + Send {
    fn id(&self) -> AppletId;
    fn is_running(&self) -> bool;
    fn is_active(&self) -> bool;
    /// `Applet::ReceiveParameter`: `Wakeup` starts, `WakeupByCancel` ends it.
    fn receive(&mut self, manager: &mut AppletManager, m: &mut Machine, parameter: MessageParameter) -> KResult;
    fn update(&mut self, manager: &mut AppletManager, m: &mut Machine);
}

/// The applet for an id, or `None` when there is no version for the host. Also makes the empty one a state is read
/// into. The C++ keeps `preload` as well, and does nothing with it.
pub fn create(id: AppletId, parent: AppletId, _preload: bool) -> Option<Box<dyn Applet>> {
    Some(Box::new(LibraryApplet::new(id, parent)?))
}

/// The answer without a user, for hosts that show no dialogs (`RegisterDefaultApplets`): the name of the user, whom `cfg`
/// knows, with the button that confirms, and the standard Mii. `None` for events that want no answer.
pub fn default_reply(event: &HostEvent, username: &str) -> Option<HostReply> {
    match event {
        HostEvent::Keyboard(request) => {
            if let Some(error) = &request.error {
                log::error!("Default keyboard text is unaccepted! error: {error}");
            }
            Some(HostReply::Keyboard { text: username.into(), button: request.buttons.len().saturating_sub(1) })
        }
        HostEvent::MiiSelector { .. } => Some(HostReply::Mii(Some(0))),
        _ => None,
    }
}

struct LibraryApplet {
    id: AppletId,
    parent: AppletId,
    kind: Kind,
    is_running: bool,
    /// Instead of the application.
    is_active: bool,
    /// For the picture of the application. It asks for this memory before it starts the applet, and fills it with what
    /// `GSPGPU::ImportDisplayCaptureInfo` says. Nothing here looks at it.
    framebuffer: Option<KRef>,
}

#[allow(clippy::large_enum_variant)] // There is one, in the box of the applet.
enum Kind {
    Keyboard(Keyboard),
    MiiSelector(MiiSelector),
    ErrEula,
    Mint,
}

/// What an applet wants of the manager.
#[derive(Debug, PartialEq)]
enum Action {
    Nothing,
    Respond(KRef),
    /// To the filter callback of the application.
    Message(Vec<u8>),
    Close(Vec<u8>),
}

/// Whether the host has a question to answer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Dialog {
    #[default]
    Closed,
    Open,
    /// It was open when the state was saved. This host has to be asked anew.
    Lost,
}
impl Dialog {
    fn save(self, w: &mut StateWriter<'_>) {
        w.flag(self != Self::Closed);
    }
    fn load(r: &mut StateReader<'_>) -> Result<Self, StateError> {
        Ok(match (r.flag()?, r.mode()) {
            (false, _) => Self::Closed,
            (true, StateMode::SaveState) => Self::Lost,
            (true, StateMode::RunAhead) => Self::Open,
        })
    }
}

impl LibraryApplet {
    fn new(id: AppletId, parent: AppletId) -> Option<Self> {
        let kind = match id {
            AppletId::SOFTWARE_KEYBOARD_1 | AppletId::SOFTWARE_KEYBOARD_2 => Kind::Keyboard(Keyboard::default()),
            AppletId::ED_1 | AppletId::ED_2 => Kind::MiiSelector(MiiSelector::default()),
            AppletId::ERROR | AppletId::ERROR_2 => Kind::ErrEula,
            AppletId::MINT | AppletId::MINT_2 => Kind::Mint,
            _ => {
                log::error!("Could not create applet {:03X}", id.0);
                return None;
            }
        };
        Some(Self { id, parent, kind, is_running: true, is_active: false, framebuffer: None })
    }

    fn handle(&mut self, m: &mut Machine, parameter: MessageParameter) -> KResult<Action> {
        Ok(match (parameter.signal, &mut self.kind) {
            (SignalType::Wakeup, kind) => {
                // The manager looks once per frame for applets that ended. A game that is quicker starts the old one
                // again, and that one has to stay until the user has answered.
                self.is_running = true;
                self.is_active = true;
                match kind {
                    Kind::Keyboard(keyboard) => keyboard.start(m, parameter),
                    Kind::MiiSelector(selector) => selector.start(m, &parameter.buffer),
                    Kind::ErrEula => Action::Close(agree_to_eula(parameter.buffer)),
                    // TODO of the C++: the format of the parameter, and what the application expects in the answer.
                    Kind::Mint => Action::Close(vec![0; parameter.buffer.len()]),
                }
            }
            (SignalType::WakeupByCancel, Kind::Keyboard(keyboard)) => {
                m.host.event(HostEvent::CloseDialog);
                keyboard.finish()
            }
            (SignalType::WakeupByCancel, Kind::MiiSelector(selector)) => {
                m.host.event(HostEvent::CloseDialog);
                selector.cancel()
            }
            (SignalType::WakeupByCancel, Kind::ErrEula) => Action::Close(vec![0; ERR_EULA_SIZE]),
            (SignalType::WakeupByCancel, Kind::Mint) => Action::Close(Vec::new()),
            (SignalType::Request, kind) => {
                let name = match kind {
                    Kind::Keyboard(_) => "SoftwareKeyboard Memory",
                    Kind::MiiSelector(_) => "MiiSelector Memory",
                    Kind::ErrEula => "ErrEula Memory",
                    Kind::Mint => "Mint Memory",
                };
                let info: CaptureBufferInfo = read_parameter(&parameter.buffer);
                let access = perm::READ | perm::WRITE;
                let memory = m.kernel.create_applet_shared_memory(0, info.size, access, access, name);
                self.framebuffer = Some(memory.clone());
                Action::Respond(memory)
            }
            (SignalType::Message, Kind::Keyboard(keyboard)) => keyboard.callback_result(m, &parameter.buffer),
            (signal, _) => {
                log::error!("unsupported signal {signal:?} for applet {:03X}", self.id.0);
                // TODO of the C++: the right error code.
                return Err(ResultCode::UNKNOWN);
            }
        })
    }

    fn poll(&mut self, m: &mut Machine, reply: Option<HostReply>) -> Action {
        match &mut self.kind {
            Kind::Keyboard(keyboard) => keyboard.poll(m, reply),
            Kind::MiiSelector(selector) => selector.poll(m, reply),
            Kind::ErrEula | Kind::Mint => Action::Nothing,
        }
    }

    fn carry_out(&mut self, manager: &mut AppletManager, m: &mut Machine, action: Action) {
        let (signal, object, buffer) = match action {
            Action::Nothing => return,
            Action::Respond(memory) => (SignalType::Response, Some(memory), Vec::new()),
            Action::Message(buffer) => (SignalType::Message, None, buffer),
            Action::Close(buffer) => {
                // As in the C++, a message that nobody took does not keep it open.
                let _ = manager.prepare_close_library(true, false, false);
                let _ = manager.close_library(m, None, buffer);
                self.is_active = false;
                self.is_running = false;
                return;
            }
        };
        let parameter = MessageParameter { sender: self.id, destination: self.parent, signal, object, buffer };
        manager.cancel_and_send(m, parameter);
    }
}

impl Applet for LibraryApplet {
    fn id(&self) -> AppletId {
        self.id
    }
    fn is_running(&self) -> bool {
        self.is_running
    }
    fn is_active(&self) -> bool {
        self.is_active
    }
    fn receive(&mut self, manager: &mut AppletManager, m: &mut Machine, parameter: MessageParameter) -> KResult {
        // Before a new dialog: answers to one of before, which was cancelled or answered twice. Any other signal leaves the
        // dialog open, and so its answer has to stay.
        if matches!(parameter.signal, SignalType::Wakeup | SignalType::Message) {
            while let Some(reply) = manager.take_host_reply() {
                log::warn!("nobody waits for {reply:?}");
            }
        }
        let action = self.handle(m, parameter)?;
        self.carry_out(manager, m, action);
        Ok(())
    }
    fn update(&mut self, manager: &mut AppletManager, m: &mut Machine) {
        let reply = manager.take_host_reply();
        let action = self.poll(m, reply);
        self.carry_out(manager, m, action);
    }
}

impl State for LibraryApplet {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"LAPP", 1, |w| {
            w.flag(self.is_running);
            w.flag(self.is_active);
            w.object(self.framebuffer.as_ref());
            match &self.kind {
                Kind::Keyboard(keyboard) => keyboard.save(w),
                Kind::MiiSelector(selector) => selector.save(w),
                Kind::ErrEula | Kind::Mint => {}
            }
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"LAPP", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            self.is_running = r.flag()?;
            self.is_active = r.flag()?;
            self.framebuffer = r.object()?;
            match &mut self.kind {
                Kind::Keyboard(keyboard) => keyboard.load(r),
                Kind::MiiSelector(selector) => selector.load(r),
                Kind::ErrEula | Kind::Mint => Ok(()),
            }
        })
    }
}

/// The structure that a game passes. The C++ ends the program if the size is wrong; here what is missing is zero.
fn read_parameter<T: bytemuck::Pod>(buffer: &[u8]) -> T {
    let mut value = T::zeroed();
    if buffer.len() != size_of::<T>() {
        log::error!("The size of the parameter is wrong: {:#x} instead of {:#x}", buffer.len(), size_of::<T>());
    }
    let len = buffer.len().min(size_of::<T>());
    bytemuck::bytes_of_mut(&mut value)[..len].copy_from_slice(&buffer[..len]);
    value
}

const ERR_EULA_SIZE: usize = 0xF80;

/// `ErrEulaParam`: kind of the display at 0, error code at 4, language at 0xA, 1900 units of text at 0xC, whether HOME is
/// allowed at 0xEE4 and whether the system settings are started at 0xEE6, result at 0xF70, version of the EULA the user
/// agreed to at 0xF74 (minor) and 0xF75 (major).
///
/// Nothing is shown, as in the C++, and the user agrees to every EULA.
fn agree_to_eula(mut parameter: Vec<u8>) -> Vec<u8> {
    /// 0 is an error code, 1 an error with text.
    const AGREE: u8 = 5;
    parameter.resize(ERR_EULA_SIZE, 0);
    if parameter[0] == AGREE {
        parameter[0xF70..0xF74].copy_from_slice(&1u32.to_le_bytes());
    }
    parameter
}
