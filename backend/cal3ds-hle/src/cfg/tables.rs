// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/cfg (cfg_defaults.cpp, tables of cfg.cpp). Copyright Citra / Azahar Emulator
// Project contributors.
//! Unit `svc-a-cfg`: CFG system configuration.
//!
//! Countries, and what the blocks of a new configuration hold.

/// Who may use a block, as bits.
pub mod access {
    /// `cfg:u`, which every program has.
    pub const USER_READ: u16 = 1 << 1;
    /// `cfg:s` and `cfg:i`.
    pub const SYSTEM_WRITE: u16 = 1 << 2;
    pub const SYSTEM_READ: u16 = 1 << 3;
    pub const SYSTEM: u16 = SYSTEM_READ | SYSTEM_WRITE;
    pub const GLOBAL: u16 = USER_READ | SYSTEM;
}

/// Ids of the blocks that the emulator uses itself. <https://www.3dbrew.org/wiki/Config_Savegame>
pub mod block {
    pub const SOUND_OUTPUT: u32 = 0x0007_0001;
    pub const CONSOLE_ID_1: u32 = 0x0009_0000;
    pub const CONSOLE_ID_2: u32 = 0x0009_0001;
    /// The random number in the console id.
    pub const CONSOLE_ID_3: u32 = 0x0009_0002;
    pub const USERNAME: u32 = 0x000A_0000;
    pub const BIRTHDAY: u32 = 0x000A_0001;
    pub const LANGUAGE: u32 = 0x000A_0002;
    pub const COUNTRY: u32 = 0x000B_0000;
    pub const EULA_VERSION: u32 = 0x000D_0000;
    pub const CONSOLE_MODEL: u32 = 0x000F_0004;
    pub const SETUP_REQUIRED: u32 = 0x0011_0000;
}

/// `model` of [`block::CONSOLE_MODEL`].
pub mod model {
    pub const N3DS: u8 = 0;
    pub const N3DS_XL: u8 = 1;
    pub const NEW_3DS: u8 = 2;
    pub const N2DS: u8 = 3;
    pub const NEW_3DS_XL: u8 = 4;
    pub const NEW_2DS_XL: u8 = 5;
}

pub const LANGUAGE_JAPANESE: u8 = 0;
pub const LANGUAGE_ENGLISH: u8 = 1;
pub const LANGUAGE_FRENCH: u8 = 2;
pub const LANGUAGE_GERMAN: u8 = 3;
pub const LANGUAGE_ITALIAN: u8 = 4;
pub const LANGUAGE_SPANISH: u8 = 5;
/// Simplified.
pub const LANGUAGE_CHINESE: u8 = 6;
pub const LANGUAGE_KOREAN: u8 = 7;
pub const LANGUAGE_DUTCH: u8 = 8;
pub const LANGUAGE_PORTUGUESE: u8 = 9;
pub const LANGUAGE_RUSSIAN: u8 = 10;
/// Traditional.
pub const LANGUAGE_TAIWANESE: u8 = 11;

/// Major and minor version. Above every agreement there is, so that nobody is asked to accept one.
pub const DEFAULT_EULA_VERSION: (u8, u8) = (0x7F, 0x7F);

