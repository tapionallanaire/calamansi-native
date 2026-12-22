// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-hle-applets`: the applets with a host that writes down what it is asked.
//!
//! `handle` and `poll` are what the manager reaches through `receive` and `update`.

use super::keyboard::{callback, filter};
use super::*;
use crate::services::testing::Rig;
use bytemuck::Zeroable;
use cal3ds_api::host::{AcceptedInput, Host, InputState, KeyboardRequest, KeyboardType};
use cal3ds_common::files::UserDirs;
use cal3ds_common::math::copy_utf16;
use cal3ds_fs::archive::{FormatInfo, MediaType};
use cal3ds_fs::ext_save;
use cal3ds_fs::mii::{ChecksummedMii, MiiData};
use cal3ds_kernel::process::SharedMemory;
use parking_lot::Mutex;
use std::sync::Arc;

#[derive(Default)]
struct Recorder(Mutex<Vec<HostEvent>>);
impl Host for Recorder {
    fn input(&self) -> InputState {
        InputState::default()
    }
    fn event(&self, event: HostEvent) {
        self.0.lock().push(event);
    }
}

struct Stage {
    rig: Rig,
    host: Arc<Recorder>,
    applet: LibraryApplet,
}
impl Stage {
    fn new(id: AppletId) -> Self {
        let mut rig = Rig::new();
        let host = Arc::new(Recorder::default());
        rig.m.host = host.clone();
        Self { rig, host, applet: LibraryApplet::new(id, AppletId::APPLICATION).unwrap() }
    }
    fn send(&mut self, signal: SignalType, object: Option<&KRef>, buffer: &[u8]) -> KResult<Action> {
        let parameter =
            MessageParameter { signal, object: object.cloned(), buffer: buffer.into(), ..Default::default() };
        self.applet.handle(&mut self.rig.m, parameter)
    }
    fn poll(&mut self, reply: Option<HostReply>) -> Action {
        self.applet.poll(&mut self.rig.m, reply)
    }
    fn typed(&mut self, text: &str, button: usize) -> Action {
        self.poll(Some(HostReply::Keyboard { text: text.into(), button }))
    }
    fn events(&self) -> Vec<HostEvent> {
        std::mem::take(&mut self.host.0.lock())
    }
    fn asked(&self) -> KeyboardRequest {
        match &self.events()[..] {
            [HostEvent::Keyboard(request)] => request.clone(),
            other => panic!("{other:?}"),
        }
    }
    fn memory(&mut self, size: u32) -> KRef {
        self.rig.m.kernel.create_applet_shared_memory(0, size, 3, 3, "text")
    }
    fn units<const N: usize>(&self, memory: &KRef) -> [u16; N] {
        let mut units = [0; N];
        self.rig.m.kernel.read_shared(memory.id(), 0, bytemuck::cast_slice_mut(&mut units));
        units
    }
    fn start_keyboard(&mut self, config: &[u8; 0x400]) -> KRef {
        let memory = self.memory(0x1000);
        assert_eq!(self.send(SignalType::Wakeup, Some(&memory), config), Ok(Action::Nothing));
        memory
    }
}

fn units(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}
/// `SoftwareKeyboardConfig` by the offsets of libctru's `SwkbdState`.
fn config(edits: &[(usize, &[u8])]) -> [u8; 0x400] {
    let mut config = [0; 0x400];
    config[0x20] = 16; // max_text_length
    config[0x120..0x124].fill(0xFF); // initial_text_offset: none
    for (at, bytes) in edits {
        config[*at..at + bytes.len()].copy_from_slice(bytes);
    }
    config
}
fn word(buffer: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(buffer[at..at + 4].try_into().unwrap())
}
fn closed(action: Action) -> Vec<u8> {
    match action {
        Action::Close(buffer) => buffer,
        other => panic!("{other:?}"),
    }
}

#[test]
fn there_are_eight_applets() {
    for id in [0x201, 0x202, 0x206, 0x207, 0x401, 0x402, 0x406, 0x407] {
        let applet = create(AppletId(id), AppletId::APPLICATION, false).unwrap();
        assert_eq!((applet.id(), applet.is_running(), applet.is_active()), (AppletId(id), true, false));
    }
    assert!(create(AppletId::TIGER, AppletId::APPLICATION, false).is_none());
    assert!(create(AppletId::NONE, AppletId::APPLICATION, true).is_none());
}

