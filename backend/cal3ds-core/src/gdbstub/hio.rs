// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/gdbstub/hio.cpp and hio.h. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `applets-misc-gdbstub`: a homebrew asks for a file of the PC that debugs it (host I/O, "File-I/O" in the manual
//! of GDB). `gdbHioDev` of libctru and Rosalina made the format.

use bytemuck::{Pod, Zeroable};
use std::fmt::Write;

/// `EINVAL` as GDB numbers it.
const EINVAL: i32 = 22;

/// The request in the memory of the program, and the answer in the same place.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct HioRequest {
    magic: [u8; 4],
    version: u32,
    /// With a NUL at the end, like the next one.
    function: [u8; 17],
    format: [u8; 9],
    _pad: [u8; 6],
    params: [u64; 8],
    string_lens: [u32; 8],

    result: i64,
    errno: i32,
    ctrl_c: u8,
    _pad2: [u8; 3],
}
const _: () = assert!(size_of::<HioRequest>() == 152, "as in libctru");

/// What became of a request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct HioReply {
    pub result: i64,
    pub errno: i32,
    /// The user pressed Ctrl-C meanwhile, and GDB wants the program to stop.
    pub ctrl_c: bool,
}
impl HioReply {
    pub const FAILED: Self = Self { result: -1, errno: EINVAL, ctrl_c: false };
}

fn text(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(bytes.split(|byte| *byte == 0).next().unwrap_or_default())
}

impl HioRequest {
    pub fn is_valid(&self) -> bool {
        self.magic == *b"GDB\0"
    }
    /// For GDB. `None` if a parameter has a type that does not exist.
    pub fn packet(&self) -> Option<String> {
        let mut packet = format!("F{}", text(&self.function));
        let mut string_lens = self.string_lens.iter();
        for (param, kind) in self.params.iter().zip(self.format).take_while(|(_, kind)| *kind != 0) {
            _ = match kind {
                // Pointers and `int` have 32 bits.
                b'i' | b'I' | b'p' => write!(packet, ",{:x}", *param as u32),
                b'l' | b'L' => write!(packet, ",{param:x}"),
                b's' => write!(packet, ",{:x}/{:x}", *param as u32, string_lens.next()?),
                _ => {
                    log::warn!("GDB stub: a file request has a parameter of type {:?}", kind as char);
                    return None;
                }
            };
        }
        Some(packet)
    }
    pub fn answered(self, reply: HioReply) -> Self {
        let HioReply { result, errno, ctrl_c } = reply;
        Self { format: [0; 9], result, errno, ctrl_c: ctrl_c.into(), ..self }
    }
}

/// `F<result>[,<errno>[,C]][;attachment]`, without the `F`.
pub(super) fn parse_reply(text: &[u8]) -> Option<HioReply> {
    let (negative, text) = match text {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, text),
    };
    let mut parts = text.split(|byte| *byte == b',');
    let result = parts.next().filter(|part| !part.is_empty()).map(super::hex)? as i64;
    let errno = parts.next().map_or(0, super::hex) as i32;
    let ctrl_c = match parts.next() {
        None | Some([]) => false,
        // An attachment may follow, which does not count.
        Some([b'C', ..]) => true,
        Some(_) => return None,
    };
    let reply = HioReply { result: if negative { result.wrapping_neg() } else { result }, errno, ctrl_c };
    parts.next().is_none_or(<[u8]>::is_empty).then_some(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_becomes_a_packet() {
        let mut request = HioRequest::zeroed();
        assert!(!request.is_valid());
        request.magic = *b"GDB\0";
        assert!(request.is_valid());
        request.function[..4].copy_from_slice(b"open");
        assert_eq!(request.packet().unwrap(), "Fopen");
        request.format[..3].copy_from_slice(b"sii");
        request.params = [0x1_0800_0010, 0x601, 0xFFFF_FFFF_0000_01B6, 5, 6, 7, 8, 9];
        request.string_lens[0] = 12;
        assert_eq!(request.packet().unwrap(), "Fopen,8000010/c,601,1b6");
        // All eight, with the lengths for the strings only.
        request.format[..8].copy_from_slice(b"lspLIsil");
        request.string_lens[1] = 3;
        assert_eq!(request.packet().unwrap(), "Fopen,108000010,601/c,1b6,5,6,7/3,8,9");
        request.format[1] = b'x';
        assert_eq!(request.packet(), None);
    }

    #[test]
    fn the_answer_has_its_place() {
        let mut request = HioRequest::zeroed();
        request.format[0] = b'i';
        request.params[0] = 7;
        let answered = request.answered(HioReply { result: -2, errno: 9, ctrl_c: true });
        let bytes = bytemuck::bytes_of(&answered);
        assert_eq!((bytes[25], bytes[40]), (0, 7));
        assert_eq!(bytes[136..], [0xFE, 255, 255, 255, 255, 255, 255, 255, 9, 0, 0, 0, 1, 0, 0, 0]);
    }

    #[test]
    fn replies_of_gdb() {
        let reply = |result, errno, ctrl_c| Some(HioReply { result, errno, ctrl_c });
        assert_eq!(parse_reply(b"1f"), reply(0x1F, 0, false));
        assert_eq!(parse_reply(b"+0"), reply(0, 0, false));
        assert_eq!(parse_reply(b"-1,2"), reply(-1, 2, false));
        assert_eq!(parse_reply(b"-1,4,C"), reply(-1, 4, true));
        assert_eq!(parse_reply(b"0,0,C;more"), reply(0, 0, true));
        assert_eq!(parse_reply(b"0,"), reply(0, 0, false));
        for bad in [&b""[..], b",1", b"-", b"0,0,D", b"0,0,C,1"] {
            assert_eq!(parse_reply(bad), None, "{}", text(bad));
        }
    }
}
