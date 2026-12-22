//! the Mii selector, the library applet a title starts to have a Mii picked,
//! for a save file or a racer. there is no list to pick from, so it picks
//! the owner's Mii right away: the imported one they chose, else the one Mii
//! every console has. the console's Mii database holds that same Mii first
//! and the other imported ones after it, for titles that read them there.

use std::path::Path;

use crate::memory::config::MAC_ADDRESS;
use crate::services::cfg::{put_name, CONSOLE_HASH};

/// the Mii selector's two applet ids, as a system applet and as a title
/// starts it
pub const APPLET_IDS: [u32; 2] = [0x202, 0x402];

/// a Mii like titles keep it, its data, two bytes of padding and a big endian checksum of everything b4 it
const STORE_DATA_SIZE: usize = 0x60;
const CHECKSUM: usize = 0x5E;
/// the format's version, a Mii's first byte.
const FORMAT_VERSION: u8 = 3;
/// a Mii's id and the MAC address it was made with, which no two Miis share.
const MII_IDENTITY: std::ops::Range<usize> = 0x0C..0x16;
const MII_MAC: std::ops::Range<usize> = 0x10..0x16;
const MII_NAME: std::ops::Range<usize> = 0x1A..0x2E;
/// the MAC address imported Miis get, which tells them from the player's own
/// and the console's. it is no device's, the second lowest bit of its first
/// byte says so.
const IMPORTED_MAC: [u8; 6] = *b"\x02MiiIn";

// where the fields of the selector's answer sit
const GUEST_MII_INDEX: usize = 0x08;
const MII: usize = 0x0C;
/// a guest Mii's name follows the Mii, then the answer ends
const RESULT_SIZE: usize = 0x84;

/// a Mii with its checksum, as a title keeps it and a `.ffsd` file holds it.
pub type StoreData = [u8; STORE_DATA_SIZE];

/// the Miis the player imported.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportedMiis {
    /// the one they play as, none for the console's own.
    pub owner: Option<StoreData>,
    /// all the others, any number of them.
    pub others: Vec<StoreData>,
}

impl ImportedMiis {
    /// the Miis in a folder of `.ffsd` files, in the order of their file
    /// names, `owner` the file name of the one the player plays as. a file
    /// that isn't a Mii is passed over.
    pub fn load(dir: &Path, owner: &str) -> Self {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(error) => {
                log::warn!("mii: could not read {}, {error}", dir.display());
                return Self::default();
            }
        };
        let mut files: Vec<_> = entries
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("ffsd")))
            .collect();
        files.sort();
        let mut miis = Self::default();
        for file in files {
            match std::fs::read(&file).map(|data| imported(&data)) {
                Ok(Some(mii)) if file.file_name().is_some_and(|name| name == owner) => miis.owner = Some(mii),
                Ok(Some(mii)) => miis.others.push(mii),
                Ok(None) => log::warn!("mii: {} isn't a 3DS Mii, passed over", file.display()),
                Err(error) => log::warn!("mii: could not read {}, {error}", file.display()),
            }
        }
        miis
    }
}

/// a Mii file's Mii, made one of this console's, or none when it isn't a
/// valid one. it gets an id of its own, the same every time: the default
/// Miis all come with the same temporary one, and titles tell Miis apart by
/// it.
fn imported(data: &[u8]) -> Option<StoreData> {
    let mut mii: StoreData = data.try_into().ok()?;
    if mii[0] != FORMAT_VERSION || mii[CHECKSUM..] != crc16(&mii[..CHECKSUM]).to_be_bytes() {
        return None;
    }
    // FNV-1a
    let hash = data.iter().fold(0x811C_9DC5u32, |hash, &byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193));
    put_identity(&mut mii, NORMAL_MII | hash >> 4, IMPORTED_MAC);
    put_mii_checksum(&mut mii);
    Some(mii)
}

/// the name of the Mii in a `.cfsd` or `.ffsd` file, none when the file isn't a valid one.
pub fn name_in_file(data: &[u8]) -> Option<String> {
    let mii = imported(data)?;
    let units = mii[MII_NAME].chunks_exact(2).map(|unit| u16::from_le_bytes([unit[0], unit[1]])).take_while(|&unit| unit != 0);
    Some(char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect())
}

