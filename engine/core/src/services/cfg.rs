//! cfg:u, system config blocks (language, region, user name)

use crate::kernel::ipc::{CommandBuffer, Header};
use crate::{Config, System};

/// region codes as cfg reports them
pub const REGION_JAPAN: u8 = 0;
pub const REGION_USA: u8 = 1;
pub const REGION_EUROPE: u8 = 2;

/// language codes
pub const LANGUAGE_ENGLISH: u8 = 1;

/// sound output modes.
pub const SOUND_MONO: u8 = 0;
pub const SOUND_STEREO: u8 = 1;
pub const SOUND_SURROUND: u8 = 2;

const COUNTRY_JAPAN: u8 = 1;
const COUNTRY_UNITED_STATES: u8 = 49;
const COUNTRY_UNITED_KINGDOM: u8 = 110;

/// the country the console is in. a console only offers the countries of its
/// region, and the region here follows the title, so a country of another
/// region gives way to the region's own.
pub fn country(config: &Config) -> u8 {
    let (countries, usual) = match config.region {
        REGION_JAPAN => (COUNTRY_JAPAN..=COUNTRY_JAPAN, COUNTRY_JAPAN),
        REGION_USA => (8..=52, COUNTRY_UNITED_STATES),
        _ => (64..=127, COUNTRY_UNITED_KINGDOM),
    };
    config.country.filter(|id| countries.contains(id)).unwrap_or(usual)
}

