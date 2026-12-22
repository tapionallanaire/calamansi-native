// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-c-ir-mic`: what a Circle Pad Pro says (`extra_hid.cpp`). `user.rs` has the connection to it.
//!
//! It sends its state as often as the game wants, and its calibration when it is asked.

/// What a game sends to the device. The first byte says what it is.
///
/// TODO of the C++: there are three more, 3 to 5.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    /// Sends the state every so many milliseconds from now on.
    Poll { period: u8 },
    /// The device answers with this.
    Answer(Vec<u8>),
}

const POLL: u8 = 1;
const READ_CALIBRATION: u8 = 2;
/// First bytes of what the device sends.
const STATE: u8 = 0x10;
const CALIBRATION_DATA: u8 = 0x11;

/// Read from a New 3DS.
///
/// TODO of the C++: a game can probably write it (with 3?), and then it should be kept somewhere.
#[rustfmt::skip]
const CALIBRATION: [u8; 0x40] = [
    0x00, 0x00, 0x08, 0x80, 0x85, 0xEB, 0x11, 0x3F, 0x85, 0xEB, 0x11, 0x3F, 0xFF, 0xFF, 0xFF, 0xF5,
    0xFF, 0x00, 0x08, 0x80, 0x85, 0xEB, 0x11, 0x3F, 0x85, 0xEB, 0x11, 0x3F, 0xFF, 0xFF, 0xFF, 0x65,
    0xFF, 0x00, 0x08, 0x80, 0x85, 0xEB, 0x11, 0x3F, 0x85, 0xEB, 0x11, 0x3F, 0xFF, 0xFF, 0xFF, 0x65,
    0xFF, 0x00, 0x08, 0x80, 0x85, 0xEB, 0x11, 0x3F, 0x85, 0xEB, 0x11, 0x3F, 0xFF, 0xFF, 0xFF, 0x65,
];

/// `None` for something the device does not understand, which it leaves without an answer.
pub fn understand(request: &[u8]) -> Option<Command> {
    match *request {
        // The last byte is unknown.
        [POLL, period, _] => Some(Command::Poll { period }),
        // The second byte may be the time in ms that the answer may take.
        [READ_CALIBRATION, _, o0, o1, s0, s1] => {
            // The device goes by 16 bytes, but repeats what it was asked for.
            let [offset, size] = [[o0, o1], [s0, s1]].map(|half| usize::from(u16::from_le_bytes(half) & !0xF));
            let Some(data) = CALIBRATION.get(offset..offset + size) else {
                log::error!(target: "Service.IR", "Read beyond the end of calibration data! (offset={offset}, size={size})");
                return None;
            };
            Some(Command::Answer([&[CALIBRATION_DATA, o0, o1, s0, s1], data].concat()))
        }
        [POLL | READ_CALIBRATION, ..] => {
            log::error!(target: "Service.IR", "Wrong request size ({}): {request:02x?}", request.len());
            None
        }
        _ => {
            log::error!(target: "Service.IR", "Unknown request: {request:02x?}");
            None
        }
    }
}

/// The state of the device. The C-stick goes from -1 to 1.
pub fn state(c_stick: [f32; 2], zl: bool, zr: bool) -> [u8; 6] {
    const CENTER: f32 = 2048.0;
    // TODO of the C++: not measured. It assumes that an axis uses all of the 12 bits.
    const RADIUS: f32 = 2047.0;
    // An Artic console can send more than the C-stick should give. The C++ lets that wrap around to the other side.
    let [x, y] = c_stick.map(|axis| ((CENTER + RADIUS * axis) as u32).min(0xFFF));
    let [x_low, middle, y_high, _] = (x | y << 12).to_le_bytes();
    // A full battery, and R, which is not held: that of the console itself counts.
    let buttons = 0x1F | u8::from(!zl) << 5 | u8::from(!zr) << 6 | 1 << 7;
    [STATE, x_low, middle, y_high, buttons, 0]
}