const NO: [u8; 2] = [0; 2];
/// By country id. Zeroes where there is no country.
#[rustfmt::skip]
pub static COUNTRY_CODES: [[u8; 2]; 187] = [
    NO, *b"JP", NO, NO, NO, NO, NO, NO, // 0: Japan
    *b"AI", *b"AG", *b"AR", *b"AW", *b"BS", *b"BB", *b"BZ", *b"BO", // 8: America
    *b"BR", *b"VG", *b"CA", *b"KY", *b"CL", *b"CO", *b"CR", *b"DM", // 16
    *b"DO", *b"EC", *b"SV", *b"GF", *b"GD", *b"GP", *b"GT", *b"GY", // 24
    *b"HT", *b"HN", *b"JM", *b"MQ", *b"MX", *b"MS", *b"AN", *b"NI", // 32
    *b"PA", *b"PY", *b"PE", *b"KN", *b"LC", *b"VC", *b"SR", *b"TT", // 40
    *b"TC", *b"US", *b"UY", *b"VI", *b"VE", NO, NO, NO, // 48
    NO, NO, NO, NO, NO, NO, NO, NO, // 56
    *b"AL", *b"AU", *b"AT", *b"BE", *b"BA", *b"BW", *b"BG", *b"HR", // 64: Europe and Africa
    *b"CY", *b"CZ", *b"DK", *b"EE", *b"FI", *b"FR", *b"DE", *b"GR", // 72
    *b"HU", *b"IS", *b"IE", *b"IT", *b"LV", *b"LS", *b"LI", *b"LT", // 80
    *b"LU", *b"MK", *b"MT", *b"ME", *b"MZ", *b"NA", *b"NL", *b"NZ", // 88
    *b"NO", *b"PL", *b"PT", *b"RO", *b"RU", *b"RS", *b"SK", *b"SI", // 96
    *b"ZA", *b"ES", *b"SZ", *b"SE", *b"CH", *b"TR", *b"GB", *b"ZM", // 104
    *b"ZW", *b"AZ", *b"MR", *b"ML", *b"NE", *b"TD", *b"SD", *b"ER", // 112
    *b"DJ", *b"SO", *b"AD", *b"GI", *b"GG", *b"IM", *b"JE", *b"MC", // 120
    *b"TW", NO, NO, NO, NO, NO, NO, NO, // 128: Taiwan
    *b"KR", NO, NO, NO, NO, NO, NO, NO, // 136: Korea
    *b"HK", *b"MO", NO, NO, NO, NO, NO, NO, // 144: Hong Kong and Macao
    *b"ID", *b"SG", *b"TH", *b"PH", *b"MY", NO, NO, NO, // 152: Southeast Asia
    *b"CN", NO, NO, NO, NO, NO, NO, NO, // 160: China
    *b"AE", *b"IN", *b"EG", *b"OM", *b"QA", *b"KW", *b"SA", *b"SY", // 168: Middle East
    *b"BH", *b"JO", NO, NO, NO, NO, NO, NO, // 176
    *b"SM", *b"VA", *b"BM", // 184: European microstates
];

/// The state that goes with a country if nobody chose one, by country id. Based on PKHeX's lists of subregions at
/// <https://github.com/kwsch/PKHeX/tree/master/PKHeX.Core/Resources/text/locale3DS/subregions>.
#[rustfmt::skip]
pub static DEFAULT_STATES: [u8; 187] = [
    0, 2, 0, 0, 0, 0, 0, 0, // 0: Japan
    1, 2, 2, 1, 1, 1, 2, 2, // 8: America
    2, 1, 2, 1, 2, 2, 2, 1, // 16
    2, 2, 2, 1, 1, 1, 2, 2, // 24
    2, 2, 2, 1, 2, 1, 1, 2, // 32
    2, 2, 2, 2, 1, 1, 2, 2, // 40
    1, 2, 2, 1, 2, 0, 0, 0, // 48
    0, 0, 0, 0, 0, 0, 0, 0, // 56
    2, 2, 2, 2, 2, 1, 2, 6, // 64: Europe and Africa
    1, 2, 18, 1, 8, 2, 2, 2, // 72
    2, 1, 2, 2, 1, 2, 1, 2, // 80
    1, 1, 1, 1, 1, 1, 2, 2, // 88
    7, 2, 2, 2, 9, 1, 2, 1, // 96
    2, 2, 2, 2, 2, 2, 2, 1, // 104
    1, 1, 1, 1, 1, 1, 1, 1, // 112
    1, 1, 1, 1, 1, 1, 1, 1, // 120
    2, 0, 0, 0, 0, 0, 0, 0, // 128: Taiwan
    2, 0, 0, 0, 0, 0, 0, 0, // 136: Korea
    1, 0, 0, 0, 0, 0, 0, 0, // 144: Hong Kong and Macao
    0, 1, 0, 0, 2, 0, 0, 0, // 152: Southeast Asia
    2, 0, 0, 0, 0, 0, 0, 0, // 160: China
    2, 2, 0, 0, 0, 0, 2, 0, // 168: Middle East
    0, 0, 0, 0, 0, 0, 0, 0, // 176
    1, 1, 1, // 184: European microstates
];

