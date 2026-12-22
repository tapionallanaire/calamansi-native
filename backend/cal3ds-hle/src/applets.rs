// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-hle-applets`: HLE library applets (swkbd, Mii selector, ErrEula, mint) and their frontend interfaces.
//!
//! The library applets drawn by the host: software keyboard, Mii selector, error display, eShop. The manager keeps
//! one, calls `update` from a timing event, and passes the answers of the host on.

use cal3ds_api::{KResult, State};
use cal3ds_common::files::UserDirs;
use cal3ds_fs::mii::MiiData;
use cal3ds_kernel::Machine;

use crate::applet_manager::{AppletId, AppletManager, MessageParameter};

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
/// into.
pub fn create(id: AppletId, parent: AppletId, preload: bool) -> Option<Box<dyn Applet>> {
    todo!("applets-misc-hle-applets")
}

/// Why the keyboard does not accept a text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ValidationError {
    ButtonOutOfRange,
    MaxDigitsExceeded,
    AtSignNotAllowed,
    PercentNotAllowed,
    BackslashNotAllowed,
    ProfanityNotAllowed,
    CallbackFailed,
    FixedLengthRequired,
    MaxLengthExceeded,
    BlankInputNotAllowed,
    EmptyInputNotAllowed,
}

/// `SoftwareKeyboard::Finalize` without the frontend; Android asks before it closes the dialog.
pub fn validate(request: &cal3ds_api::host::KeyboardRequest, text: &str) -> Result<(), ValidationError> {
    todo!("applets-misc-hle-applets")
}
/// The Miis the user made, from the save data of the Mii maker.
pub fn load_miis(dirs: &UserDirs) -> Vec<MiiData> {
    todo!("applets-misc-hle-applets")
}
