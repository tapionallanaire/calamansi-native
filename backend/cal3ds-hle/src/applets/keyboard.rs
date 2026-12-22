// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/applets/swkbd and src/core/frontend/applets/swkbd. Copyright Citra / Azahar Emulator
// Project contributors.
//! Unit `applets-misc-hle-applets`: the software keyboard.
//!
//! If the game has a filter callback, the text goes to it before the keyboard closes, and it may have the user try again.

use super::{Action, Dialog, HostReply, read_parameter};
use crate::applet_manager::MessageParameter;
use bytemuck::{Pod, Zeroable};
use cal3ds_api::host::{AcceptedInput, HostEvent, KeyboardRequest, KeyboardType};
use cal3ds_api::{KRef, StateError, StateReader, StateWriter};
use cal3ds_common::math::utf16_until_nul;
use cal3ds_kernel::Machine;
use cal3ds_kernel::process::SharedMemory;

/// `SoftwareKeyboardConfig`. The size has been verified by reverse engineering several games.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct Config {
    /// Normal, QWERTY, number pad, or without Japanese on a Japanese console.
    pub kind: u32,
    /// The number of buttons less one, and 3 for none.
    pub buttons: u32,
    /// [`AcceptedInput`]
    pub valid_input: u32,
    /// 1 hides characters at once, 2 a second after they were typed.
    pub password_mode: u32,
    pub is_parental_screen: i32,
    pub darken_top_screen: i32,
    /// [`filter`]
    pub filter_flags: u32,
    pub save_state_flags: u32,
    pub max_text_length: u16,
    pub dict_word_count: u16,
    pub max_digits: u16,
    pub button_text: [[u16; 17]; 3],
    pub numpad_keys: [u16; 2],
    /// Shown while there is no text.
    pub hint_text: [u16; 65],
    pub predictive_input: u8,
    pub multiline: u8,
    pub fixed_width: u8,
    pub allow_home: u8,
    pub allow_reset: u8,
    pub allow_power: u8,
    pub unknown: u8,
    pub default_qwerty: u8,
    pub button_submits_text: [u8; 4],
    pub language: u16,
    /// Of the text to start with, in the shared memory. Past its end if there is none.
    pub initial_text_offset: u32,
    pub dict_offset: u32,
    pub initial_status_offset: u32,
    pub initial_learning_offset: u32,
    pub shared_memory_size: u32,
    pub version: u32,
    /// [`return_code`]
    pub return_code: i32,
    pub status_offset: u32,
    pub learning_offset: u32,
    /// Where the text starts in the shared memory, and its length in UTF-16 units.
    pub text_offset: u32,
    pub text_length: u16,
    pub padding: u16,
    /// [`callback`]
    pub callback_result: u32,
    pub callback_msg: [u16; 257],
    pub skip_at_check: u8,
    pub reserved: [u8; 0xAB],
    pub padding_end: [u8; 2],
}
const _: () = {
    assert!(size_of::<Config>() == 0x400);
    assert!(std::mem::offset_of!(Config, hint_text) == 0x90);
    assert!(std::mem::offset_of!(Config, initial_text_offset) == 0x120);
    assert!(std::mem::offset_of!(Config, return_code) == 0x138);
    assert!(std::mem::offset_of!(Config, callback_result) == 0x14C);
};