/// Languages of a region, the usual one first. Empty for a region that does not exist.
pub fn languages_of(region: u32) -> &'static [u8] {
    const EUROPE: &[u8] = &[
        LANGUAGE_ENGLISH,
        LANGUAGE_FRENCH,
        LANGUAGE_GERMAN,
        LANGUAGE_ITALIAN,
        LANGUAGE_SPANISH,
        LANGUAGE_DUTCH,
        LANGUAGE_PORTUGUESE,
        LANGUAGE_RUSSIAN,
    ];
    match region {
        0 => &[LANGUAGE_JAPANESE],
        1 => &[LANGUAGE_ENGLISH, LANGUAGE_FRENCH, LANGUAGE_SPANISH, LANGUAGE_PORTUGUESE],
        // Europe and Australia.
        2 | 3 => EUROPE,
        4 => &[LANGUAGE_CHINESE],
        5 => &[LANGUAGE_KOREAN],
        6 => &[LANGUAGE_TAIWANESE],
        _ => &[],
    }
}

/// Whether the country exists in the region.
pub fn is_valid_country(region: u32, country: u8) -> bool {
    match region {
        0 => country == 1,
        1 => matches!(country, 8..=52 | 153 | 156 | 168 | 174),
        2 | 3 => matches!(country, 64..=127 | 184..=186 | 169),
        4 => matches!(country, 144 | 145 | 160),
        5 => country == 136,
        6 => country == 128,
        _ => false,
    }
}

pub struct DefaultBlock {
    pub id: u32,
    pub access: u16,
    pub data: &'static [u8],
}
/// `None` for a block that has to come from a console.
pub fn default_block(id: u32) -> Option<&'static DefaultBlock> {
    DEFAULT_BLOCKS.iter().find(|block| block.id == id)
}

/// UTF-16, for ASCII.
const fn put_text<const N: usize>(mut out: [u8; N], at: usize, text: &str) -> [u8; N] {
    let text = text.as_bytes();
    let mut i = 0;
    while i < text.len() {
        out[at + 2 * i] = text[i];
        i += 1;
    }
    out
}
/// A place in 16 languages, 0x40 characters each. All are the English one.
const fn place_names(name: &str) -> [u8; 0x800] {
    let mut out = [0; 0x800];
    let mut language = 0;
    while language < 0x10 {
        out = put_text(out, language * 0x80, name);
        language += 1;
    }
    out
}
const fn floats(values: [f32; 8]) -> [u8; 32] {
    let mut out = [0; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = values[i / 4].to_le_bytes()[i % 4];
        i += 1;
    }
    out
}

const WASHINGTON_DC: u8 = 2;
const UNITED_STATES: u8 = 49;
const SOUND_STEREO: u8 = 1;
/// TODO of the C++: find out what this is. The values fix uniforms that are not a number in some games, for example
/// Nintendo Zone. Found by Normmatt.
static STEREO_CAMERA: [u8; 32] = floats([62.0, 289.0, 76.8, 46.08, 10.0, 5.0, 55.58, 21.57]);
static USERNAME: [u8; 0x1C] = put_text([0; 0x1C], 0, "AZAHAR");
static COUNTRY_NAMES: [u8; 0x800] = place_names("United States");
static STATE_NAMES: [u8; 0x800] = place_names("Washington DC");