/// what the selector hands back, a Mii picked, not a guest, the owner's.
pub fn result(username: &str, miis: &ImportedMiis) -> Vec<u8> {
    let mut result = vec![0; RESULT_SIZE];
    result[GUEST_MII_INDEX..GUEST_MII_INDEX + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    result[MII..MII + STORE_DATA_SIZE].copy_from_slice(&miis.owner.unwrap_or_else(|| console_mii(username)));
    result
}

/// the console's Mii database, a file in the shared extra data the play
/// coins are in.
pub const DATABASE_FILE: &str = "CFL_DB.dat";

// how the database is laid out, as a title's Mii library writes an empty one
// when there is none (Mario Kart 7's, compared byte for byte): a header, 100
// Miis, a table of 3000 links that point nowhere and a checksum, then a
// second section with its own checksum, then nothing
const DATABASE_SIZE: usize = 0x4_BD20;
const DATABASE_HEADER: [u8; 8] = *b"CFOG\0\x01\0\0";
const DATABASE_MIIS: usize = 0x08;
/// a Mii in the database, its data without the padding and checksum.
const DATABASE_MII_SIZE: usize = 0x5C;
const DATABASE_PLACES: usize = 100;
const DATABASE_LINKS: usize = 0x23F8;
const LINKS_HEADER: [u8; 8] = *b"CFHE\xFF\xFF\xFF\xFF";
const LINK_COUNT: usize = 3000;
const LINK_SIZE: usize = 14;
/// a link's last two halfwords, both saying "no Mii".
const LINK_NONE: usize = 10;
const DATABASE_CHECKSUM: usize = 0xC81E;
const SECOND_SECTION: usize = 0xC820;
const SECOND_SECTION_MAGIC: [u8; 4] = *b"CFRA";
const SECOND_CHECKSUM: usize = 0xE4BE;

/// the Mii database to write, given the one there (empty when there is none),
/// so that the console's Mii is in it: titles' Mii library reads the console
/// owner's Mii from its first place, and some stop without one (Mario Kart 7
/// says there are no Mii characters and goes no further). None keeps what is
/// there: a database whose first place holds a Mii, the player's own, or a
/// file that isn't a database, which is never overwritten. a missing database
/// is made, and an empty first place filled, as in the empty database such a
/// title makes when it finds none. the console's own Mii from before is
/// written again when the owner's name changed.
///
/// the imported Miis fill the places that are free, and the one the player
/// chose comes first of all. those put there before are taken out first.
pub fn database_with_miis(existing: &[u8], username: &str, miis: &ImportedMiis) -> Option<Vec<u8>> {
    let mut database = if existing.is_empty() {
        empty_database()
    } else if existing.len() == DATABASE_SIZE && existing.starts_with(&DATABASE_HEADER[..4]) {
        existing.to_vec()
    } else {
        log::warn!("mii: {DATABASE_FILE} isn't a Mii database ({} bytes), left as it is", existing.len());
        return None;
    };
    let places = &mut database[DATABASE_MIIS..DATABASE_MIIS + DATABASE_PLACES * DATABASE_MII_SIZE];
    let before = places.to_vec();
    let mut places: Vec<&mut [u8]> = places.chunks_exact_mut(DATABASE_MII_SIZE).collect();
    for place in &mut places {
        if place[MII_MAC] == IMPORTED_MAC {
            place.fill(0);
        }
    }
    let console_mii = console_mii(username);
    if is_empty(places[0]) || places[0][MII_IDENTITY] == console_mii[MII_IDENTITY] {
        places[0].copy_from_slice(&miis.owner.as_ref().unwrap_or(&console_mii)[..DATABASE_MII_SIZE]);
    } else if let Some(owner) = &miis.owner {
        // the player's own gives up the first place only when there is another for it
        if let Some(free) = places.iter().position(|place| is_empty(place)) {
            let players = places[0].to_vec();
            places[free].copy_from_slice(&players);
            places[0].copy_from_slice(&owner[..DATABASE_MII_SIZE]);
        }
    }
    for (place, mii) in places.into_iter().filter(|place| is_empty(place)).zip(&miis.others) {
        place.copy_from_slice(&mii[..DATABASE_MII_SIZE]);
    }
    if !existing.is_empty() && database[DATABASE_MIIS..].starts_with(&before) {
        return None;
    }
    put_checksum(&mut database, 0, DATABASE_CHECKSUM);
    Some(database)
}

/// whether a place in the database has no Mii.
fn is_empty(place: &[u8]) -> bool {
    place.iter().all(|&byte| byte == 0)
}

/// a Mii database with no Mii in it, as a title's Mii library makes one.
fn empty_database() -> Vec<u8> {
    let mut database = vec![0u8; DATABASE_SIZE];
    database[..DATABASE_HEADER.len()].copy_from_slice(&DATABASE_HEADER);
    database[DATABASE_LINKS..DATABASE_LINKS + LINKS_HEADER.len()].copy_from_slice(&LINKS_HEADER);
    let links = DATABASE_LINKS + LINKS_HEADER.len();
    for link in database[links..links + LINK_COUNT * LINK_SIZE].chunks_exact_mut(LINK_SIZE) {
        link[LINK_NONE..LINK_NONE + 2].copy_from_slice(&0x7FFFu16.to_le_bytes());
        link[LINK_NONE + 2..LINK_NONE + 4].copy_from_slice(&0x7FFFu16.to_le_bytes());
    }
    put_checksum(&mut database, 0, DATABASE_CHECKSUM);
    database[SECOND_SECTION..SECOND_SECTION + SECOND_SECTION_MAGIC.len()].copy_from_slice(&SECOND_SECTION_MAGIC);
    put_checksum(&mut database, SECOND_SECTION, SECOND_CHECKSUM);
    database
}

/// a section's checksum, of everything from its start, after it, big endian.
fn put_checksum(database: &mut [u8], start: usize, at: usize) {
    let checksum = crc16(&database[start..at]);
    database[at..at + 2].copy_from_slice(&checksum.to_be_bytes());
}

/// the top bits of the id of a normal Mii, not a special or a temporary one.
const NORMAL_MII: u32 = 0x9000_0000;
/// the console's Mii, made the day the 3DS came out, in two second steps
/// since 2010.
const MII_ID: u32 = NORMAL_MII | (421 * 86_400 / 2);

/// marks a Mii as made on this console, with the given id and MAC address.
fn put_identity(mii: &mut StoreData, id: u32, mac: [u8; 6]) {
    // made on this console, a title's Mii library tells by comparing these bytes w/ the hash cfg answers, as it sits in memory
    mii[0x04..0x0C].copy_from_slice(&CONSOLE_HASH.to_le_bytes());
    mii[0x0C..0x10].copy_from_slice(&id.to_be_bytes());
    mii[MII_MAC].copy_from_slice(&mac);
}

fn put_mii_checksum(mii: &mut StoreData) {
    let checksum = crc16(&mii[..CHECKSUM]);
    mii[CHECKSUM..].copy_from_slice(&checksum.to_be_bytes());
}

/// the console's own Mii, named after the console's user as cfg names it,
/// with the face a new male Mii starts with.
fn console_mii(username: &str) -> StoreData {
    let mut mii = [0u8; STORE_DATA_SIZE];
    // the format's version, then made on a 3DS
    mii[0x00] = FORMAT_VERSION;
    mii[0x03] = 3 << 4;
    put_identity(&mut mii, MII_ID, MAC_ADDRESS);
    // male, no birthday and red as the fav color are all zero
    put_name(&mut mii[0x1A..0x2E], username);
    // height and build
    mii[0x2E] = 64;
    mii[0x2F] = 64;
    // face shape and color, wrinkles and makeup are zero, then the hair and
    // its color
    mii[0x32] = 33;
    mii[0x33] = 1;
    // the eyes' type, color, scale, aspect, rotation, spacing and height
    let eyes = pack(&[(2, 6), (0, 3), (4, 4), (3, 3), (4, 5), (2, 4), (12, 5)]);
    mii[0x34..0x38].copy_from_slice(&eyes.to_le_bytes());
    // eyebrows the same, w/ an unused bit b4 the rotation
    let eyebrows = pack(&[(6, 5), (1, 3), (4, 4), (3, 3), (0, 1), (6, 5), (2, 4), (10, 5)]);
    mii[0x38..0x3C].copy_from_slice(&eyebrows.to_le_bytes());
    let halfwords = [
        // the nose's type, scale and height
        pack(&[(1, 5), (4, 4), (9, 5)]),
        // the mouth's type, color, scale and aspect
        pack(&[(23, 6), (0, 3), (4, 4), (3, 3)]),
        // the mouth's height, then no mustache
        pack(&[(13, 5), (0, 3)]),
        // no beard, then the mustache's scale and height
        pack(&[(0, 3), (0, 3), (4, 4), (10, 5)]),
        // no glasses, their color, scale and height
        pack(&[(0, 4), (0, 3), (4, 4), (10, 5)]),
        // no mole, its scale and where it would be
        pack(&[(0, 1), (4, 4), (2, 5), (20, 5)]),
    ];
    for (i, halfword) in halfwords.into_iter().enumerate() {
        mii[0x3C + i * 2..0x3E + i * 2].copy_from_slice(&(halfword as u16).to_le_bytes());
    }
    // the user made it
    put_name(&mut mii[0x48..0x5C], username);
    put_mii_checksum(&mut mii);
    mii
}

/// fields of the given widths, the first in the lowest bits
fn pack(fields: &[(u32, u32)]) -> u32 {
    fields.iter().rev().fold(0, |packed, &(value, bits)| packed << bits | value)
}

/// CRC-16/XMODEM, what Mii data is checked with.
fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0, |crc, &byte| {
        (0..8).fold(crc ^ (byte as u16) << 8, |crc, _| {
            if crc & 0x8000 != 0 { crc << 1 ^ 0x1021 } else { crc << 1 }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: &str = "Brendan";

    #[test]
    fn the_checksum_is_crc16_xmodem() {
        assert_eq!(crc16(b"123456789"), 0x31C3);
    }

    #[test]
    fn fields_pack_from_the_lowest_bits() {
        assert_eq!(pack(&[(1, 5), (4, 4), (9, 5)]), 1 | 4 << 5 | 9 << 9);
    }

    /// the answer reads as a picked Mii, w/ data a title's checks accept
    #[test]
    fn the_selector_answers_with_the_consoles_mii() {
        let result = result(OWNER, &ImportedMiis::default());
        assert_eq!(result.len(), RESULT_SIZE);
        assert_eq!(result[..8], [0; 8], "a Mii was picked, not a guest");
        let mii = &result[MII..MII + STORE_DATA_SIZE];
        assert_eq!(mii[0], 3);
        assert_eq!(u16::from_be_bytes([mii[CHECKSUM], mii[CHECKSUM + 1]]), crc16(&mii[..CHECKSUM]));
        let name: Vec<u16> = mii[0x1A..0x2E].as_chunks::<2>().0.iter().map(|&u| u16::from_le_bytes(u)).collect();
        assert_eq!(String::from_utf16_lossy(&name).trim_end_matches('\0'), OWNER);
        // the eyes' height, the last of their fields
        assert_eq!(u32::from_le_bytes(mii[0x34..0x38].try_into().unwrap()) >> 25 & 0x1F, 12);
        // made on this console, Super Mario 3D Land's Mii library compares these eight bytes w/ the hash it got from cfg
        assert_eq!(mii[0x04..0x0C], CONSOLE_HASH.to_le_bytes());
    }

    fn checksum_at(database: &[u8], at: usize) -> u16 {
        u16::from_be_bytes([database[at], database[at + 1]])
    }

    /// the empty database is the one Mario Kart 7 (USA) wrote when it found
    /// none: its two checksums, read from that file, cover every byte.
    #[test]
    fn the_empty_database_is_the_one_a_title_makes() {
        let database = empty_database();
        assert_eq!(database.len(), DATABASE_SIZE);
        assert_eq!(checksum_at(&database, DATABASE_CHECKSUM), 0x6308);
        assert_eq!(checksum_at(&database, SECOND_CHECKSUM), 0x4F53);
    }

    /// with no database, one is made holding the console's Mii first and
    /// nothing after it, both sections' checksums right.
    #[test]
    fn a_missing_database_is_made_with_the_consoles_mii_first() {
        let database = database_with_miis(&[], OWNER, &ImportedMiis::default()).unwrap();
        assert_eq!(database[..4], *b"CFOG");
        assert_eq!(database[DATABASE_MIIS..DATABASE_MIIS + DATABASE_MII_SIZE], console_mii(OWNER)[..DATABASE_MII_SIZE]);
        let second_place = DATABASE_MIIS + DATABASE_MII_SIZE;
        assert!(database[second_place..second_place + DATABASE_MII_SIZE].iter().all(|&byte| byte == 0));
        assert_eq!(checksum_at(&database, DATABASE_CHECKSUM), crc16(&database[..DATABASE_CHECKSUM]));
        assert_eq!(checksum_at(&database, SECOND_CHECKSUM), 0x4F53);
    }

    /// the empty database a title made gets the console's Mii, and nothing
    /// else in it changes but the first checksum.
    #[test]
    fn an_empty_database_gets_the_consoles_mii() {
        let mut empty = empty_database();
        empty[DATABASE_SIZE - 1] = 0x5A; // something of the title's own, kept
        let filled = database_with_miis(&empty, OWNER, &ImportedMiis::default()).unwrap();
        let changed: Vec<usize> = (0..DATABASE_SIZE).filter(|&i| filled[i] != empty[i]).collect();
        let first_place = DATABASE_MIIS..DATABASE_MIIS + DATABASE_MII_SIZE;
        assert!(changed.iter().all(|i| first_place.contains(i) || (DATABASE_CHECKSUM..DATABASE_CHECKSUM + 2).contains(i)));
        assert_eq!(filled[first_place], console_mii(OWNER)[..DATABASE_MII_SIZE]);
    }

    /// a database with a Mii first, and a file that isn't a database, are
    /// left as they are.
    #[test]
    fn a_players_database_and_other_files_are_kept() {
        let players = database_with_miis(&[], OWNER, &ImportedMiis::default()).unwrap();
        assert_eq!(database_with_miis(&players, OWNER, &ImportedMiis::default()), None);
        assert_eq!(database_with_miis(b"CFOG but short", OWNER, &ImportedMiis::default()), None);
        assert_eq!(database_with_miis(&vec![0u8; DATABASE_SIZE], OWNER, &ImportedMiis::default()), None);
    }

    /// the console's own Mii follows the owner's name, a player's Mii in its
    /// place does not.
    #[test]
    fn the_consoles_mii_is_renamed_with_the_console() {
        let before = database_with_miis(&[], OWNER, &ImportedMiis::default()).unwrap();
        let renamed = database_with_miis(&before, "May", &ImportedMiis::default()).unwrap();
        assert_eq!(renamed, database_with_miis(&[], "May", &ImportedMiis::default()).unwrap());
        let mut players = before;
        players[DATABASE_MIIS + MII_MAC.start] ^= 1;
        assert_eq!(database_with_miis(&players, "May", &ImportedMiis::default()), None);
    }

    /// a Mii as the default ones come: no console's, with a temporary id.
    fn mii_file(name: &str) -> StoreData {
        let mut mii = console_mii(name);
        mii[0x04..0x16].fill(0);
        mii[0x0C] = 0x20;
        put_mii_checksum(&mut mii);
        mii
    }

    fn place(database: &[u8], index: usize) -> &[u8] {
        &database[DATABASE_MIIS + index * DATABASE_MII_SIZE..][..DATABASE_MII_SIZE]
    }

    /// a folder of Miis is read whole, each with an id of its own, and what
    /// isn't a Mii is passed over.
    #[test]
    fn a_folder_of_miis_is_imported() {
        let dir = std::env::temp_dir().join(format!("zakuro-miis-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..250 {
            std::fs::write(dir.join(format!("{i:03}.ffsd")), mii_file(&format!("Mii {i}"))).unwrap();
        }
        let mut broken = mii_file("Broken");
        broken[0x2E] ^= 1;
        std::fs::write(dir.join("broken.ffsd"), broken).unwrap();
        std::fs::write(dir.join("short.ffsd"), b"short").unwrap();
        std::fs::write(dir.join("CFL_Res.dat"), b"not a Mii").unwrap();
        let miis = ImportedMiis::load(&dir, "007.ffsd");
        assert_eq!(miis, ImportedMiis::load(&dir, "007.ffsd"), "the ids are the same every time");
        std::fs::remove_dir_all(&dir).unwrap();

        let owner = miis.owner.unwrap();
        assert_eq!(owner[0x1A..0x2E], mii_file("Mii 7")[0x1A..0x2E]);
        assert_eq!(miis.others.len(), 249);
        let ids: std::collections::HashSet<_> = miis.others.iter().chain([&owner]).map(|mii| mii[0x0C..0x16].to_vec()).collect();
        assert_eq!(ids.len(), 250);
        assert!(ids.iter().all(|id| id[0] >> 4 == 9 && id[4..] == IMPORTED_MAC));
        assert_eq!(owner[CHECKSUM..], crc16(&owner[..CHECKSUM]).to_be_bytes());
        assert_eq!(ImportedMiis::load(&dir, ""), ImportedMiis::default(), "no folder, no Miis");
    }

    /// the chosen Mii comes first and is the one the selector picks, and the
    /// others take the free places. the player's own all stay.
    #[test]
    fn imported_miis_fill_the_database() {
        let others: Vec<StoreData> = (0..150).map(|i| imported(&mii_file(&format!("Mii {i}"))).unwrap()).collect();
        let mut miis = ImportedMiis { owner: None, others };
        let database = database_with_miis(&[], OWNER, &miis).unwrap();
        assert_eq!(place(&database, 0), &console_mii(OWNER)[..DATABASE_MII_SIZE]);
        assert_eq!(place(&database, 99), &miis.others[98][..DATABASE_MII_SIZE]);
        assert_eq!(database[DATABASE_LINKS..DATABASE_LINKS + 8], LINKS_HEADER, "nothing past the last place");
        assert_eq!(checksum_at(&database, DATABASE_CHECKSUM), crc16(&database[..DATABASE_CHECKSUM]));
        assert_eq!(database_with_miis(&database, OWNER, &miis), None, "nothing to change");

        // the player's own, with a gap between them, and one a title made on this console
        let mut players = empty_database();
        for (index, mac) in [(0, [1; 6]), (2, [2; 6]), (5, MAC_ADDRESS)] {
            let mii = &mut players[DATABASE_MIIS + index * DATABASE_MII_SIZE..][..DATABASE_MII_SIZE];
            mii.copy_from_slice(&miis.others[index][..DATABASE_MII_SIZE]);
            mii[MII_MAC].copy_from_slice(&mac);
        }
        assert_eq!(database_with_miis(&players, OWNER, &ImportedMiis::default()), None, "nothing imported, nothing moves");
        miis.owner = miis.others.pop();
        let chosen = miis.owner.unwrap();
        let database = database_with_miis(&players, OWNER, &miis).unwrap();
        assert_eq!(place(&database, 0), &chosen[..DATABASE_MII_SIZE]);
        assert_eq!(place(&database, 1), place(&players, 0));
        assert_eq!(place(&database, 2), place(&players, 2));
        assert_eq!(place(&database, 3), &miis.others[0][..DATABASE_MII_SIZE]);
        assert_eq!(place(&database, 5), place(&players, 5));
        assert_eq!(result(OWNER, &miis)[MII..MII + STORE_DATA_SIZE], chosen);

        // all removed again, the player's own are what is left beside the console's
        let database = database_with_miis(&database, OWNER, &ImportedMiis::default()).unwrap();
        assert_eq!(place(&database, 0), &console_mii(OWNER)[..DATABASE_MII_SIZE]);
        assert_eq!([1, 2, 5].map(|index| place(&database, index)), [0, 2, 5].map(|index| place(&players, index)));
        assert!((3..DATABASE_PLACES).filter(|&index| index != 5).all(|index| is_empty(place(&database, index))));
    }
}
