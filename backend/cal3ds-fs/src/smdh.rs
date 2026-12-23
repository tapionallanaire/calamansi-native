// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/loader/smdh.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-ncch-container`: NCSD, NCCH and ExeFS container, code patches and external mods, SMDH, NCCH and SelfNCCH archives.
//!
//! Title, publisher, icon and region lock of a program. <https://www.3dbrew.org/wiki/SMDH>

use cal3ds_common::math::utf16_to_string;

const TITLES: usize = 0x08;
/// Short title, long title and publisher.
const TITLE_SIZE: usize = 0x200;
const REGION_LOCKOUT: usize = 0x2018;
const FLAGS: usize = 0x2028;
const SMALL_ICON: usize = 0x2040;
const LARGE_ICON: usize = 0x24C0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Smdh {
    raw: Vec<u8>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Region {
    Japan = 0,
    NorthAmerica = 1,
    Europe = 2,
    Australia = 3,
    China = 4,
    Korea = 5,
    Taiwan = 6,
}
impl Smdh {
    pub const SIZE: usize = 0x36C0;
    /// `None` if the data is too short or has another magic number. What comes behind an SMDH is left out.
    pub fn new(data: &[u8]) -> Option<Self> {
        let raw = data.get(..Self::SIZE)?;
        raw.starts_with(b"SMDH").then(|| Self { raw: raw.to_vec() })
    }
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }
    /// 24x24 or, if `large`, 48x48 pixels in RGB565, row by row.
    pub fn icon(&self, large: bool) -> Vec<u16> {
        let (size, start) = if large { (48, LARGE_ICON) } else { (24, SMALL_ICON) };
        let pixel = |x: usize, y: usize| {
            // Tiles of 8x8, in which the bits of x and y alternate.
            let in_tile = (0..3).fold(0, |at, bit| at | (x >> bit & 1) << (2 * bit) | (y >> bit & 1) << (2 * bit + 1));
            let at = start + ((y & !7) * size + (x & !7) * 8 + in_tile) * 2;
            u16::from_le_bytes([self.raw[at], self.raw[at + 1]])
        };
        (0..size * size).map(|i| pixel(i % size, i / size)).collect()
    }
    /// Languages: Japanese, English, French, German, Italian, Spanish, simplified Chinese, Korean, Dutch, Portuguese,
    /// Russian, traditional Chinese. There is room for 16.
    pub fn short_title(&self, language: u8) -> String {
        self.text(language, 0, 0x80)
    }
    pub fn long_title(&self, language: u8) -> String {
        self.text(language, 0x80, 0x100)
    }
    pub fn publisher(&self, language: u8) -> String {
        self.text(language, 0x180, 0x80)
    }
    fn text(&self, language: u8, offset: usize, len: usize) -> String {
        if language >= 16 {
            return String::new();
        }
        let start = TITLES + usize::from(language) * TITLE_SIZE + offset;
        let units = self.raw[start..start + len].as_chunks().0.iter().map(|&unit| u16::from_le_bytes(unit));
        utf16_to_string(&units.take_while(|&unit| unit != 0).collect::<Vec<_>>())
    }
    pub fn regions(&self) -> Vec<Region> {
        use Region::*;
        let lockout = self.word(REGION_LOCKOUT);
        let all = [Japan, NorthAmerica, Europe, Australia, China, Korea, Taiwan];
        all.into_iter().filter(|&region| lockout & 1 << region as u32 != 0).collect()
    }
    /// From bit 0: visible, autoboot, allows 3D, needs the EULA, autosave, extended banner, rating needed, uses save
    /// data, usage is recorded. Then 10: no save backups, 12: New 3DS only, 14: parental control.
    pub fn flags(&self) -> u32 {
        self.word(FLAGS)
    }
    pub fn is_new_3ds_exclusive(&self) -> bool {
        self.flags() & 1 << 12 != 0
    }
    fn word(&self, at: usize) -> u32 {
        u32::from_le_bytes(*self.raw[at..].first_chunk().unwrap())
    }
}