/// The console ids are placeholders: `Config::format` makes random ones.
#[rustfmt::skip]
pub static DEFAULT_BLOCKS: &[DefaultBlock] = {
    use access::{GLOBAL, SYSTEM};
    &[
        DefaultBlock { id: 0x0003_0001, access: GLOBAL, data: &[0; 8] }, // User time offset
        DefaultBlock { id: 0x0005_0001, access: SYSTEM, data: &[0, 2] }, // Backlight: no power saving, brightness 2
        DefaultBlock { id: 0x0005_0005, access: GLOBAL, data: &STEREO_CAMERA },
        DefaultBlock { id: 0x0005_0009, access: SYSTEM, data: &[0; 8] }, // Backlight of the New 3DS
        DefaultBlock { id: block::SOUND_OUTPUT, access: GLOBAL, data: &[SOUND_STEREO] },
        DefaultBlock { id: block::CONSOLE_ID_1, access: GLOBAL, data: &[0; 8] },
        DefaultBlock { id: block::CONSOLE_ID_2, access: GLOBAL, data: &[0; 8] },
        DefaultBlock { id: block::CONSOLE_ID_3, access: GLOBAL, data: &[0; 4] },
        DefaultBlock { id: block::USERNAME, access: GLOBAL, data: &USERNAME },
        DefaultBlock { id: block::BIRTHDAY, access: GLOBAL, data: &[11, 7] }, // November 7th, 2024
        DefaultBlock { id: block::LANGUAGE, access: GLOBAL, data: &[LANGUAGE_ENGLISH] },
        DefaultBlock { id: block::COUNTRY, access: GLOBAL, data: &[0, 0, WASHINGTON_DC, UNITED_STATES] },
        DefaultBlock { id: 0x000B_0001, access: GLOBAL, data: &COUNTRY_NAMES },
        DefaultBlock { id: 0x000B_0002, access: GLOBAL, data: &STATE_NAMES },
        DefaultBlock { id: 0x000B_0003, access: GLOBAL, data: &[0; 4] }, // Latitude and longitude
        DefaultBlock { id: 0x000C_0000, access: GLOBAL, data: &[0; 0xC0] }, // Restricted photo exchange
        DefaultBlock { id: 0x000C_0001, access: GLOBAL, data: &[0; 0x14] }, // COPPACS restriction
        DefaultBlock { id: 0x000C_0002, access: GLOBAL, data: &[0; 0x200] }, // Mail address for the parental controls
        DefaultBlock { id: block::EULA_VERSION, access: GLOBAL, data: &[DEFAULT_EULA_VERSION.1, DEFAULT_EULA_VERSION.0, 0, 0] },
        DefaultBlock { id: 0x000E_0000, access: GLOBAL, data: &[0] },
        DefaultBlock { id: block::CONSOLE_MODEL, access: SYSTEM, data: &[model::NEW_3DS_XL, 0, 0, 0] },
        DefaultBlock { id: 0x000F_0006, access: SYSTEM, data: &[0; 0x28] }, // X-Device-Token
        DefaultBlock { id: block::SETUP_REQUIRED, access: SYSTEM, data: &[1, 0, 0, 0] }, // The setup is done
        DefaultBlock { id: 0x0013_0000, access: GLOBAL, data: &[0; 4] }, // Debug mode
        DefaultBlock { id: 0x0015_0000, access: SYSTEM, data: &[0; 4] }, // Clock sequence
        DefaultBlock { id: 0x0015_0002, access: GLOBAL, data: b"L1\0\0" }, // Server type
        DefaultBlock { id: 0x0016_0000, access: GLOBAL, data: &[0; 4] },
        DefaultBlock { id: 0x0017_0000, access: GLOBAL, data: &[0; 4] }, // Access key of the Miiverse
    ]
};

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn hex(data: &[u8]) -> String {
        Sha256::digest(data).iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// The hashes are of what a program printed that was built from `cfg_defaults.cpp` and the tables and
    /// `IsValidRegionCountry` of `cfg.cpp`.
    #[test]
    fn tables_are_those_of_the_cpp() {
        let mut blocks = Vec::new();
        for DefaultBlock { id, access, data } in DEFAULT_BLOCKS {
            blocks.extend(id.to_le_bytes());
            blocks.extend(access.to_le_bytes());
            blocks.extend((data.len() as u32).to_le_bytes());
            blocks.extend(*data);
        }
        assert_eq!(hex(&blocks), "d4b549ccfe818d2490bab7c880fab79039a4be10fa2d46549f73e194fb445648");

        let mut countries = COUNTRY_CODES.concat();
        countries.extend(DEFAULT_STATES);
        for region in 0..9 {
            countries.extend((0..=255).map(|country| u8::from(is_valid_country(region, country))));
        }
        assert_eq!(hex(&countries), "218200da110e51b4f2bd547ee0fee7bc359f1ede0535bc49f5634ae2101c1527");
    }
}