#[test]
fn a_request_is_answered_with_memory_for_the_picture() {
    for id in [AppletId::SOFTWARE_KEYBOARD_1, AppletId::ED_1, AppletId::ERROR, AppletId::MINT] {
        let mut stage = Stage::new(id);
        let mut info = [0; 0x20];
        info[..4].copy_from_slice(&0x5000u32.to_le_bytes());
        let Ok(Action::Respond(memory)) = stage.send(SignalType::Request, None, &info) else { panic!("{id:?}") };
        assert_eq!(stage.rig.m.kernel.get::<SharedMemory>(memory.id()).unwrap().size, 0x5000);
        assert_eq!(stage.applet.framebuffer, Some(memory));
        assert!(!stage.applet.is_active);

        assert_eq!(stage.send(SignalType::Exit, None, &[]), Err(ResultCode::UNKNOWN));
        if id != AppletId::SOFTWARE_KEYBOARD_1 {
            assert_eq!(stage.send(SignalType::Message, None, &[]), Err(ResultCode::UNKNOWN));
        }
    }
}

#[test]
fn the_host_gets_what_the_game_asks_for() {
    let mut stage = Stage::new(AppletId::SOFTWARE_KEYBOARD_2);
    let memory = stage.memory(0x1000);
    stage.rig.m.kernel.write_shared(memory.id(), 0x10, &units("Link\0junk"));
    let config = config(&[
        (0x00, &[2]),                        // number pad
        (0x04, &[2]),                        // three buttons
        (0x08, &[4]),                        // fixed length
        (0x0C, &[2]),                        // hidden after a delay
        (0x18, &[1 | 1 << 2 | 1 << 4]),      // digits, percent, profanity
        (0x24, &[3]),                        // max_digits
        (0x26, &units("No")),                // left
        (0x48, &units("Hm")),                // middle
        (0x6A, &units("0123456789abcdefg")), // right, without a NUL
        (0x90, &units("Your name")),         // hint
        (0x113, &[1]),                       // multiline
        (0x120, &[0x10, 0, 0, 0]),           // initial_text_offset
    ]);
    assert_eq!(stage.send(SignalType::Wakeup, Some(&memory), &config), Ok(Action::Nothing));
    assert!(stage.applet.is_active);
    let expected = KeyboardRequest {
        kind: KeyboardType::NumPad,
        accepted: AcceptedInput::FixedLength,
        max_length: 16,
        multiline: true,
        password: true,
        hint: "Your name".into(),
        initial: "Link".into(),
        buttons: vec!["No".into(), "Hm".into(), "0123456789abcdefg".into()],
        max_digits: 3,
        prevent_digit: true,
        prevent_at: false,
        prevent_percent: true,
        prevent_backslash: false,
        prevent_profanity: true,
        error: None,
    };
    assert_eq!(stage.asked(), expected);
    // It asks once and waits.
    assert_eq!((stage.poll(None), stage.poll(None)), (Action::Nothing, Action::Nothing));
    assert_eq!(stage.poll(Some(HostReply::Mii(None))), Action::Nothing);
    assert!(stage.events().is_empty());
}

/// The label for OK is in the last slot, whatever the number of buttons.
#[test]
fn labels() {
    let labels = |buttons: u8, slots: [&str; 3]| {
        let mut stage = Stage::new(AppletId::SOFTWARE_KEYBOARD_1);
        let slots = slots.map(units);
        stage.start_keyboard(&config(&[(4, &[buttons]), (0x26, &slots[0]), (0x48, &slots[1]), (0x6A, &slots[2])]));
        stage.asked().buttons
    };
    assert_eq!(labels(0, ["", "", "Go"]), ["Go"]);
    assert_eq!(labels(0, ["Go", "", ""]), ["Go"]);
    assert_eq!(labels(0, ["", "", ""]), [""]);
    assert_eq!(labels(1, ["No", "", "Yes"]), ["No", "Yes"]);
    assert_eq!(labels(1, ["No", "Yes", ""]), ["No", "Yes"]);
    assert_eq!(labels(2, ["No", "", "Yes"]), ["No", "", "Yes"]);
}