/// What the text may not have.
pub(super) mod filter {
    /// More than `max_digits` digits.
    pub const DIGITS: u32 = 1 << 0;
    pub const AT: u32 = 1 << 1;
    pub const PERCENT: u32 = 1 << 2;
    pub const BACKSLASH: u32 = 1 << 3;
    /// By the list of Nintendo.
    pub const PROFANITY: u32 = 1 << 4;
    /// The application looks at the text.
    pub const CALLBACK: u32 = 1 << 5;
}
/// What the callback of the application says of the text.
pub(super) mod callback {
    pub const OK: u32 = 0;
    /// Show the message, then close the keyboard.
    pub const CLOSE: u32 = 1;
    /// Show the message and go on.
    pub const CONTINUE: u32 = 2;
}
/// `SoftwareKeyboardResult`. Those of the console that neither the C++ nor this gives: -2 invalid input, -3 out of
/// memory, 10 to 12 HOME, reset and POWER, 20 and 21 for a right and a wrong parental PIN.
pub(super) mod return_code {
    pub const NONE: i32 = -1;
    /// The left button, by the number of buttons less one. The others follow.
    pub const CLICK: [i32; 3] = [0, 1, 3];
    /// The callback said [`CLOSE`](super::callback::CLOSE).
    pub const BANNED_INPUT: i32 = 30;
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
impl ValidationError {
    /// In the words of the C++ app.
    fn text(self, max_length: u16) -> String {
        match self {
            Self::FixedLengthRequired => format!("Text length is not correct (should be {max_length} characters)"),
            Self::MaxLengthExceeded => format!("Text is too long (should be no more than {max_length} characters)"),
            Self::BlankInputNotAllowed => "Blank input is not allowed".into(),
            Self::EmptyInputNotAllowed => "Empty input is not allowed".into(),
            _ => "Invalid input".into(),
        }
    }
}

/// `ValidateFilters`: whether the text has what it may not have. The host can ask at each change of the text.
/// Profanity is not looked for, as in the C++.
pub fn validate_filters(request: &KeyboardRequest, text: &str) -> Result<(), ValidationError> {
    let digits = text.bytes().filter(u8::is_ascii_digit).count();
    let refused = [
        (request.prevent_digit && digits > request.max_digits.into(), ValidationError::MaxDigitsExceeded),
        (request.prevent_at && text.contains('@'), ValidationError::AtSignNotAllowed),
        (request.prevent_percent && text.contains('%'), ValidationError::PercentNotAllowed),
        (request.prevent_backslash && text.contains('\\'), ValidationError::BackslashNotAllowed),
    ];
    refused.iter().find(|(is_refused, _)| *is_refused).map_or(Ok(()), |(_, error)| Err(*error))
}

/// `SoftwareKeyboard::Finalize` without the frontend; Android asks before it closes the dialog. Only for the button that
/// confirms, the last one: the others take any text.
pub fn validate(request: &KeyboardRequest, text: &str) -> Result<(), ValidationError> {
    validate_filters(request, text)?;
    let length = text.encode_utf16().count();
    let max_length = request.max_length.into();
    if length > max_length {
        return Err(ValidationError::MaxLengthExceeded);
    }
    // `isspace`. An empty text is blank as well, even for `NotBlank`, which on the console should accept it.
    let is_blank = text.bytes().all(|byte| matches!(byte, b' ' | b'\t'..=b'\r'));
    match request.accepted {
        AcceptedInput::FixedLength if length != max_length => Err(ValidationError::FixedLengthRequired),
        AcceptedInput::NotEmptyAndNotBlank | AcceptedInput::NotBlank if is_blank => {
            Err(ValidationError::BlankInputNotAllowed)
        }
        AcceptedInput::NotEmpty if text.is_empty() => Err(ValidationError::EmptyInputNotAllowed),
        _ => Ok(()),
    }
}

pub(super) struct Keyboard {
    config: Config,
    /// Of the application, for the text.
    text: Option<KRef>,
    dialog: Dialog,
}
impl Default for Keyboard {
    fn default() -> Self {
        Self { config: Config::zeroed(), text: None, dialog: Dialog::Closed }
    }
}

impl Keyboard {
    pub fn start(&mut self, m: &mut Machine, parameter: MessageParameter) -> Action {
        self.config = read_parameter(&parameter.buffer);
        self.text = parameter.object;
        if self.config.filter_flags & filter::PROFANITY != 0 {
            log::info!("App requested swkbd profanity filter, but its not implemented.");
        }
        let initial = self.read_text(m, self.config.initial_text_offset);
        self.ask(m, initial, None);
        Action::Nothing
    }

    /// Closes with the configuration as it is.
    pub fn finish(&mut self) -> Action {
        self.text = None;
        self.dialog = Dialog::Closed;
        Action::Close(bytemuck::bytes_of(&self.config).to_vec())
    }

    /// The application has looked at the text.
    pub fn callback_result(&mut self, m: &mut Machine, buffer: &[u8]) -> Action {
        self.config = read_parameter(buffer);
        let message = utf16_until_nul(&self.config.callback_msg);
        match self.config.callback_result {
            callback::OK => self.finish(),
            callback::CLOSE => {
                m.host.event(HostEvent::Message(message));
                self.config.return_code = return_code::BANNED_INPUT;
                self.config.text_offset = 0;
                self.config.text_length = 0;
                self.finish()
            }
            callback::CONTINUE => {
                let typed = self.read_text(m, self.config.text_offset);
                self.ask(m, typed, Some(message));
                Action::Nothing
            }
            other => {
                log::error!("Unknown result of the keyboard callback: {other}");
                self.finish()
            }
        }
    }

    pub fn poll(&mut self, m: &mut Machine, reply: Option<HostReply>) -> Action {
        match self.dialog {
            Dialog::Closed => return Action::Nothing,
            Dialog::Lost => {
                let initial = self.read_text(m, self.config.initial_text_offset);
                self.ask(m, initial, None);
                return Action::Nothing;
            }
            Dialog::Open => {}
        }
        // Without buttons there is nothing to press, and no reply to wait for.
        if reply.is_none() && self.config.buttons <= 2 {
            return Action::Nothing;
        }
        let request = self.request();
        let (text, button) = match reply {
            _ if request.buttons.is_empty() => (String::new(), 0),
            Some(HostReply::Keyboard { text, button }) => (text, button.min(request.buttons.len() - 1)),
            other => {
                log::error!("the keyboard cannot do anything with {other:?}");
                return Action::Nothing;
            }
        };
        // Skip the check when OK is not pressed.
        if button + 1 == request.buttons.len()
            && let Err(error) = validate(&request, &text)
        {
            self.ask(m, text, Some(error.text(request.max_length)));
            return Action::Nothing;
        }
        self.dialog = Dialog::Closed;
        self.config.return_code = match request.buttons.len() {
            0 => return_code::NONE, // TODO of the C++: find out what is actually returned.
            buttons => return_code::CLICK[buttons - 1] + button as i32,
        };
        self.config.text_length = self.write_text(m, &text);
        self.config.text_offset = 0;
        if self.config.filter_flags & filter::CALLBACK != 0 {
            Action::Message(bytemuck::bytes_of(&self.config).to_vec())
        } else {
            self.finish()
        }
    }

