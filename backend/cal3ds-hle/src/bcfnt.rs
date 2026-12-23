// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/apt/apt.cpp and bcfnt/bcfnt.cpp. Copyright Citra / Azahar Emulator Project
// contributors.
//! Unit `svc-a-apt-ipc`: APT:A/S/U and NS:C/S commands, shared font, BCFNT.
//!
//! The shared font: unpacks it into the layout of the shared memory and moves its pointers to where the guest maps it.
//! What is damaged gives `None`; the C++ reads and writes outside of its buffers then.

/// Before the font in the shared memory: status, region, size.
const HEADER: usize = 0x80;
/// The status.
const LOADED: u32 = 2;

/// From a file of the NAND, `*.bcfnt.lz`. `region` is 1 for the font of Japan, Europe and America, then China, Korea and
/// Taiwan.
pub fn unpack(file: &[u8], region: u32) -> Option<Vec<u8>> {
    let font = unpack_lz11(file)?;
    let mut out = Vec::with_capacity(HEADER + font.len());
    [LOADED, region, font.len() as u32].iter().for_each(|word| out.extend_from_slice(&word.to_le_bytes()));
    out.resize(HEADER, 0);
    out.extend_from_slice(&font);
    // "CFNU" in place of "CFNT".
    *out.get_mut(HEADER + 3)? = b'U';
    Some(out)
}

fn unpack_lz11(file: &[u8]) -> Option<Vec<u8>> {
    let (head, data) = file.split_first_chunk::<4>()?;
    let head = u32::from_le_bytes(*head);
    if head & 0xFF != 0x11 {
        return None;
    }
    let size = (head >> 8) as usize;
    let mut out = Vec::with_capacity(size);
    let mut data = data.iter().map(|byte| usize::from(*byte));
    while out.len() < size {
        let flags = data.next()?;
        for bit in (0..8).rev() {
            if out.len() >= size {
                break;
            }
            let first = data.next()?;
            if flags >> bit & 1 == 0 {
                out.push(first as u8);
                continue;
            }
            // The upper half of the first byte is the length, or says how many more bytes of length there are.
            let (length, high) = match first >> 4 {
                0 => {
                    let second = data.next()?;
                    ((first & 0xF) << 4 | second >> 4, second & 0xF)
                }
                1 => {
                    let (second, third) = (data.next()?, data.next()?);
                    ((first & 0xF) << 12 | second << 4 | third >> 4, third & 0xF)
                }
                length => (length, first & 0xF),
            };
            let length = length + [0x11, 0x111, 1][(first >> 4).min(2)];
            let back = (high << 8 | data.next()?) + 1;
            for _ in 0..length {
                out.push(*out.get(out.len().checked_sub(back)?)?);
            }
        }
    }
    Some(out)
}