/// a name in UTF-16, as many units as there is room for.
pub fn put_name(out: &mut [u8], name: &str) {
    for (i, unit) in name.encode_utf16().take(out.len() / 2).enumerate() {
        out[i * 2..i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
    }
}

/// a user name's ten characters, in bytes.
pub const USERNAME_SIZE: usize = 20;

/// the region a title is for, from its product code's last letter (nintendo's destination), J japan, P europe, americas otherwise
/// a title w/o a code counts as US
///
/// titles pick files by region thru cfg:u (NWTexture/USA_en_info.bin and co)
/// so a european or japanese dump told it's US looks for files its RomFS doesn't have and dies w/ file not found
pub fn region_for_product_code(product_code: &str) -> u8 {
    match product_code.trim_end_matches(['\0', ' ']).chars().last() {
        Some('J') => REGION_JAPAN,
        Some('P') => REGION_EUROPE,
        _ => REGION_USA,
    }
}

/// what GenHashConsoleUnique answers for every salt, this console's hash
pub const CONSOLE_HASH: u64 = 0x0000_5255_3341_5A55;

/// the console's country codes by id, two letters each, blank where an id
/// has none, as the CFG module keeps them.
const COUNTRY_CODES: &[u8; 374] = b"  JP            AIAGARAWBSBBBZBOBRVGCAKYCLCOCRDMDOECSVGFGDGPGTGYHTHNJMMQMXMSANNIPAPYPEKNLCVCSRTTTCUSUYVIVE                      ALAUATBEBABWBGHRCYCZDKEEFIFRDEGRHUISIEITLVLSLILTLUMKMTMEMZNANLNZNOPLPTRORURSSKSIZAESSZSECHTRGBZMZWAZMRMLNETDSDERDJSOADGIGGIMJEMCTW              KR              HKMO            IDSGTHPHMY      CN              AEINEGOMQAKWSASYBHJO            SMVABM";

pub fn handle(system: &mut System, buffer: &CommandBuffer, header: Header) -> bool {
    match header.command_id() {
        // GetConfigInfoBlk2(size, block id), result written to a static buffer
        0x0001 => {
            let size = buffer.get(&mut system.memory, 1);
            let block_id = buffer.get(&mut system.memory, 2);
            let out = buffer.get(&mut system.memory, 4);
            write_config_block(system, block_id, out, size);
            buffer.reply(&mut system.memory, 0x0001, &[]);
            true
        }
        // SecureInfoGetRegion
        0x0002 => {
            buffer.reply(&mut system.memory, 0x0002, &[system.config.region as u32]);
            true
        }
        // GenHashConsoleUnique(salt) => a 64 bit hash
        0x0003 => {
            buffer.reply(&mut system.memory, 0x0003, &[CONSOLE_HASH as u32, (CONSOLE_HASH >> 32) as u32]);
            true
        }
        // GetRegionCanadaUSA
        0x0004 => {
            let is_americas = system.config.region == REGION_USA;
            buffer.reply(&mut system.memory, 0x0004, &[is_americas as u32]);
            true
        }
        // GetSystemModel, 0 old 3DS, 2 old 2DS, 3 new 3DS
        0x0005 => {
            let model = if system.config.new3ds { 3 } else { 0 };
            buffer.reply(&mut system.memory, 0x0005, &[model]);
            true
        }
        // GetModelNintendo2DS, 1 means "not a 2DS"
        0x0006 => {
            buffer.reply(&mut system.memory, 0x0006, &[1]);
            true
        }
        // TranslateCountryInfo(info, direction), the info given back, the
        // united kingdom's provinces 3 to 7 numbered one on toward the
        // newer version or one back from it
        0x0008 => {
            let info = buffer.get(&mut system.memory, 1);
            let step = match buffer.get(&mut system.memory, 2) as u8 {
                0 => 4,
                1 => 1,
                _ => 0,
            };
            let province = (info >> 16) & 0xFF;
            let translated = if info & 0xFF00_FFFF == 0x6E00_0000 && (3..=7).contains(&province) {
                info & 0xFF00_FFFF | ((province - 3 + step) % 5 + 3) << 16
            } else {
                info
            };
            buffer.reply(&mut system.memory, 0x0008, &[translated]);
            true
        }
        // GetCountryCodeString(id) -> its two letters
        0x0009 => {
            let id = buffer.get(&mut system.memory, 1) as u16 as usize;
            match COUNTRY_CODES.get(id * 2..id * 2 + 2).filter(|code| code != b"  ") {
                Some(code) => buffer.reply(&mut system.memory, 0x0009, &[code[0] as u32 | (code[1] as u32) << 8]),
                None => buffer.reply_error(&mut system.memory, 0x0009, COUNTRY_NOT_FOUND),
            }
            true
        }
        // GetCountryCodeID(two letters) -> its id
        0x000A => {
            let code = (buffer.get(&mut system.memory, 1) as u16).to_le_bytes();
            match COUNTRY_CODES.chunks(2).position(|letters| letters == code && code != *b"  ") {
                Some(id) => buffer.reply(&mut system.memory, 0x000A, &[id as u32]),
                None => {
                    buffer.reply(&mut system.memory, 0x000A, &[0xFF]);
                    buffer.set(&mut system.memory, 1, COUNTRY_NOT_FOUND);
                }
            }
            true
        }
        _ => false,
    }
}

/// not found, config, wrong argument, permanent.
const COUNTRY_NOT_FOUND: u32 = 0xD901_03FA;

/// factory values of the stereo camera config block
const STEREO_CAMERA_SETTINGS: [f32; 8] = [
    62.0, 289.0, 76.8, 46.08, 10.0, 5.0, 55.58, 21.57,
];

/// writes one config block into guest memory
fn write_config_block(system: &mut System, block_id: u32, out: u32, size: u32) {
    let mut data = vec![0u8; size as usize];
    match block_id {
        // the console's own number, local wireless tells consoles apart by it
        0x0009_0000 => {
            let id = system.config.console_id.to_le_bytes();
            let length = data.len().min(id.len());
            data[..length].copy_from_slice(&id[..length]);
        }
        // user name, UTF 16, 0x1C bytes, ten chars plus the end
        0x000A_0000 => {
            let length = data.len().min(USERNAME_SIZE);
            put_name(&mut data[..length], &system.config.username);
        }
        // birthday, month then day
        0x000A_0001 => {
            if data.len() >= 2 {
                (data[0], data[1]) = system.config.birthday;
            }
        }
        // system language
        0x000A_0002 => {
            if !data.is_empty() {
                data[0] = system.config.language;
            }
        }
        // country info, last byte is the country code
        0x000B_0000 | 0x000B_0001 => {
            if data.len() >= 4 {
                data[3] = country(&system.config);
            }
        }
        // EULA version
        0x000D_0000 => {
            if data.len() >= 2 {
                data[0] = 1;
                data[1] = 1;
            }
        }
        // parental controls, off
        0x000C_0000 => {}
        // sound output mode.
        0x0007_0001 => {
            if !data.is_empty() {
                data[0] = system.config.sound_output;
            }
        }
        // stereoscopic 3D settings
        0x0005_0001 => {}
        // the stereo camera's physical params as eight floats, eye distance, distance to the screen, screen size and so on, in mm
        0x0005_0005 => {
            // zeroes here turned the whole 3D camera into NaN, fuck this block
            for (chunk, value) in data.as_chunks_mut::<4>().0.iter_mut().zip(STEREO_CAMERA_SETTINGS) {
                chunk.copy_from_slice(&value.to_le_bytes());
            }
        }
        other => log::debug!("cfg: block 0x{other:08X} is not implemented, returning zeroes"),
    }
    system.memory.write_bytes(out, &data);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::ipc::Header;
    use crate::services::{handle_request, tests::system_with_thread, Target};

    #[test]
    fn the_product_code_gives_the_region() {
        // destinations real dumps carry in their product code's last letter
        assert_eq!(region_for_product_code("CTR-P-AG5P"), REGION_EUROPE);
        assert_eq!(region_for_product_code("CTR-P-AREE"), REGION_USA);
        assert_eq!(region_for_product_code("CTR-P-A66J"), REGION_JAPAN);
        // the trailing padding the header holds, and a title naming none
        assert_eq!(region_for_product_code("CTR-P-AG5P\0\0\0\0\0"), REGION_EUROPE);
        assert_eq!(region_for_product_code(""), REGION_USA);
    }

    /// the owner's settings reach a title through their blocks, a name
    /// longer than ten characters cut there.
    #[test]
    fn the_consoles_settings_are_in_their_blocks() {
        let (mut system, buffer) = system_with_thread();
        system.config.username = "Littleroot Town".into();
        system.config.birthday = (11, 21);
        system.config.country = Some(18);
        system.config.sound_output = SOUND_MONO;
        let out = buffer.address() + 0x200;
        let mut block = |id: u32, size: usize| {
            write_config_block(&mut system, id, out, size as u32);
            let mut data = vec![0; size];
            system.memory.read_bytes(out, &mut data);
            data
        };
        let mut name = vec![0; 0x1C];
        put_name(&mut name[..], "Littleroot");
        assert_eq!(block(0x000A_0000, 0x1C), name);
        assert_eq!(block(0x000A_0001, 2), [11, 21]);
        assert_eq!(block(0x000B_0000, 4), [0, 0, 0, 18]);
        assert_eq!(block(0x0007_0001, 1), [SOUND_MONO]);
    }

    /// a country counts only in its own region, any other title sees its
    /// region's usual one.
    #[test]
    fn a_country_is_of_the_titles_region() {
        let mut config = Config::default();
        let mut seen = |region, chosen| {
            (config.region, config.country) = (region, chosen);
            country(&config)
        };
        assert_eq!(seen(REGION_USA, None), 49);
        assert_eq!(seen(REGION_USA, Some(18)), 18);
        assert_eq!(seen(REGION_EUROPE, Some(18)), 110);
        assert_eq!(seen(REGION_EUROPE, Some(65)), 65);
        assert_eq!(seen(REGION_JAPAN, Some(18)), 1);
    }

    /// a country's info comes back as it went in, the united kingdom's
    /// provinces 3 to 7 renumbered one on or one back.
    #[test]
    fn country_info_comes_back() {
        let (mut system, buffer) = system_with_thread();
        for (info, direction, expected) in [(0x3100_0000, 1, 0x3100_0000), (0x6E07_0000, 1, 0x6E03_0000), (0x6E03_0000, 0, 0x6E07_0000), (0x6E05_0000, 2, 0x6E05_0000)] {
            buffer.set(&mut system.memory, 0, Header::new(0x0008, 2, 0).0);
            buffer.set(&mut system.memory, 1, info);
            buffer.set(&mut system.memory, 2, direction);
            handle_request(&mut system, Target::service("cfg:u".into(), 0));
            assert_eq!((buffer.get(&mut system.memory, 1), buffer.get(&mut system.memory, 2)), (0, expected), "{info:08X} {direction}");
        }
    }

    /// a country's letters by id and back, as the CFG module has them.
    #[test]
    fn country_codes_go_both_ways() {
        let (mut system, buffer) = system_with_thread();
        let mut ask = |command: u16, value: u32| {
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 0).0);
            buffer.set(&mut system.memory, 1, value);
            handle_request(&mut system, Target::service("cfg:u".into(), 0));
            (buffer.get(&mut system.memory, 1), buffer.get(&mut system.memory, 2))
        };
        assert_eq!(ask(0x0009, 49), (0, u16::from_le_bytes(*b"US") as u32));
        assert_eq!(ask(0x000A, u16::from_le_bytes(*b"GB") as u32), (0, 110));
        assert_eq!(ask(0x0009, 2).0, super::COUNTRY_NOT_FOUND);
    }
}