#[test]
fn the_text_and_the_button_reach_the_game() {
    let results = [(0, 0, 0), (1, 0, 1), (1, 1, 2), (2, 0, 3), (2, 1, 4), (2, 2, 5), (1, 9, 2)];
    for (buttons, button, result) in results {
        let mut stage = Stage::new(AppletId::SOFTWARE_KEYBOARD_1);
        let given = config(&[(4, &[buttons]), (0x144, &[7]), (0x3FC, &[0xAB])]);
        let memory = stage.start_keyboard(&given);
        stage.rig.m.kernel.write_shared(memory.id(), 0, &[0xEE; 12]);
        let answer = closed(stage.typed("Zoé", button));
        let mut expected = given;
        expected[0x138..0x13C].copy_from_slice(&i32::to_le_bytes(result));
        expected[0x144] = 0;
        expected[0x148] = 3;
        assert_eq!(answer, expected);
        // Nothing after the NUL is touched: the dictionary and the state of the keyboard can lie there.
        assert_eq!(stage.units::<6>(&memory), [0x5A, 0x6F, 0xE9, 0, 0xEEEE, 0xEEEE]);
        // A second press of the user has no effect.
        assert_eq!(stage.typed("again", button), Action::Nothing);
    }
}

#[test]
fn a_keyboard_without_buttons_answers_itself() {
    for buttons in [3, 77] {
        let mut stage = Stage::new(AppletId::SOFTWARE_KEYBOARD_1);
        // Nothing checks the text, although it is empty.
        let memory = stage.start_keyboard(&config(&[(4, &[buttons]), (8, &[1])]));
        assert!(stage.events().is_empty());
        let answer = closed(stage.poll(None));
        assert_eq!((word(&answer, 0x138), word(&answer, 0x148)), (u32::MAX, 0));
        assert_eq!(stage.units::<1>(&memory), [0]);
    }
}

#[test]
fn only_the_button_that_confirms_wants_a_valid_text() {
    let mut stage = Stage::new(AppletId::SOFTWARE_KEYBOARD_1);
    stage.start_keyboard(&config(&[(4, &[1]), (8, &[2]), (0x20, &[4])]));
    let first = stage.asked();
    assert_eq!(stage.typed("Ganon", 1), Action::Nothing);
    let error = Some("Text is too long (should be no more than 4 characters)".to_owned());
    assert_eq!(stage.asked(), KeyboardRequest { initial: "Ganon".into(), error, ..first.clone() });
    assert_eq!(stage.typed("  ", 1), Action::Nothing);
    assert_eq!(stage.asked().error.as_deref(), Some("Blank input is not allowed"));
    assert_eq!(word(&closed(stage.typed("Ganon", 0)), 0x138), 1);
}

#[test]
fn a_text_too_long_for_the_memory_is_cut_between_characters() {
    let mut stage = Stage::new(AppletId::SOFTWARE_KEYBOARD_1);
    let memory = stage.memory(8);
    stage.send(SignalType::Wakeup, Some(&memory), &config(&[])).unwrap();
    let answer = closed(stage.typed("ab\u{1F34B}c", 0));
    assert_eq!(answer[0x148..0x14A], [2, 0]);
    assert_eq!(stage.units::<3>(&memory), [0x61, 0x62, 0]);
    // No memory at all, and a configuration that is too short.
    let mut stage = Stage::new(AppletId::SOFTWARE_KEYBOARD_1);
    stage.send(SignalType::Wakeup, None, &[0; 0x20]).unwrap();
    assert_eq!(closed(stage.typed("", 0)).len(), 0x400);
}

#[test]
fn the_callback_of_the_game_decides() {
    let mut stage = Stage::new(AppletId::SOFTWARE_KEYBOARD_1);
    let given = config(&[(4, &[1]), (0x18, &filter::CALLBACK.to_le_bytes())]);
    let memory = stage.start_keyboard(&given);
    let first = stage.asked();
    let Action::Message(mut message) = stage.typed("bad", 1) else { panic!() };
    assert_eq!((word(&message, 0x138), word(&message, 0x148)), (2, 3));
    assert_eq!(stage.units::<4>(&memory), [0x62, 0x61, 0x64, 0]);
    // Until the game has decided, the host has no say.
    assert_eq!((stage.typed("x", 1), stage.poll(None)), (Action::Nothing, Action::Nothing));

    message[0x150..0x158].copy_from_slice(&units("Nope"));
    message[0x14C] = callback::CONTINUE as u8;
    assert_eq!(stage.send(SignalType::Message, None, &message), Ok(Action::Nothing));
    assert_eq!(stage.asked(), KeyboardRequest { initial: "bad".into(), error: Some("Nope".into()), ..first });
    let Action::Message(mut message) = stage.typed("good", 1) else { panic!() };
    message[0x14C] = callback::OK as u8;
    assert_eq!(closed(stage.send(SignalType::Message, None, &message).unwrap()), message);
    assert!(stage.events().is_empty());
}

