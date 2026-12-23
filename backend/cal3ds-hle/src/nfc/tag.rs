// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/nfc (nfc_types.h and amiibo_crypto). Copyright yuzu Emulator Project
// contributors. The method comes from amiitool, copyright 2017 socram8888 (MIT).
//! What is on an amiibo (an NTAG215), how it is encrypted, and what games are told of it.

use aes::Aes128;
use aes::cipher::{KeyIvInit, StreamCipher};
use bytemuck::{Pod, Zeroable, bytes_of, bytes_of_mut};
use cal3ds_common::base::{Be16, Be32, Be64, bit_fields};
use cal3ds_fs::aes_keys::{Keys, NfcSecret};
use cal3ds_fs::mii::ChecksummedMii;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::mem::offset_of;

pub const TAG_SIZE: usize = 0x21C;
/// The tag in the order of its memory, encrypted. Games and dumps have it so.
pub type RawTag = [u8; TAG_SIZE];
type Hash = [u8; 0x20];
pub type Uid = [u8; 7];
pub type ApplicationArea = [u8; 0xD8];
/// UTF-16.
pub type AmiiboName = [Be16; 10];

/// `PackedTagType::Type2`: ISO14443A, 540 bytes. Every amiibo is one.
pub const TYPE_2: u8 = 2;

