// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-apt-ipc`: APT:A/S/U and NS:C/S commands, shared font, BCFNT.
//!
//! What a title gets if there is no font of the console: ASCII and the symbols of the buttons, drawn here. After the Zakuro
//! engine (`engine/core/src/services/shared_font.rs`), which draws Japanese as well, with a font of the host.

use super::HEADER;
use super::glyphs::GLYPHS;

/// Width and height of a glyph. On a sheet each has a line before it, where the SDK looks for it.
const CELL: usize = 24;
const STRIDE: usize = CELL + 1;
/// Width and height of a sheet.
const SHEET: usize = 256;
const COLUMNS: usize = SHEET / STRIDE;
const PER_SHEET: usize = COLUMNS * COLUMNS;
/// Four bits a pixel, only alpha, as in the font of the console.
const SHEET_SIZE: usize = SHEET * SHEET / 2;
const FORMAT_A4: u32 = 11;
/// The GPU takes addresses in steps of 8 bytes, the console aligns to this.
const SHEET_ALIGN: usize = 0x80;
/// How big a pixel of a glyph becomes.
const SCALE: usize = 3;
/// How far the pen moves on. Less than a cell, because the glyphs leave a column or two empty.
const ADVANCE: u8 = 21;
const BASELINE: u8 = (CELL - SCALE) as u8;

/// Pixels of a cell by row, each up to 15.
type Image = [[u8; CELL]; CELL];

/// What titles write in their text for the buttons, by the table "System Font" of 3dbrew. In order.
const SYMBOLS: [(u16, Symbol); 13] = [
    (0xE000, Symbol::Round(b'A')),
    (0xE001, Symbol::Round(b'B')),
    (0xE002, Symbol::Round(b'X')),
    (0xE003, Symbol::Round(b'Y')),
    (0xE004, Symbol::Shoulder(b'L')),
    (0xE005, Symbol::Shoulder(b'R')),
    (0xE006, Symbol::Pad(None)),
    // Of the Wii Remote.
    (0xE042, Symbol::Round(b'A')),
    (0xE073, Symbol::Home),
    (0xE079, Symbol::Pad(Some(Arm::Up))),
    (0xE07A, Symbol::Pad(Some(Arm::Down))),
    (0xE07B, Symbol::Pad(Some(Arm::Left))),
    (0xE07C, Symbol::Pad(Some(Arm::Right))),
];
#[derive(Clone, Copy)]
enum Symbol {
    /// A letter cut out of a disc.
    Round(u8),
    /// A letter cut out of a bar.
    Shoulder(u8),
    /// The arm that is pressed is drawn strong, the others light.
    Pad(Option<Arm>),
    Home,
}
#[derive(Clone, Copy, PartialEq)]
enum Arm {
    Up,
    Down,
    Left,
    Right,
}