#[test]
fn the_callback_of_the_game_can_close_the_keyboard() {
    let mut stage = Stage::new(AppletId::SOFTWARE_KEYBOARD_1);
    stage.start_keyboard(&config(&[(0x18, &filter::CALLBACK.to_le_bytes())]));
    stage.events();
    let Action::Message(mut message) = stage.typed("bad", 0) else { panic!() };
    message[0x14C] = callback::CLOSE as u8;
    message[0x150..0x158].copy_from_slice(&units("Nope"));
    let answer = closed(stage.send(SignalType::Message, None, &message).unwrap());
    assert_eq!(stage.events(), [HostEvent::Message("Nope".into())]);
    assert_eq!((word(&answer, 0x138), word(&answer, 0x144), word(&answer, 0x148)), (30, 0, 0));
}

#[test]
fn a_cancelled_keyboard_gives_the_configuration_back() {
    let mut stage = Stage::new(AppletId::SOFTWARE_KEYBOARD_1);
    let given = config(&[(4, &[1]), (0x138, &[0xFF; 4])]);
    stage.start_keyboard(&given);
    assert_eq!(closed(stage.send(SignalType::WakeupByCancel, None, &[]).unwrap()), given);
    assert_eq!(stage.events().last(), Some(&HostEvent::CloseDialog));
    assert_eq!(stage.typed("late", 1), Action::Nothing);
}

#[test]
fn what_a_text_may_have() {
    use ValidationError::*;
    let request = |accepted| KeyboardRequest { accepted, max_length: 4, ..Default::default() };
    let check = |accepted, text| validate(&request(accepted), text).err();
    assert_eq!(check(AcceptedInput::Anything, ""), None);
    assert_eq!(check(AcceptedInput::Anything, "12345"), Some(MaxLengthExceeded));
    // The length is that of UTF-16.
    assert_eq!(check(AcceptedInput::Anything, "éééé"), None);
    assert_eq!(check(AcceptedInput::Anything, "\u{1F34B}\u{1F34B}a"), Some(MaxLengthExceeded));
    assert_eq!(check(AcceptedInput::FixedLength, "\u{1F34B}\u{1F34B}"), None);
    assert_eq!(check(AcceptedInput::FixedLength, "123"), Some(FixedLengthRequired));
    assert_eq!(check(AcceptedInput::NotEmpty, ""), Some(EmptyInputNotAllowed));
    assert_eq!(check(AcceptedInput::NotEmpty, " "), None);
    for accepted in [AcceptedInput::NotBlank, AcceptedInput::NotEmptyAndNotBlank] {
        assert_eq!(check(accepted, ""), Some(BlankInputNotAllowed));
        assert_eq!(check(accepted, " \t\x0B\n"), Some(BlankInputNotAllowed));
        assert_eq!(check(accepted, " a"), None);
        // A wide space is no `isspace`.
        assert_eq!(check(accepted, "\u{3000}"), None);
    }

    let filters = KeyboardRequest {
        max_length: 2,
        max_digits: 2,
        prevent_digit: true,
        prevent_at: true,
        prevent_percent: true,
        prevent_backslash: true,
        prevent_profanity: true,
        ..Default::default()
    };
    let texts = [
        ("a1b2", None),
        ("１２３", None),
        ("1a23@", Some(MaxDigitsExceeded)),
        ("a@b%", Some(AtSignNotAllowed)),
        ("\\%", Some(PercentNotAllowed)),
        ("\\", Some(BackslashNotAllowed)),
    ];
    for (text, error) in texts {
        assert_eq!(validate_filters(&filters, text).err(), error, "{text}");
        assert_eq!(validate_filters(&KeyboardRequest::default(), text), Ok(()));
    }
    // Filters come before the length.
    assert_eq!(validate(&filters, "123"), Err(MaxDigitsExceeded));
    assert_eq!(validate(&filters, "abc"), Err(MaxLengthExceeded));
}

