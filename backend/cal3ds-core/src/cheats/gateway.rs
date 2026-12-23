// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-cheats-movie-y2r`: the codes of the Gateway cards.
// Ported from azahar-rf src/core/cheats/gateway_cheat.cpp. Copyright Citra / Azahar Emulator Project contributors.
//!
//! `XXXXXXXX YYYYYYYY` per line. The first digit says what it does, or the first two if it is a D. The rest of the first
//! number is an address. `offset` and `reg` are 0 at the start.
//!
//! | code | what it does |
//! |---|---|
//! | `0X Y`, `1X Y`, `2X Y` | word, half or byte at `X + offset` = Y |
//! | `3X Y` to `6X Y` | if Y is greater than, less than, equal to, not equal to the word at `X + offset` |
//! | `7X ZZZZYYYY` to `AX ZZZZYYYY` | the same with YYYY and the half there without the bits of ZZZZ |
//! | `BX` | `offset` = word at `X + offset` |
//! | `C0 Y` | start of a loop, which runs Y + 1 times. Loops do not nest |
//! | `D0` | end of an if |
//! | `D1` | end of a loop |
//! | `D2` | end of a loop, or after its last round the end of everything: `offset`, `reg` and all ifs are gone |
//! | `D3 Y` | `offset` = Y |
//! | `D4 Y`, `D5 Y` | `reg` += Y, `reg` = Y |
//! | `D6 Y`, `D7 Y`, `D8 Y` | word, half or byte at `Y + offset` = `reg`, and `offset` moves on behind it |
//! | `D9 Y`, `DA Y`, `DB Y` | `reg` = word, half or byte at `Y + offset` |
//! | `DC Y` | `offset` += Y |
//! | `DD Y` | if all buttons of Y are held |
//! | `EX Y` | copies Y bytes from the lines that follow to `X + offset` |

use cal3ds_api::{Pod, VAddr};
use cal3ds_mem::AddressSpace;

/// Lines that a cheat may carry out at one time. One with a D2 in an if inside of a loop never ends, and that would hold
/// the emulation up for ever, as it does in the C++. A real one stays far below.
const MAX_STEPS: u32 = 1_000_000;

/// `Line::code` of a line that is none.
const WRONG: u8 = 0xFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    /// The first digit, or two after a D. Those that the table does not have do nothing.
    code: u8,
    /// Of an `E`, the first number of a line that follows is data as a whole.
    first: u32,
    value: u32,
}

impl Line {
    /// What stands between the numbers does not matter.
    pub fn parse(line: &str) -> Self {
        let wrong = Self { code: WRONG, first: 0, value: 0 };
        let Ok(line): Result<&[u8; 17], _> = line.as_bytes().try_into() else { return wrong };
        let digit = |byte: u8| char::from(byte).to_digit(16).map(|digit| digit as u8);
        let code = match digit(line[0]) {
            Some(0xD) => digit(line[1]).map_or(0xD, |second| 0xD0 | second),
            Some(other) => other,
            None => return wrong,
        };
        let first = number(&line[..8]).unwrap_or(0);
        // The first number still counts if the line is data of an `E`.
        number(&line[9..]).map_or(Self { first, ..wrong }, |value| Self { code, first, value })
    }
    pub fn is_code(&self) -> bool {
        self.code != WRONG
    }
    fn address(&self) -> u32 {
        self.first & 0x0FFF_FFFF
    }
}

/// `std::stoul` with base 16: spaces, a sign and `0x` may come first, and it ends at the first character that is no digit.
/// There are files with such lines, and they work.
fn number(text: &[u8]) -> Option<u32> {
    let start = text.iter().position(|byte| !matches!(byte, b' ' | b'\t'..=b'\r'))?;
    let text = &text[start..];
    let (negative, text) = match text {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, text),
    };
    let text = match text {
        [b'0', b'x' | b'X', rest @ ..] if rest.first().is_some_and(u8::is_ascii_hexdigit) => rest,
        _ => text,
    };
    let end = text.iter().position(|byte| !byte.is_ascii_hexdigit()).unwrap_or(text.len());
    let value = u32::from_str_radix(std::str::from_utf8(&text[..end]).ok()?, 16).ok()?;
    Some(if negative { value.wrapping_neg() } else { value })
}