    fn ask(&mut self, m: &mut Machine, initial: String, error: Option<String>) {
        self.dialog = Dialog::Open;
        let request = KeyboardRequest { initial, error, ..self.request() };
        // Without buttons the host could not answer; `poll` does.
        if !request.buttons.is_empty() {
            m.host.event(HostEvent::Keyboard(request));
        }
    }

    /// The configuration for the host. The label of a button is empty if the host should use its own word for it.
    fn request(&self) -> KeyboardRequest {
        let config = &self.config;
        let label = |slot: usize| utf16_until_nul(&config.button_text[slot]);
        // The last slot is for OK, also if there are fewer than three buttons. Some fill the slots from the left.
        let ok = |slots: &[usize]| slots.iter().map(|&slot| label(slot)).find(|text| !text.is_empty());
        let buttons = match config.buttons {
            0 => vec![ok(&[2, 1, 0]).unwrap_or_default()],
            1 => vec![label(0), ok(&[2, 1]).unwrap_or_default()],
            2 => vec![label(0), label(1), label(2)],
            3 => Vec::new(),
            other => {
                log::error!("Unknown button config {other}");
                Vec::new()
            }
        };
        let prevents = |flag| config.filter_flags & flag != 0;
        KeyboardRequest {
            kind: match config.kind {
                1 => KeyboardType::Qwerty,
                2 => KeyboardType::NumPad,
                3 => KeyboardType::Western,
                _ => KeyboardType::Normal,
            },
            accepted: match config.valid_input {
                0 => AcceptedInput::Anything,
                1 => AcceptedInput::NotEmpty,
                2 => AcceptedInput::NotEmptyAndNotBlank,
                3 => AcceptedInput::NotBlank,
                4 => AcceptedInput::FixedLength,
                other => {
                    // TODO of the C++: what does hardware do in this case?
                    log::error!("Application requested unknown validation method. Method: {other}");
                    AcceptedInput::Anything
                }
            },
            max_length: config.max_text_length,
            multiline: config.multiline != 0,
            password: config.password_mode != 0,
            hint: utf16_until_nul(&config.hint_text),
            initial: String::new(),
            buttons,
            max_digits: config.max_digits,
            prevent_digit: prevents(filter::DIGITS),
            prevent_at: prevents(filter::AT),
            prevent_percent: prevents(filter::PERCENT),
            prevent_backslash: prevents(filter::BACKSLASH),
            prevent_profanity: prevents(filter::PROFANITY),
            error: None,
        }
    }

    /// The memory for the text and its size.
    fn memory<'a>(&'a self, m: &Machine) -> Option<(&'a KRef, u32)> {
        let memory = self.text.as_ref()?;
        Some((memory, m.kernel.get::<SharedMemory>(memory.id())?.size))
    }
    /// The text at an offset in the shared memory, up to its NUL. Empty if the offset is outside.
    fn read_text(&self, m: &Machine, offset: u32) -> String {
        let Some((memory, size)) = self.memory(m) else { return String::new() };
        let room = size.saturating_sub(offset) as usize / 2;
        if room == 0 {
            return String::new();
        }
        let mut units = vec![0u16; room.min(self.config.max_text_length.into())];
        m.kernel.read_shared(memory.id(), offset, bytemuck::cast_slice_mut(&mut units));
        utf16_until_nul(&units)
    }
    /// Puts the text and a NUL at the start of the shared memory and returns the units without the NUL. The C++ writes past
    /// the end if a text is too long; here it is cut.
    fn write_text(&self, m: &Machine, text: &str) -> u16 {
        let Some((memory, size)) = self.memory(m) else {
            log::error!("the application gave the keyboard no memory for the text");
            return 0;
        };
        let room = (size as usize / 2).min(u16::MAX.into()).saturating_sub(1);
        let mut units = Vec::new();
        for character in text.chars() {
            if units.len() + character.len_utf16() > room {
                log::error!("the text is too long for the memory of the application, {size:#x} bytes");
                break;
            }
            units.extend_from_slice(character.encode_utf16(&mut [0; 2]));
        }
        let length = units.len() as u16;
        units.push(0);
        m.kernel.write_shared(memory.id(), 0, bytemuck::cast_slice(&units));
        length
    }

    pub fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&self.config);
        w.object(self.text.as_ref());
        self.dialog.save(w);
    }
    pub fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        self.config = r.pod()?;
        self.text = r.object()?;
        self.dialog = Dialog::load(r)?;
        Ok(())
    }
}