#[test]
fn the_eula_is_agreed_to_and_errors_are_not_shown() {
    for (kind, result) in [(5, 1), (0, 0), (1, 0)] {
        let mut stage = Stage::new(AppletId::ERROR);
        let mut parameter = vec![0x11; 0xF80];
        parameter[0] = kind;
        parameter[0xF70..0xF74].fill(0);
        let mut expected = parameter.clone();
        expected[0xF70] = result;
        assert_eq!(closed(stage.send(SignalType::Wakeup, None, &parameter).unwrap()), expected);
        assert_eq!(stage.poll(None), Action::Nothing);
        assert!(stage.events().is_empty());
    }
    let mut stage = Stage::new(AppletId::ERROR_2);
    let answer = closed(stage.send(SignalType::Wakeup, None, &[5, 1]).unwrap());
    assert_eq!((answer.len(), &answer[..3], word(&answer, 0xF70)), (0xF80, &[5, 1, 0][..], 1));
    assert_eq!(closed(stage.send(SignalType::WakeupByCancel, None, &[]).unwrap()), [0; 0xF80]);
}

#[test]
fn mint_answers_with_zeros() {
    let mut stage = Stage::new(AppletId::MINT);
    assert_eq!(closed(stage.send(SignalType::Wakeup, None, &[7; 0x88]).unwrap()), [0; 0x88]);
    assert!(closed(stage.send(SignalType::WakeupByCancel, None, &[]).unwrap()).is_empty());
}