/// Memory of the title. Code is only translated anew if something changed.
struct Memory<'a> {
    space: &'a AddressSpace,
    code_changes: &'a mut Vec<(VAddr, u32)>,
}
impl Memory<'_> {
    fn read<T: Pod>(&self, address: u32) -> T {
        self.space.read(VAddr(address))
    }
    fn write<T: Pod + PartialEq>(&mut self, address: u32, value: T) {
        if self.read::<T>(address) != value {
            self.space.write(VAddr(address), value);
            self.code_changes.push((VAddr(address), size_of::<T>() as u32));
        }
    }
}

/// A line that is no code does nothing. `pad` has the buttons as HID shows them. `false`: ended by force.
pub fn run(lines: &[Line], space: &AddressSpace, pad: u32, code_changes: &mut Vec<(VAddr, u32)>) -> bool {
    let mut memory = Memory { space, code_changes };
    let (mut offset, mut reg) = (0u32, 0u32);
    // Ifs around the line that did not hold, or that are inside of one that did not.
    let mut skipping = 0u32;
    let (mut round, mut looping, mut loop_start) = (0u32, false, 0);

    let mut next = 0;
    for _ in 0..MAX_STEPS {
        let Some(&line) = lines.get(next) else { return true };
        let this = next;
        next += 1;
        let value = line.value;
        let at = line.address().wrapping_add(offset);
        let at_value = value.wrapping_add(offset);

        if skipping > 0 && !matches!(line.code, 0x3..=0xA | 0xDD | 0xD0 | 0xD2 | 0xE) {
            continue;
        }
        let holds = match line.code {
            // An if inside, so that its end is not taken for the end of the one outside.
            0x3..=0xA | 0xDD if skipping > 0 => false,
            0x3 => value > memory.read::<u32>(at),
            0x4 => value < memory.read::<u32>(at),
            0x5 => value == memory.read::<u32>(at),
            0x6 => value != memory.read::<u32>(at),
            0x7..=0xA => {
                let (value, there) = (value as u16, !(value >> 16) as u16 & memory.read::<u16>(at));
                match line.code {
                    0x7 => value > there,
                    0x8 => value < there,
                    0x9 => value == there,
                    _ => value != there,
                }
            }
            0xDD => pad & value == value,
            _ => true,
        };
        if !holds {
            skipping += 1;
        }

        match line.code {
            0x0 => memory.write(at, value),
            0x1 => memory.write(at, value as u16),
            0x2 => memory.write(at, value as u8),
            0xB => offset = memory.read(at),
            0xC => {
                looping = round < value;
                round = round.wrapping_add(1);
                loop_start = this;
            }
            0xD0 => skipping = skipping.saturating_sub(1),
            0xD1 | 0xD2 if looping => next = loop_start,
            0xD1 => round = 0,
            0xD2 => (offset, reg, round, skipping) = (0, 0, 0, 0),
            0xD3 => offset = value,
            0xD4 => reg = reg.wrapping_add(value),
            0xD5 => reg = value,
            0xD6 => {
                memory.write(at_value, reg);
                offset = offset.wrapping_add(4);
            }
            0xD7 => {
                memory.write(at_value, reg as u16);
                offset = offset.wrapping_add(2);
            }
            0xD8 => {
                memory.write(at_value, reg as u8);
                offset = offset.wrapping_add(1);
            }
            0xD9 => reg = memory.read(at_value),
            0xDA => reg = memory.read::<u16>(at_value).into(),
            0xDB => reg = memory.read::<u8>(at_value).into(),
            0xDC => offset = at_value,
            0xE => {
                let data = &lines[next..];
                next += value.div_ceil(8) as usize;
                if skipping == 0 && next <= lines.len() {
                    patch(&mut memory, at, data, value as usize);
                }
            }
            _ => {}
        }
    }
    next >= lines.len()
}

fn patch(memory: &mut Memory<'_>, at: u32, data: &[Line], len: usize) {
    let words = data.iter().flat_map(|line| [line.first, line.value]);
    let bytes: Vec<u8> = words.flat_map(u32::to_le_bytes).take(len).collect();
    let (words, rest) = bytes.as_chunks::<4>();
    for (address, word) in (0..).step_by(4).map(|offset| at.wrapping_add(offset)).zip(words) {
        memory.write(address, u32::from_le_bytes(*word));
    }
    for (address, byte) in (words.len() as u32 * 4..).map(|offset| at.wrapping_add(offset)).zip(rest) {
        memory.write(address, *byte);
    }
}