/// For the setting `apply_region_free_patch`: lets the title run in every region. Only looks at the size, as the C++.
pub(crate) fn make_region_free(icon: &mut [u8]) {
    if icon.len() >= Smdh::SIZE {
        icon[REGION_LOCKOUT..REGION_LOCKOUT + 4].copy_from_slice(&0x7FFF_FFFFu32.to_le_bytes());
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// With texts, regions, flags, and icons whose pixels are numbered in the order of the file.
    pub(crate) fn sample() -> Vec<u8> {
        let mut data = vec![0; Smdh::SIZE];
        data[..4].copy_from_slice(b"SMDH");
        let mut text = |at: usize, text: &str| {
            text.encode_utf16().enumerate().for_each(|(i, unit)| {
                data[at + i * 2..][..2].copy_from_slice(&unit.to_le_bytes());
            });
        };
        text(0x208, "Short é");
        text(0x288, "A longer title");
        text(0x388, "Publisher");
        // As long as the field, so without a NUL. The next field starts behind it.
        text(0x08, &"日".repeat(0x40));
        text(0x88, "x");
        data[0x2018] = 0b100_0010;
        data[0x2028..0x202C].copy_from_slice(&0x1001u32.to_le_bytes());
        for (start, pixels) in [(0x2040, 24 * 24), (0x24C0, 48 * 48u16)] {
            for i in 0..pixels {
                data[start + usize::from(i) * 2..][..2].copy_from_slice(&i.to_le_bytes());
            }
        }
        data
    }

    #[test]
    fn fields() {
        let mut data = sample();
        assert_eq!(Smdh::new(&data[1..]), None);
        assert_eq!(Smdh::new(&data[..Smdh::SIZE - 1]), None);
        data.push(1);
        let smdh = Smdh::new(&data).unwrap();
        assert_eq!(smdh.raw(), &data[..Smdh::SIZE]);
        assert_eq!(smdh.short_title(1), "Short é");
        assert_eq!(smdh.long_title(1), "A longer title");
        assert_eq!(smdh.publisher(1), "Publisher");
        assert_eq!(smdh.short_title(0), "日".repeat(0x40));
        assert_eq!((smdh.short_title(15), smdh.short_title(16)), (String::new(), String::new()));
        assert_eq!(smdh.regions(), [Region::NorthAmerica, Region::Taiwan]);
        assert_eq!(smdh.flags(), 0x1001);
        assert!(smdh.is_new_3ds_exclusive());

        make_region_free(&mut data);
        assert_eq!(Smdh::new(&data).unwrap().regions().len(), 7);
        make_region_free(&mut data[..Smdh::SIZE - 1]);
    }

    #[test]
    fn icons() {
        let smdh = Smdh::new(&sample()).unwrap();
        // The table in the comment of `GetMortonOffset`, from the bottom up.
        const TILE: [[u16; 8]; 8] = [
            [0, 1, 4, 5, 16, 17, 20, 21],
            [2, 3, 6, 7, 18, 19, 22, 23],
            [8, 9, 12, 13, 24, 25, 28, 29],
            [10, 11, 14, 15, 26, 27, 30, 31],
            [32, 33, 36, 37, 48, 49, 52, 53],
            [34, 35, 38, 39, 50, 51, 54, 55],
            [40, 41, 44, 45, 56, 57, 60, 61],
            [42, 43, 46, 47, 58, 59, 62, 63],
        ];
        for (large, size) in [(false, 24), (true, 48)] {
            let icon = smdh.icon(large);
            assert_eq!(icon.len(), size * size);
            for (i, pixel) in icon.into_iter().enumerate() {
                let (x, y) = (i % size, i / size);
                let tile = (y / 8 * (size / 8) + x / 8) as u16;
                assert_eq!(pixel, tile * 64 + TILE[y % 8][x % 8], "{x} {y}");
            }
        }
    }
}