/// The whole block, with the pointers for a block at address 0, from where [`relocate`](super::relocate) moves them.
pub fn build() -> Vec<u8> {
    /// Pointers go past the magic and the size of a section.
    const BODY: usize = 8;
    const FINF: usize = HEADER + 0x14;
    const TGLP: usize = FINF + 0x20;
    const SHEETS: usize = (TGLP + 0x20).next_multiple_of(SHEET_ALIGN);
    const COUNT: usize = GLYPHS.len() + SYMBOLS.len();
    const CWDH: usize = SHEETS + COUNT.div_ceil(PER_SHEET) * SHEET_SIZE;
    const ASCII: usize = CWDH + (0x10 + 3 * COUNT).next_multiple_of(4);
    const REST: usize = ASCII + 0x18;
    const END: usize = REST + (0x16 + 4 * SYMBOLS.len()).next_multiple_of(4);

    let mut out = vec![0; END];
    let mut put = |at: usize, magic: &[u8], words: &[u32]| {
        out[at..][..magic.len()].copy_from_slice(magic);
        out[at + magic.len()..][..4 * words.len()].copy_from_slice(bytemuck::cast_slice(words));
    };
    let halves = |low: usize, high: usize| (low | high << 16) as u32;
    let bytes = |bytes: [u8; 4]| u32::from_le_bytes(bytes);
    let cell = CELL as u8;

    put(0, &[], &[super::LOADED, 1, (END - HEADER) as u32]);
    // Byte order and size of the header, version, size of the font, sections.
    put(HEADER, b"CFNU", &[halves(0xFEFF, FINF - HEADER), 0x0300_0000, (END - HEADER) as u32, 5]);
    // A font of sheets, the height of a line, and what stands for characters that it does not have.
    let kind = bytes([1, cell + 1, b'?' - b' ', 0]);
    let widths = bytes([0, cell, ADVANCE, 1]); // The last one is for UTF-16.
    let pointers = [TGLP, CWDH, ASCII].map(|section| (section + BODY) as u32);
    let finf = [(TGLP - FINF) as u32, kind, widths, pointers[0], pointers[1], pointers[2]];
    put(FINF, b"FINF", &finf);
    put(FINF + 0x1C, &[cell, cell, BASELINE], &[]);
    put(
        TGLP,
        b"TGLP",
        &[
            (CWDH - TGLP) as u32,
            bytes([cell, cell, BASELINE, cell]),
            SHEET_SIZE as u32,
            halves(COUNT.div_ceil(PER_SHEET), 0) | FORMAT_A4 << 16,
            halves(COLUMNS, COLUMNS),
            halves(SHEET, SHEET),
            SHEETS as u32,
        ],
    );
    put(CWDH, b"CWDH", &[(ASCII - CWDH) as u32, halves(0, COUNT - 1), 0]);
    // The characters from the first to the last, how to find the glyph, the next section. Here the glyphs are in the same
    // order.
    let next = (REST + BODY) as u32;
    put(ASCII, b"CMAP", &[(REST - ASCII) as u32, halves(0x20, 0x20 + GLYPHS.len() - 1), 0, next, 0]);
    // And here comes a list.
    let last = SYMBOLS[SYMBOLS.len() - 1].0;
    put(REST, b"CMAP", &[(END - REST) as u32, halves(SYMBOLS[0].0.into(), last.into()), 2, 0]);
    put(REST + 0x14, &[SYMBOLS.len() as u8, 0], &[]);
    for (index, (code, _)) in SYMBOLS.iter().enumerate() {
        put(REST + 0x16 + 4 * index, &halves(usize::from(*code), GLYPHS.len() + index).to_le_bytes(), &[]);
    }

    let ascii = GLYPHS.iter().map(|rows| (enlarge(rows), cell));
    let symbols = SYMBOLS.iter().map(|(_, symbol)| (symbol.draw(), Symbol::WIDTH));
    for (index, (image, width)) in ascii.chain(symbols).enumerate() {
        // Space before it, its width, and how far the pen moves on.
        out[CWDH + 0x10 + 3 * index..][..3].copy_from_slice(&[0, width, ADVANCE]);
        let sheet = &mut out[SHEETS + index / PER_SHEET * SHEET_SIZE..][..SHEET_SIZE];
        for (y, row) in image.iter().enumerate() {
            for (x, alpha) in row.iter().enumerate() {
                let (at, shift) = place(index % PER_SHEET, x, y);
                sheet[at] |= alpha << shift;
            }
        }
    }
    out
}

/// The byte of a pixel of a cell in its sheet, and the lowest of its bits. A sheet is laid out like every texture of the GPU:
/// tiles of 8x8, with the pixels of a tile in Z order.
fn place(cell: usize, x: usize, y: usize) -> (usize, usize) {
    let (x, y) = (cell % COLUMNS * STRIDE + 1 + x, cell / COLUMNS * STRIDE + 1 + y);
    let inside = (0..3).fold(0, |inside, bit| inside | (x >> bit & 1) << (2 * bit) | (y >> bit & 1) << (2 * bit + 1));
    let texel = (y / 8 * (SHEET / 8) + x / 8) * 64 + inside;
    (texel / 2, texel % 2 * 4)
}

fn is_lit(rows: &[u8; 8], column: usize, row: usize) -> bool {
    rows[row] >> (7 - column) & 1 != 0
}
fn enlarge(rows: &[u8; 8]) -> Image {
    std::array::from_fn(|y| std::array::from_fn(|x| if is_lit(rows, x / SCALE, y / SCALE) { 15 } else { 0 }))
}

impl Symbol {
    /// The square that a symbol is drawn in, in pixels of the cell: from the top of a capital to the baseline.
    const LEFT: f32 = 1.5;
    const TOP: f32 = 2.0;
    const SIZE: f32 = 19.0;
    const WIDTH: u8 = 21;