/// `font` is the whole shared memory. The address that its pointers are for now follows from where they point to.
pub fn relocate(font: &mut [u8], to: u32) -> Option<()> {
    // Of the pointers in FINF, and how far behind the start of a section they point.
    const TGLP: usize = 0x10;
    const CMAP: usize = 0x18;
    const SECTION_HEADER: u32 = 8;
    let word = |font: &[u8], at: usize| Some(u32::from_le_bytes(*font.get(at..)?.first_chunk()?));
    let header_size = word(font, HEADER + 4)? >> 16;
    let count = word(font, HEADER + 0x10)?;

    let mut sections = Vec::new();
    let mut at = HEADER + header_size as usize;
    for _ in 0..count {
        let magic: [u8; 4] = *font.get(at..)?.first_chunk()?;
        sections.push((magic, at));
        // A size of 0 would never end, for a count that is damaged as well.
        at += Some(word(font, at + 4)? as usize).filter(|size| *size >= SECTION_HEADER as usize)?;
    }
    let first = |magic: &[u8; 4]| sections.iter().find(|section| section.0 == *magic).map(|section| section.1);
    let base = word(font, first(b"FINF")? + CMAP)?.wrapping_sub(SECTION_HEADER).wrapping_sub(first(b"CMAP")? as u32);
    let offset = to.wrapping_sub(base);

    for (magic, at) in sections {
        // The last of a chain points nowhere.
        let (pointers, may_be_none) = match &magic {
            b"FINF" => (TGLP..=CMAP, false),
            b"CMAP" => (0x10..=0x10, true),
            b"CWDH" => (0xC..=0xC, true),
            b"TGLP" => (0x1C..=0x1C, false),
            _ => continue,
        };
        for pointer in pointers.step_by(4) {
            let value = word(font, at + pointer)?;
            if value != 0 || !may_be_none {
                font[at + pointer..][..4].copy_from_slice(&value.wrapping_add(offset).to_le_bytes());
            }
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpacks_all_kinds_of_copies() {
        // Three bytes, then 0x12 of them again, with one byte of length; then 0x111 from one byte before; then 3.
        let mut file = vec![0x11, 0, 0, 0, 0b0001_1100, b'a', b'b', b'c', 0x00, 0x10, 2, 0x10, 0x00, 0x00, 0, 0x20, 1];
        let size = 3 + 0x12 + 0x111 + 3;
        file[1..3].copy_from_slice(&(size as u16).to_le_bytes());
        let out = unpack_lz11(&file).unwrap();
        assert_eq!(out.len(), size);
        assert_eq!(out[..21], b"abc".repeat(7)[..]);
        assert!(out[21..].iter().all(|byte| *byte == b'c'));
        assert_eq!(unpack_lz11(&file[..file.len() - 1]), None);
        assert_eq!(unpack_lz11(&[0x10, 1, 0, 0, 0, 0]), None);
        // Before the start.
        assert_eq!(unpack_lz11(&[0x11, 9, 0, 0, 0x80, 0x20, 0]), None);
    }

    /// The way the SDK finds a glyph.
    fn glyph(font: &[u8], base: u32, code: u32) -> Option<u32> {
        let word = |at: u32| u32::from_le_bytes(*font[at as usize..].first_chunk().unwrap());
        let half = |at: u32| word(at) & 0xFFFF;
        let mut next = word(HEADER as u32 + 0x14 + 0x18);
        while next != 0 {
            let at = next - base - 8;
            assert_eq!(font[at as usize..][..4], *b"CMAP");
            let (first, last, method) = (half(at + 8), half(at + 10), half(at + 12));
            if (first..=last).contains(&code) {
                let found = match method {
                    0 => Some(half(at + 0x14) + code - first),
                    1 => Some(half(at + 0x14 + 2 * (code - first))),
                    _ => (0..half(at + 0x14))
                        .map(|i| at + 0x16 + 4 * i)
                        .find(|at| half(*at) == code)
                        .map(|at| half(at + 2)),
                };
                if found.is_some_and(|glyph| glyph != 0xFFFF) {
                    return found;
                }
            }
            next = word(at + 0x10);
        }
        None
    }

    #[test]
    fn the_replacement_has_the_letters_of_the_console() {
        const BASE: u32 = 0x1423_0000;
        let romfs = cal3ds_fs::ncch_archive::SHARED_FONT;
        let packed = cal3ds_fs::romfs_file::find(romfs, &["cbf_std.bcfnt.lz"]).unwrap();
        let mut font = unpack(packed, 1).unwrap();
        assert!(font.len() <= crate::apt::FONT_SIZE as usize);
        relocate(&mut font, BASE).unwrap();
        // Letters, accents, Greek, Cyrillic, kana, kanji, and the buttons A and L and the directional pad. "~ёん企￥" are not in
        // that of the C++.
        let codes = "Az09?~éñßΩЖёあんアー漢字円企￥\u{E000}\u{E004}\u{E006}".chars().map(u32::from);
        let mut glyphs: Vec<u32> =
            codes.map(|code| glyph(&font, BASE, code).unwrap_or_else(|| panic!("{code:X}"))).collect();
        glyphs.sort();
        glyphs.dedup();
        assert_eq!(glyphs.len(), 24);
        assert_eq!(glyph(&font, BASE, 0xAC00), None);
    }

    #[test]
    fn pointers_follow_the_font() {
        fn section(font: &mut Vec<u8>, magic: &[u8; 4], words: &[u32]) -> u32 {
            let at = font.len() as u32;
            font.extend_from_slice(magic);
            font.extend_from_slice(&(8 + 4 * words.len() as u32).to_le_bytes());
            words.iter().for_each(|word| font.extend_from_slice(&word.to_le_bytes()));
            at
        }
        const BASE: u32 = 0x1800_0000;
        let build = |base: u32| {
            let mut font = vec![0; HEADER];
            font.extend_from_slice(b"CFNU");
            [20 << 16 | 0xFEFF, 0, 0, 5].iter().for_each(|word: &u32| font.extend_from_slice(&word.to_le_bytes()));
            // Where the sections come to be.
            let (tglp, cwdh, cmap) = (HEADER as u32 + 20 + 32, HEADER as u32 + 20 + 64, HEADER as u32 + 20 + 80);
            section(&mut font, b"FINF", &[0, 0, base + tglp + 8, base + cwdh + 8, base + cmap + 8, 0]);
            assert_eq!(section(&mut font, b"TGLP", &[1, 2, 3, 4, 5, base + 0x2000]), tglp);
            assert_eq!(section(&mut font, b"CWDH", &[7, 0]), cwdh);
            assert_eq!(section(&mut font, b"CMAP", &[7, 0, base + cmap + 20 + 8]), cmap);
            section(&mut font, b"CMAP", &[7, 0, 0]);
            font
        };
        let mut font = build(0);
        assert!(relocate(&mut font, BASE).is_some());
        assert!(font == build(BASE));
        assert!(relocate(&mut font, BASE + 0x1000).is_some());
        assert!(font == build(BASE + 0x1000));
        assert!(relocate(&mut font[..HEADER + 40].to_vec(), 0).is_none());
        assert!(relocate(&mut [0; 0x200], 0).is_none());
    }
}