bit_fields! {
    pub struct TagFlags: u8 {
        font_region, set_font_region: 0, 4;
        amiibo_initialized, set_amiibo_initialized: 4, 1;
        appdata_initialized, set_appdata_initialized: 5, 1;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Settings {
    pub flags: TagFlags,
    pub country_code_id: u8,
    /// Counts changes of `crc`.
    pub crc_counter: Be16,
    pub init_date: AmiiboDate,
    pub write_date: AmiiboDate,
    pub crc: Be32,
    pub amiibo_name: AmiiboName,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Model {
    /// Little endian, unlike the numbers around it.
    pub character_id: [u8; 2],
    pub character_variant: u8,
    pub amiibo_type: u8,
    pub model_number: Be16,
    pub series: u8,
    pub tag_type: u8,
    pub unknown: [u8; 4],
}

/// The tag in the order that the hashes are made over, decrypted. "Plain" dumps have it so.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct TagFile {
    pub lock_bytes: [u8; 2],
    /// Pages that are read only.
    pub static_lock: [u8; 2],
    /// Says how much memory there is.
    pub capability_container: [u8; 4],
    pub hmac_data: Hash,
    /// 0xA5
    pub constant_value: u8,
    pub write_counter: Be16,
    pub amiibo_version: u8,
    pub settings: Settings,
    pub owner_mii: ChecksummedMii,
    pub application_id: Be64,
    pub application_write_counter: Be16,
    pub application_area_id: Be32,
    /// The digit of the title id that `application_id` has its version in.
    pub application_id_byte: u8,
    pub unknown: u8,
    pub mii_extension: [u8; 8],
    pub unknown2: [[u8; 4]; 5],
    pub register_info_crc: Be32,
    pub application_area: ApplicationArea,
    pub hmac_tag: Hash,
    pub uid: Uid,
    pub nintendo_id: u8,
    pub model: Model,
    pub keygen_salt: Hash,
    pub dynamic_lock: [u8; 4],
    /// Memory protected by the password, and attempts to give it.
    pub cfg: [[u8; 4]; 2],
    pub password: [u8; 8],
}

const HMAC_DATA: usize = offset_of!(TagFile, hmac_data);
const WRITE_COUNTER: usize = offset_of!(TagFile, write_counter);
const SETTINGS: usize = offset_of!(TagFile, settings);
const HMAC_TAG: usize = offset_of!(TagFile, hmac_tag);
const UID: usize = offset_of!(TagFile, uid);
const DYNAMIC_LOCK: usize = offset_of!(TagFile, dynamic_lock);
const _: () = {
    assert!(size_of::<TagFile>() == TAG_SIZE && size_of::<Settings>() == 0x20 && size_of::<Model>() == 0xC);
    assert!(HMAC_DATA == 8 && WRITE_COUNTER == 0x29 && SETTINGS == 0x2C && offset_of!(TagFile, owner_mii) == 0x4C);
    assert!(HMAC_TAG == 0x1B4 && UID == 0x1D4 && offset_of!(TagFile, model) == 0x1DC && DYNAMIC_LOCK == 0x208);
};

/// Where each part of a [`TagFile`] is in a [`RawTag`]: its offsets there and here, and its length.
const PARTS: [(usize, usize, usize); 8] = [
    (0x008, 0x000, 0x008), // lock bytes, static lock, capability container
    (0x080, HMAC_DATA, 0x020),
    (0x010, 0x028, 0x024), // constant, write counter, version, settings
    (0x0A0, 0x04C, 0x168), // Mii, application, application area
    (0x034, HMAC_TAG, 0x020),
    (0x000, UID, 0x008),
    (0x054, 0x1DC, 0x02C), // model and salt
    (DYNAMIC_LOCK, DYNAMIC_LOCK, 0x014),
];

impl Default for TagFile {
    fn default() -> Self {
        Self::zeroed()
    }
}
impl TagFile {
    /// Changes the order only.
    pub fn from_raw(raw: &RawTag) -> Self {
        let mut file = Self::zeroed();
        for (from, to, len) in PARTS {
            bytes_of_mut(&mut file)[to..to + len].copy_from_slice(&raw[from..from + len]);
        }
        file
    }
    pub fn into_raw(self) -> RawTag {
        let mut raw = [0; TAG_SIZE];
        for (to, from, len) in PARTS {
            raw[to..to + len].copy_from_slice(&bytes_of(&self)[from..from + len]);
        }
        raw
    }

    /// Whether the serial number and all that is the same on each amiibo are right. None of it is encrypted.
    pub fn is_valid(&self) -> bool {
        /// As defined in ISO/IEC 14443-3.
        const CASCADE_TAG: u8 = 0x88;
        let uid = &self.uid;
        CASCADE_TAG ^ uid[0] ^ uid[1] ^ uid[2] == uid[3]
            && uid[4] ^ uid[5] ^ uid[6] ^ self.nintendo_id == self.lock_bytes[0]
            && self.static_lock == [0x0F, 0xE0]
            && self.capability_container == [0xF1, 0x10, 0xFF, 0xEE]
            && self.model.tag_type == TYPE_2
            && self.dynamic_lock[..3] == [1, 0, 0x0F]
            && self.cfg == [[0, 0, 0, 4], [0x5F, 0, 0, 0]]
    }

    /// `None` without the user's keys, or if a hash does not match.
    pub fn decrypt(raw: &RawTag, keys: &Keys) -> Option<Self> {
        let sent = Self::from_raw(raw);
        let (data_keys, tag_keys) = sent.derive_keys(keys)?;
        let mut file = sent;
        file.crypt(&data_keys);
        file.sign(&data_keys, &tag_keys);
        for (name, found, want) in
            [("hmac_data", sent.hmac_data, file.hmac_data), ("hmac_tag", sent.hmac_tag, file.hmac_tag)]
        {
            if found != want {
                log::error!(target: "Service.NFC", "{name} doesn't match");
                return None;
            }
        }
        Some(file)
    }
    /// `None` without the user's keys.
    pub fn encrypt(&self, keys: &Keys) -> Option<RawTag> {
        let (data_keys, tag_keys) = self.derive_keys(keys)?;
        let mut file = *self;
        file.sign(&data_keys, &tag_keys);
        file.crypt(&data_keys);
        Some(file.into_raw())
    }

    fn derive_keys(&self, keys: &Keys) -> Option<(DerivedKeys, DerivedKeys)> {
        let of = |locked| Some(self.derive_key(keys, keys.nfc_secret(locked)?));
        Some((of(false)?, of(true)?))
    }
    fn derive_key(&self, keys: &Keys, secret: &NfcSecret) -> DerivedKeys {
        let mut seed = secret.phrase.clone();
        // The rest of 16 bytes: the counter and zeros.
        let mut start = [0; 16];
        start[..2].copy_from_slice(bytes_of(&self.write_counter));
        seed.extend_from_slice(&start[..16usize.saturating_sub(secret.seed.len())]);
        seed.extend_from_slice(&secret.seed);
        let uid = &bytes_of(self)[UID..UID + 8];
        seed.extend_from_slice(uid);
        seed.extend_from_slice(uid);
        // The keys of the 3DS are for a salt that went through its key slot.
        let mut salt = self.keygen_salt;
        let (key, iv) = (keys.dlp_nfc(true).unwrap_or_default(), keys.nfc_iv().unwrap_or_default());
        aes_ctr(&key, &iv, &mut salt);
        seed.extend_from_slice(&salt);

        let mut stream = [0; 0x40];
        for (counter, out) in stream.chunks_mut(0x20).enumerate() {
            out.copy_from_slice(&hmac(&secret.hmac_key, &[&(counter as u16).to_be_bytes(), &seed]));
        }
        bytemuck::pod_read_unaligned(&stream[..size_of::<DerivedKeys>()])
    }
    /// Encrypts or decrypts, which is the same.
    fn crypt(&mut self, data_keys: &DerivedKeys) {
        aes_ctr(&data_keys.aes_key, &data_keys.aes_iv, &mut bytes_of_mut(self)[SETTINGS..HMAC_TAG]);
    }
    /// Of the decrypted tag. The second hash is made over the first one too, so the order matters.
    fn sign(&mut self, data_keys: &DerivedKeys, tag_keys: &DerivedKeys) {
        self.hmac_tag = hmac(&tag_keys.hmac_key, &[&bytes_of(self)[UID..DYNAMIC_LOCK]]);
        self.hmac_data = hmac(&data_keys.hmac_key, &[&bytes_of(self)[WRITE_COUNTER..DYNAMIC_LOCK]]);
    }

    /// After a change to the settings that is to be seen in `crc`.
    pub fn update_settings_crc(&mut self) {
        increment(&mut self.settings.crc_counter);
        // TODO of the C++: the console reads these 8 bytes from a global; find out what it is.
        self.settings.crc = Be32::new(crc32fast::hash(&[0; 8]));
    }
    /// Over the Mii, and what lies between the id of the application area and the checksum.
    pub fn update_register_info_crc(&mut self) {
        const START: usize = offset_of!(TagFile, application_id_byte);
        const END: usize = offset_of!(TagFile, register_info_crc);
        const _: () = assert!(size_of::<ChecksummedMii>() + END - START == 0x7E);
        let mut crc = crc32fast::Hasher::new();
        crc.update(bytes_of(&self.owner_mii));
        crc.update(&bytes_of(self)[START..END]);
        self.register_info_crc = Be32::new(crc.finalize());
    }
}

/// Up to 0xFFFF, where it stays.
pub fn increment(counter: &mut Be16) {
    *counter = Be16::new(counter.get().saturating_add(1));
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct DerivedKeys {
    aes_key: [u8; 0x10],
    aes_iv: [u8; 0x10],
    hmac_key: [u8; 0x10],
}

fn aes_ctr(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
    ctr::Ctr128BE::<Aes128>::new(key.into(), iv.into()).apply_keystream(data);
}
fn hmac(key: &[u8], parts: &[&[u8]]) -> Hash {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes keys of any length");
    parts.iter().for_each(|part| mac.update(part));
    mac.finalize().into_bytes().into()
}

/// 7 bits for the years since 2000, 4 for the month, 5 for the day.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(transparent)]
pub struct AmiiboDate(pub Be16);

impl AmiiboDate {
    pub fn new(year: u16, month: u8, day: u8) -> Self {
        Self(Be16::new(year.wrapping_sub(2000) << 9 | u16::from(month) << 5 | u16::from(day)))
    }
    pub fn from_days_since_2000(days: u64) -> Self {
        // Years that start in March, so that the day of a leap year comes last ("civil_from_days" by Howard Hinnant).
        let days = days + 730_425;
        let (era, day) = (days / 146_097, days % 146_097);
        let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
        let day = day - (365 * year + year / 4 - year / 100);
        let march_month = (5 * day + 2) / 153;
        let day = day - (153 * march_month + 2) / 5 + 1;
        let month = if march_month < 10 { march_month + 3 } else { march_month - 9 };
        Self::new((year + era * 400 + u64::from(month <= 2)) as u16, month as u8, day as u8)
    }
    /// The first day of 2000 for one that does not exist, such as that of a new tag.
    pub fn to_info(self) -> DateInfo {
        let value = self.0.get();
        let (month, day) = ((value >> 5 & 0xF) as u8, (value & 0x1F) as u8);
        if day == 0 || !(1..=12).contains(&month) {
            return DateInfo { year: 2000, month: 1, day: 1 };
        }
        DateInfo { year: 2000 + (value >> 9), month, day }
    }
}

// What games get. The numbers are little endian if nothing else is said.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct DateInfo {
    pub year: u16,
    pub month: u8,
    pub day: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct TagInfo {
    pub uid_length: u16,
    pub protocol: u8,
    pub tag_type: u8,
    pub uid: Uid,
    /// Of tags that are no amiibo.
    pub extra_data: [u8; 0x21],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct TagInfo2 {
    pub tag: TagInfo,
    pub protocol: u32,
    pub extra_data: [u8; 0x30],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct CommonInfo {
    pub last_write_date: DateInfo,
    pub application_write_counter: u16,
    pub character_id: [u8; 2],
    pub character_variant: u8,
    pub series: u8,
    pub model_number: u16,
    pub amiibo_type: u8,
    pub version: u8,
    pub application_area_size: u16,
    pub padding: [u8; 0x30],
}

/// The C++ has two more bytes of padding, which do not fit into the reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct ModelInfo {
    pub character_id: [u8; 2],
    pub character_variant: u8,
    pub series: u8,
    pub model_number: u16,
    pub amiibo_type: u8,
    pub padding: [u8; 0x2D],
}

/// Without the padding at its end: 11 words in what games read, 10 in what `SetRegisterInfo` takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct RegisterInfo {
    pub mii: ChecksummedMii,
    /// Big endian, as on the tag.
    pub amiibo_name: AmiiboName,
    pub name_end: u16,
    pub flags: u8,
    pub font_region: u8,
    pub creation_date: DateInfo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct AdminInfo {
    pub application_id: Be64,
    pub application_area_id: Be32,
    pub crc_counter: u16,
    pub flags: u8,
    pub tag_type: u8,
    /// 0 for the 3DS, 1 for the Wii U, 0xFF for none and any other.
    pub app_area_version: u8,
    pub padding: [u8; 0x2F],
}

const _: () = {
    assert!(size_of::<TagInfo>() == 0x2C && size_of::<TagInfo2>() == 0x60 && size_of::<CommonInfo>() == 0x40);
    assert!(size_of::<ModelInfo>() == 0x34 && size_of::<AdminInfo>() == 0x40);
    assert!(size_of::<RegisterInfo>() == 0xA8 - 0x2C);
};