    fn draw(self) -> Image {
        /// A pixel is split so often in each direction, for smooth edges.
        const SAMPLES: usize = 4;
        let sample = |pixel: usize, sample: usize| pixel as f32 + (sample as f32 + 0.5) / SAMPLES as f32;
        let middle = Self::SIZE / 2.0;
        let pixel = |x, y| {
            let points = (0..SAMPLES * SAMPLES).map(|at| {
                let (x, y) = (sample(x, at % SAMPLES), sample(y, at / SAMPLES));
                self.covers((x - Self::LEFT - middle) / Self::SIZE, (y - Self::TOP - middle) / Self::SIZE)
            });
            (points.sum::<f32>() / (SAMPLES * SAMPLES) as f32 * 15.0).round() as u8
        };
        std::array::from_fn(|y| std::array::from_fn(|x| pixel(x, y)))
    }
    /// How strong it is at a point, from 0 to 1. The square goes from -0.5 to 0.5.
    fn covers(self, x: f32, y: f32) -> f32 {
        let is_in = match self {
            Self::Round(letter) => x * x + y * y <= 0.25 && !letter_covers(letter, x, y),
            Self::Shoulder(letter) => in_rounded_box(x, y, 0.5, 0.36, 0.18) && !letter_covers(letter, x, y),
            Self::Pad(pressed) => {
                let arm = match y.abs() <= x.abs() {
                    true if x < 0.0 => Arm::Left,
                    true => Arm::Right,
                    false if y < 0.0 => Arm::Up,
                    false => Arm::Down,
                };
                let is_in = in_rounded_box(x, y, 0.5, 0.17, 0.05) || in_rounded_box(x, y, 0.17, 0.5, 0.05);
                if is_in && pressed.is_some_and(|pressed| pressed != arm) {
                    return 0.35;
                }
                is_in
            }
            Self::Home => {
                let roof = (-0.46..=-0.04).contains(&y) && x.abs() <= (y + 0.46) * 1.15;
                let body = (-0.04..=0.42).contains(&y) && x.abs() <= 0.33;
                let door = y >= 0.16 && x.abs() <= 0.08;
                (roof || body) && !door
            }
        };
        if is_in { 1.0 } else { 0.0 }
    }
}
/// `w` and `h` are half of the width and height, `r` is the radius of the corners.
fn in_rounded_box(x: f32, y: f32, w: f32, h: f32, r: f32) -> bool {
    let (dx, dy) = ((x.abs() - (w - r)).max(0.0), (y.abs() - (h - r)).max(0.0));
    x.abs() <= w && y.abs() <= h && dx * dx + dy * dy <= r * r
}
/// The letter is in the middle of the symbol.
fn letter_covers(letter: u8, x: f32, y: f32) -> bool {
    /// Of one of its pixels, in the unit of the square.
    const PIXEL: f32 = 1.6 / Symbol::SIZE;
    let rows = &GLYPHS[usize::from(letter - b' ')];
    // The middle of what is not empty.
    let middle = |is_used: &dyn Fn(usize) -> bool| {
        let first = (0..8).find(|at| is_used(at.to_owned())).unwrap_or(0);
        let last = (0..8).rfind(|at| is_used(at.to_owned())).unwrap_or(7);
        (first + last + 1) as f32 / 2.0
    };
    let column = x / PIXEL + middle(&|column| (0..8).any(|row| is_lit(rows, column, row)));
    let row = y / PIXEL + middle(&|row| rows[row] != 0);
    (0.0..8.0).contains(&column) && (0.0..8.0).contains(&row) && is_lit(rows, column as usize, row as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINF: usize = HEADER + 0x14;

    fn word(font: &[u8], at: usize) -> usize {
        u32::from_le_bytes(*font[at..].first_chunk().unwrap()) as usize
    }
    fn half(font: &[u8], at: usize) -> usize {
        word(font, at) & 0xFFFF
    }
    /// Where the section that a pointer in FINF is for starts.
    #[track_caller]
    fn section(font: &[u8], pointer: usize, base: usize, magic: &[u8; 4]) -> usize {
        let at = word(font, FINF + pointer) - base - 8;
        assert_eq!(font[at..][..4], *magic);
        at
    }
    /// The way the SDK finds a glyph.
    fn glyph(font: &[u8], base: usize, code: usize) -> Option<usize> {
        let mut at = section(font, 0x18, base, b"CMAP");
        loop {
            if (half(font, at + 8)..=half(font, at + 10)).contains(&code) {
                let found = match half(font, at + 12) {
                    0 => Some(half(font, at + 0x14) + code - half(font, at + 8)),
                    2 => (0..half(font, at + 0x14))
                        .map(|index| at + 0x16 + 4 * index)
                        .find(|pair| half(font, *pair) == code)
                        .map(|pair| half(font, pair + 2)),
                    method => panic!("{method}"),
                };
                if found.is_some() {
                    return found;
                }
            }
            match word(font, at + 0x10) {
                0 => return None,
                next => at = next - base - 8,
            }
        }
    }
    fn image(font: &[u8], base: usize, glyph: usize) -> Image {
        let tglp = section(font, 0x10, base, b"TGLP");
        let sheet = word(font, tglp + 0x1C) - base + glyph / PER_SHEET * word(font, tglp + 0xC);
        let pixel = |x, y| {
            let (at, shift) = place(glyph % PER_SHEET, x, y);
            font[sheet + at] >> shift & 0xF
        };
        std::array::from_fn(|y| std::array::from_fn(|x| pixel(x, y)))
    }

    #[test]
    fn a_title_finds_every_character_after_the_block_was_moved() {
        const BASE: usize = 0x1423_0000;
        let mut font = build();
        super::super::relocate(&mut font, BASE as u32).unwrap();
        assert_eq!((word(&font, 0), word(&font, 4), word(&font, 8)), (2, 1, font.len() - HEADER));
        assert_eq!((&font[HEADER..][..4], word(&font, HEADER + 0xC)), (&b"CFNU"[..], font.len() - HEADER));

        for (index, rows) in GLYPHS.iter().enumerate() {
            assert_eq!(glyph(&font, BASE, 0x20 + index), Some(index));
            assert!(image(&font, BASE, index) == enlarge(rows), "{index}");
        }
        for missing in [0x1F, 0x7F, 0x3042, 0xDFFF, 0xE007, 0xE07D, 0xFFFF] {
            assert_eq!(glyph(&font, BASE, missing), None, "{missing:X}");
        }
        assert_eq!(half(&font, FINF + 0xA), glyph(&font, BASE, b'?'.into()).unwrap());

        let cwdh = section(&font, 0x14, BASE, b"CWDH");
        assert_eq!(half(&font, cwdh + 0xA) + 1, GLYPHS.len() + SYMBOLS.len());
        assert_eq!(font[cwdh + 0x10..][..3], [0, 24, 21]);
    }

    #[test]
    fn the_sheets_are_aligned_and_end_before_the_widths() {
        let font = build();
        let tglp = section(&font, 0x10, 0, b"TGLP");
        let (sheets, size) = (word(&font, tglp + 0x1C), word(&font, tglp + 0xC));
        assert_eq!((sheets % SHEET_ALIGN, size % SHEET_ALIGN), (0, 0));
        assert_eq!(sheets + half(&font, tglp + 0x10) * size, section(&font, 0x14, 0, b"CWDH"));
        assert!(half(&font, tglp + 0x10) * PER_SHEET >= GLYPHS.len() + SYMBOLS.len());
        assert!(font.len() <= crate::apt::FONT_SIZE as usize);
        // Each section ends where the next one starts, and the last one where the block does.
        let end = (0..word(&font, HEADER + 0x10)).fold(FINF, |at, _| at + word(&font, at + 4));
        assert_eq!(end, font.len());
    }

    #[test]
    fn the_buttons_look_different() {
        let font = build();
        let images = SYMBOLS.map(|(code, _)| image(&font, 0, glyph(&font, 0, code.into()).unwrap()));
        for (index, drawn) in images.iter().enumerate() {
            assert!(drawn.as_flattened().iter().filter(|alpha| **alpha != 0).count() > 60, "{index}");
            // It fits into the width that it says it has.
            assert!(drawn.iter().all(|row| row[Symbol::WIDTH.into()..].iter().all(|alpha| *alpha == 0)), "{index}");
            for (other, seen) in images[..index].iter().enumerate() {
                assert_eq!(seen == drawn, (other, index) == (0, 7), "{other} and {index}");
            }
        }
    }
}