/// A folder for the files of the user that goes away with the test.
struct Folder(std::path::PathBuf);
impl Folder {
    fn new(name: &str) -> (Self, UserDirs) {
        let path = std::env::temp_dir().join(format!("cal3ds-applets-{name}-{}", std::process::id()));
        (Self(path.clone()), UserDirs::new(path))
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn mii(id: u32, name: &str) -> MiiData {
    let mut mii = MiiData::standard();
    let mut units = [0; 10];
    copy_utf16(&mut units, name);
    mii.set_mii_id(id);
    mii.set_name_units(units);
    mii
}
/// Puts Miis into places of the database.
fn write_miis(dirs: &UserDirs, len: usize, miis: &[(usize, MiiData)]) {
    let id = 0x0004_8000_F000_000B;
    ext_save::create(dirs, None, &ext_save::binary_path(MediaType::Nand, id), &FormatInfo::default(), 0, 0, None)
        .unwrap();
    let mut file = vec![0; len];
    file[..8].copy_from_slice(b"CFOG\0\0\0\x01");
    for (place, mii) in miis {
        file[8 + place * 0x5C..][..0x5C].copy_from_slice(&mii.0);
    }
    std::fs::write(ext_save::path(dirs, MediaType::Nand, id).join("user/CFL_DB.dat"), file).unwrap();
}

#[test]
fn miis_of_the_user() {
    let (_folder, dirs) = Folder::new("miis");
    assert_eq!(load_miis(&dirs), []);
    let (first, last) = (mii(7, "Mario"), mii(9, "Luigi"));
    // The place after the last of the hundred is not one of them.
    write_miis(&dirs, 0xC820, &[(0, first), (3, mii(0, "nobody")), (99, last), (100, mii(8, "Wario"))]);
    assert_eq!(load_miis(&dirs), [first, last]);
    write_miis(&dirs, 8 + 0x5C * 2, &[(1, first)]);
    assert_eq!(load_miis(&dirs), [first]);
}

fn start_selector(stage: &mut Stage, initial: u32) {
    let mut config = [0; 0x104];
    config[0] = 1;
    config[8..0x12].copy_from_slice(&units("Who?\0"));
    config[0x90..0x94].copy_from_slice(&initial.to_le_bytes());
    assert_eq!(stage.send(SignalType::Wakeup, None, &config), Ok(Action::Nothing));
}

#[test]
fn the_user_chooses_a_mii() {
    let (_folder, dirs) = Folder::new("choose");
    write_miis(&dirs, 0xC820, &[(5, mii(7, "Mario"))]);
    let answer = |choice, code: u8, chosen: MiiData, initial, shown| {
        let mut stage = Stage::new(AppletId::ED_1);
        stage.rig.m.dirs = dirs.clone();
        start_selector(&mut stage, initial);
        let names = vec!["Standard Mii".into(), "Mario".into()];
        let expected = HostEvent::MiiSelector { title: "Who?".into(), cancel: true, names, initial: shown };
        assert_eq!(stage.events(), [expected]);
        assert_eq!(stage.poll(None), Action::Nothing);
        let answer = closed(stage.poll(Some(HostReply::Mii(choice))));
        // Codes are big endian.
        assert_eq!(answer[..0xC], [0, 0, 0, code, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(&answer[0xC..0x6C], bytemuck::bytes_of(&ChecksummedMii::from(chosen)));
        assert_eq!(answer[0x6C..], [0; 0x18]);
        assert_eq!(stage.poll(Some(HostReply::Mii(choice))), Action::Nothing);
    };
    answer(Some(0), 0, MiiData::standard(), 0, 0);
    answer(Some(1), 0, mii(7, "Mario"), 1, 1);
    answer(Some(2), 0, MiiData::standard(), 2, 0);
    answer(None, 1, MiiData::zeroed(), u32::MAX, 0);
}

#[test]
fn a_cancelled_selector_answers_with_zeros() {
    let mut stage = Stage::new(AppletId::ED_2);
    start_selector(&mut stage, 0);
    assert_eq!(closed(stage.send(SignalType::WakeupByCancel, None, &[]).unwrap()), [0; 0x84]);
    assert_eq!(stage.events().last(), Some(&HostEvent::CloseDialog));
}

#[test]
fn a_host_without_dialogs() {
    let mut stage = Stage::new(AppletId::SOFTWARE_KEYBOARD_1);
    stage.start_keyboard(&config(&[(4, &[2])]));
    let reply = default_reply(&HostEvent::Keyboard(stage.asked()), "Azahar").unwrap();
    assert_eq!(reply, HostReply::Keyboard { text: "Azahar".into(), button: 2 });
    assert_eq!(word(&closed(stage.poll(Some(reply))), 0x138), 5);
    let mut stage = Stage::new(AppletId::ED_1);
    start_selector(&mut stage, 0);
    assert_eq!(default_reply(&stage.events()[0], ""), Some(HostReply::Mii(Some(0))));
    assert_eq!(default_reply(&HostEvent::Exited, ""), None);
}

/// An applet that ended and starts again before the manager has looked stays until the user has answered.
#[test]
fn an_applet_can_start_twice() {
    let mut stage = Stage::new(AppletId::SOFTWARE_KEYBOARD_1);
    (stage.applet.is_running, stage.applet.is_active) = (false, false);
    stage.start_keyboard(&config(&[]));
    assert!(stage.applet.is_running() && stage.applet.is_active());
}

#[test]
fn after_a_state_the_keyboard_has_its_text_to_start_with() {
    let mut stage = Stage::new(AppletId::SOFTWARE_KEYBOARD_1);
    let memory = stage.memory(0x1000);
    stage.rig.m.kernel.write_shared(memory.id(), 0x10, &units("Link\0"));
    stage.send(SignalType::Wakeup, Some(&memory), &config(&[(0x120, &[0x10, 0, 0, 0])])).unwrap();
    let first = stage.asked();
    assert_eq!(first.initial, "Link");
    let mut state = Vec::new();
    stage.applet.save(&mut StateWriter::new(&mut state, StateMode::SaveState));
    let mut objects = vec![None; memory.id().index as usize + 1];
    *objects.last_mut().unwrap() = Some(memory);
    let mut r = StateReader::new(&state, StateMode::SaveState);
    r.set_objects(objects);
    stage.applet.load(&mut r).unwrap();
    assert_eq!(stage.poll(None), Action::Nothing);
    assert_eq!(stage.asked(), first);
}

#[test]
fn a_state_asks_the_host_again() {
    for (id, reply) in [
        (AppletId::SOFTWARE_KEYBOARD_1, HostReply::Keyboard { text: "hi".into(), button: 0 }),
        (AppletId::ED_1, HostReply::Mii(Some(0))),
    ] {
        for (mode, asks) in [(StateMode::SaveState, 1), (StateMode::RunAhead, 0)] {
            let mut stage = Stage::new(id);
            let mut objects = Vec::new();
            if id == AppletId::ED_1 {
                start_selector(&mut stage, 0);
            } else {
                let memory = stage.start_keyboard(&config(&[]));
                objects.resize(memory.id().index as usize + 1, None);
                *objects.last_mut().unwrap() = Some(memory);
            }
            stage.events();
            let mut state = Vec::new();
            stage.applet.save(&mut StateWriter::new(&mut state, mode));
            stage.applet = LibraryApplet::new(id, AppletId::APPLICATION).unwrap();
            let mut r = StateReader::new(&state, mode);
            r.set_objects(objects);
            stage.applet.load(&mut r).unwrap();
            assert!(stage.applet.is_active && r.remaining() == 0);
            assert_eq!(stage.poll(None), Action::Nothing);
            assert_eq!(stage.events().len(), asks);
            closed(stage.poll(Some(reply.clone())));
        }
    }
}
