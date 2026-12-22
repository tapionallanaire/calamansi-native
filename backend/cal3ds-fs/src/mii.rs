// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `kernel-mii-romfs`: Mii data structures and in-memory RomFS lookup.
//!
//! Mii data, as the selector applet, NFC and the shared page pass it.
//!
//! The ids and the checksum are big endian. The words of bit fields are little endian: the C++ declares their `raw` big
//! endian, but reads each field from the little-endian word, and that is the one that gives real values.

use bytemuck::{Pod, bytes_of, pod_read_unaligned};
use cal3ds_common::base::{Be16, Be32, Be64, bit_fields};
use cal3ds_common::math::utf16_until_nul;

/// 0x5C bytes, partly big endian.
/// Reference: <https://github.com/devkitPro/libctru/blob/master/libctru/include/3ds/mii.h>
#[derive(Clone, Copy, Debug, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(transparent)]
pub struct MiiData(pub [u8; 0x5C]);

/// With a CRC-16 (CCITT) in the last two bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct ChecksummedMii {
    pub data: MiiData,
    pub padding: u16,
    pub crc: [u8; 2],
}
const _: () = assert!(size_of::<ChecksummedMii>() == 0x60);

bit_fields! {
    pub struct MiiOptions: u8 {
        allow_copying, set_allow_copying: 0, 1;
        is_private_name, set_is_private_name: 1, 1;
        /// 0 = no lock, 1 = JPN, 2 = USA, 3 = EUR.
        region_lock, set_region_lock: 2, 2;
        /// 0 = JPN, USA and EUR, 1 = CHN, 2 = KOR, 3 = TWN.
        char_set, set_char_set: 4, 2;
    }
}
bit_fields! {
    /// Position in the Mii selector or Mii Maker.
    pub struct MiiPosition: u8 {
        page_index, set_page_index: 0, 4;
        slot_index, set_slot_index: 4, 4;
    }
}
bit_fields! {
    pub struct ConsoleIdentity: u8 {
        /// Maybe padding: always seems to be 0.
        unknown0, set_unknown0: 0, 4;
        /// 1 = Wii, 2 = DSi, 3 = 3DS.
        origin_console, set_origin_console: 4, 3;
    }
}
bit_fields! {
    pub struct MiiDetails: u16 {
        /// 0 = male, 1 = female.
        gender, set_gender: 0, 1;
        birth_month, set_birth_month: 1, 4;
        birth_day, set_birth_day: 5, 5;
        /// Color of the shirt.
        favorite_color, set_favorite_color: 10, 4;
        /// One of the user's ten favorites.
        favorite, set_favorite: 14, 1;
    }
}
bit_fields! {
    pub struct FaceStyle: u8 {
        disable_sharing, set_disable_sharing: 0, 1;
        kind, set_kind: 1, 4;
        skin_color, set_skin_color: 5, 3;
    }
}
bit_fields! {
    pub struct FaceDetails: u8 {
        wrinkles, set_wrinkles: 0, 4;
        makeup, set_makeup: 4, 4;
    }
}
bit_fields! {
    pub struct HairDetails: u8 {
        color, set_color: 0, 3;
        flip, set_flip: 3, 1;
    }
}
bit_fields! {
    pub struct EyeDetails: u32 {
        kind, set_kind: 0, 6;
        color, set_color: 6, 3;
        scale, set_scale: 9, 4;
        aspect, set_aspect: 13, 3;
        rotate, set_rotate: 16, 5;
        x, set_x: 21, 4;
        y, set_y: 25, 5;
    }
}
bit_fields! {
    pub struct EyebrowDetails: u32 {
        style, set_style: 0, 5;
        color, set_color: 5, 3;
        scale, set_scale: 8, 4;
        aspect, set_aspect: 12, 3;
        rotate, set_rotate: 16, 5;
        x, set_x: 21, 4;
        y, set_y: 25, 5;
    }
}
bit_fields! {
    pub struct NoseDetails: u16 {
        kind, set_kind: 0, 5;
        scale, set_scale: 5, 4;
        y, set_y: 9, 5;
    }
}
bit_fields! {
    pub struct MouthDetails: u16 {
        kind, set_kind: 0, 6;
        color, set_color: 6, 3;
        scale, set_scale: 9, 4;
        aspect, set_aspect: 13, 3;
    }
}
bit_fields! {
    pub struct MustacheDetails: u16 {
        mouth_y, set_mouth_y: 0, 5;
        kind, set_kind: 5, 3;
    }
}
bit_fields! {
    pub struct BeardDetails: u16 {
        kind, set_kind: 0, 3;
        color, set_color: 3, 3;
        scale, set_scale: 6, 4;
        y, set_y: 10, 5;
    }
}
bit_fields! {
    pub struct GlassesDetails: u16 {
        kind, set_kind: 0, 4;
        color, set_color: 4, 3;
        scale, set_scale: 7, 4;
        y, set_y: 11, 5;
    }
}
bit_fields! {
    pub struct MoleDetails: u16 {
        kind, set_kind: 0, 1;
        scale, set_scale: 1, 4;
        x, set_x: 5, 5;
        y, set_y: 10, 5;
    }
}

macro_rules! mii_fields {
    ($($(#[$meta:meta])* $get:ident, $set:ident: $at:literal, $ty:ty;)*) => {
        impl MiiData {
            $($(#[$meta])*
            pub fn $get(&self) -> $ty {
                self.read($at)
            }
            pub fn $set(&mut self, value: $ty) {
                self.write($at, value);
            })*
        }
    };
}
mii_fields! {
    /// Always 3?
    version, set_version: 0x00, u8;
    options, set_options: 0x01, MiiOptions;
    position, set_position: 0x02, MiiPosition;
    console_identity, set_console_identity: 0x03, ConsoleIdentity;
    /// MAC address of the console it was made on.
    mac, set_mac: 0x10, [u8; 6];
    details, set_details: 0x18, MiiDetails;
    /// UTF-16. `name` has it as text.
    name_units, set_name_units: 0x1A, [u16; 10];
    height, set_height: 0x2E, u8;
    width, set_width: 0x2F, u8;
    face_style, set_face_style: 0x30, FaceStyle;
    face_details, set_face_details: 0x31, FaceDetails;
    hair_style, set_hair_style: 0x32, u8;
    hair_details, set_hair_details: 0x33, HairDetails;
    eyes, set_eyes: 0x34, EyeDetails;
    eyebrows, set_eyebrows: 0x38, EyebrowDetails;
    nose, set_nose: 0x3C, NoseDetails;
    mouth, set_mouth: 0x3E, MouthDetails;
    mustache, set_mustache: 0x40, MustacheDetails;
    beard, set_beard: 0x42, BeardDetails;
    glasses, set_glasses: 0x44, GlassesDetails;
    mole, set_mole: 0x46, MoleDetails;
    /// UTF-16. `author` has it as text.
    author_units, set_author_units: 0x48, [u16; 10];
}

impl MiiData {
    fn read<T: Pod>(&self, at: usize) -> T {
        pod_read_unaligned(&self.0[at..at + size_of::<T>()])
    }
    fn write<T: Pod>(&mut self, at: usize, value: T) {
        self.0[at..at + size_of::<T>()].copy_from_slice(bytes_of(&value));
    }

    pub fn name(&self) -> String {
        utf16_until_nul(&self.name_units())
    }
    pub fn author(&self) -> String {
        utf16_until_nul(&self.author_units())
    }
    /// 0 in an empty place of the Mii database.
    pub fn mii_id(&self) -> u32 {
        self.read::<Be32>(0x0C).get()
    }
    pub fn set_mii_id(&mut self, id: u32) {
        self.write(0x0C, Be32::new(id));
    }
    /// The console the Mii was made on, which determines its pants.
    pub fn system_id(&self) -> u64 {
        self.read::<Be64>(0x04).get()
    }
    pub fn set_system_id(&mut self, id: u64) {
        self.write(0x04, Be64::new(id));
    }

    /// The Mii used when the user picks none.
    ///
    /// The C++ got it from the Mii picker of system version 11.8.0, by writing the buffer that the picker returned to a
    /// file (`MiiSelector::GetStandardMiiResult`).
    pub fn standard() -> Self {
        let mut mii = Self([0; 0x5C]);
        mii.set_version(3);
        mii.set_position(MiiPosition(0x10));
        mii.set_console_identity(ConsoleIdentity(0x30));
        mii.set_system_id(0xD285_B6B3_00C8_850A);
        mii.set_mii_id(0x9839_1EE4);
        mii.set_mac([0x40, 0xF4, 0x07, 0xB7, 0x37, 0x10]);
        mii.set_name_units(units(b"Citra"));
        mii.set_height(0x40);
        mii.set_width(0x40);
        mii.set_hair_style(0x21);
        mii.set_hair_details(HairDetails(0x01));
        // As in the C++, which writes these words big endian.
        mii.write(0x18, Be16::new(0xA600));
        mii.write(0x34, Be32::new(0x0268_4418));
        mii.write(0x38, Be32::new(0x2634_4614));
        mii.write(0x3C, Be16::new(0x8112));
        mii.write(0x3E, Be16::new(0x1768));
        mii.write(0x40, Be16::new(0x0D00));
        mii.write(0x42, Be16::new(0x0029));
        mii.write(0x44, Be16::new(0x0052));
        mii.write(0x46, Be16::new(0x4850));
        mii.set_author_units(units(b"flTobi"));
        mii
    }
}

/// ASCII as a zero-filled name.
fn units(text: &[u8]) -> [u16; 10] {
    std::array::from_fn(|i| text.get(i).copied().unwrap_or(0).into())
}

impl From<MiiData> for ChecksummedMii {
    fn from(data: MiiData) -> Self {
        let mut mii = Self { data, padding: 0, crc: [0; 2] };
        mii.fix_checksum();
        mii
    }
}
impl ChecksummedMii {
    /// Exchanges the Mii and keeps the padding, which the checksum covers. `from` clears the padding.
    pub fn set_data(&mut self, data: MiiData) {
        self.data = data;
        self.fix_checksum();
    }
    pub fn is_valid(&self) -> bool {
        self.crc == self.checksum()
    }
    /// After a change to `data` or `padding`.
    pub fn fix_checksum(&mut self) {
        self.crc = self.checksum();
    }
    /// See <https://www.3dbrew.org/wiki/Mii#Checksum>.
    fn checksum(&self) -> [u8; 2] {
        crc16(&bytes_of(self)[..0x5E]).to_be_bytes()
    }
}

/// CRC-16 of Mii data and of the Mii database: polynomial 0x1021, starts at 0, not reflected.
pub fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0, |crc, &byte| {
        (0..8).fold(crc ^ u16::from(byte) << 8, |crc, _| crc << 1 ^ if crc & 0x8000 != 0 { 0x1021 } else { 0 })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc16_is_xmodem() {
        assert_eq!(crc16(b""), 0);
        assert_eq!(crc16(b"123456789"), 0x31C3);
    }

    /// The offsets of libctru's `MiiData`, and that no two fields share a byte.
    #[test]
    fn fields_fill_the_structure() {
        let mut mii = MiiData([0; 0x5C]);
        let mut filled = 0;
        let mut check = |mii: &mut MiiData, at: usize, size: usize| {
            assert_eq!(filled, at);
            assert!(mii.0[at..at + size].iter().all(|&byte| byte == 0xFF), "{at:#x}");
            assert!(mii.0[at + size..].iter().all(|&byte| byte == 0), "{at:#x}");
            filled += size;
        };
        macro_rules! each {
            ($($set:ident($value:expr) $at:literal $size:literal;)*) => {$(
                mii.$set($value);
                check(&mut mii, $at, $size);
            )*};
        }
        each! {
            set_version(!0) 0x00 1;
            set_options(MiiOptions(!0)) 0x01 1;
            set_position(MiiPosition(!0)) 0x02 1;
            set_console_identity(ConsoleIdentity(!0)) 0x03 1;
            set_system_id(!0) 0x04 8;
            set_mii_id(!0) 0x0C 4;
            set_mac([!0; 6]) 0x10 6;
        }
        mii.0[0x16..0x18].fill(!0); // padding
        check(&mut mii, 0x16, 2);
        each! {
            set_details(MiiDetails(!0)) 0x18 2;
            set_name_units([!0; 10]) 0x1A 20;
            set_height(!0) 0x2E 1;
            set_width(!0) 0x2F 1;
            set_face_style(FaceStyle(!0)) 0x30 1;
            set_face_details(FaceDetails(!0)) 0x31 1;
            set_hair_style(!0) 0x32 1;
            set_hair_details(HairDetails(!0)) 0x33 1;
            set_eyes(EyeDetails(!0)) 0x34 4;
            set_eyebrows(EyebrowDetails(!0)) 0x38 4;
            set_nose(NoseDetails(!0)) 0x3C 2;
            set_mouth(MouthDetails(!0)) 0x3E 2;
            set_mustache(MustacheDetails(!0)) 0x40 2;
            set_beard(BeardDetails(!0)) 0x42 2;
            set_glasses(GlassesDetails(!0)) 0x44 2;
            set_mole(MoleDetails(!0)) 0x46 2;
            set_author_units([!0; 10]) 0x48 20;
        }
        assert_eq!(filled, 0x5C);
    }

    #[test]
    fn standard_mii_has_the_bytes_of_the_console() {
        const EXPECTED: [u8; 0x60] = *b"\x03\x00\x10\x30\xD2\x85\xB6\xB3\x00\xC8\x85\x0A\x98\x39\x1E\xE4\
            \x40\xF4\x07\xB7\x37\x10\x00\x00\xA6\x00C\0i\0t\0r\0a\0\0\0\0\0\0\0\0\0\0\0\x40\x40\
            \x00\x00\x21\x01\x02\x68\x44\x18\x26\x34\x46\x14\x81\x12\x17\x68\x0D\x00\x00\x29\x00\x52\x48\x50\
            f\0l\0T\0o\0b\0i\0\0\0\0\0\0\0\0\0\0\0\x05\x6C";
        let mii = ChecksummedMii::from(MiiData::standard());
        assert_eq!(bytes_of(&mii), EXPECTED);
        assert!(mii.is_valid());
    }

    /// The face every new Mii starts with. Read big endian, the fields would be out of range.
    #[test]
    fn standard_mii_has_the_default_face() {
        let mii = MiiData::standard();
        assert_eq!((mii.system_id(), mii.mii_id()), (0xD285_B6B3_00C8_850A, 0x9839_1EE4));
        assert_eq!((mii.name(), mii.author()), ("Citra".into(), "flTobi".into()));
        assert_eq!((mii.position().page_index(), mii.position().slot_index()), (0, 1));
        assert_eq!(mii.console_identity().origin_console(), 3);
        let details = mii.details();
        assert_eq!((details.gender(), details.birth_month(), details.birth_day()), (0, 3, 5));
        let eyes = mii.eyes();
        assert_eq!((eyes.kind(), eyes.color(), eyes.scale(), eyes.aspect()), (2, 0, 4, 3));
        assert_eq!((eyes.rotate(), eyes.x(), eyes.y()), (4, 2, 12));
        let eyebrows = mii.eyebrows();
        assert_eq!((eyebrows.style(), eyebrows.color(), eyebrows.scale(), eyebrows.aspect()), (6, 1, 4, 3));
        assert_eq!((eyebrows.rotate(), eyebrows.x(), eyebrows.y()), (6, 2, 10));
        assert_eq!((mii.nose().kind(), mii.nose().scale(), mii.nose().y()), (1, 4, 9));
        let mouth = mii.mouth();
        assert_eq!((mouth.kind(), mouth.color(), mouth.scale(), mouth.aspect()), (23, 0, 4, 3));
        assert_eq!((mii.mustache().mouth_y(), mii.mustache().kind()), (13, 0));
        assert_eq!((mii.beard().kind(), mii.beard().scale(), mii.beard().y()), (0, 4, 10));
        assert_eq!((mii.glasses().kind(), mii.glasses().scale(), mii.glasses().y()), (0, 4, 10));
        assert_eq!((mii.mole().kind(), mii.mole().scale(), mii.mole().x(), mii.mole().y()), (0, 4, 2, 20));
        assert_eq!(mii.name_units(), units(b"Citra"));
        assert_eq!(mii.author_units(), units(b"flTobi"));
    }

    #[test]
    fn the_checksum_covers_every_byte_and_the_padding() {
        let mii = ChecksummedMii::from(MiiData::standard());
        for at in 0..0x60 {
            let mut changed = mii;
            bytemuck::bytes_of_mut(&mut changed)[at] ^= 0x10;
            assert!(!changed.is_valid(), "{at:#x}");
        }
        // `SetMiiData` keeps the padding, the assignment clears it.
        let mut padded = ChecksummedMii { padding: 0x1234, ..mii };
        padded.set_data(mii.data);
        assert!(padded.is_valid());
        assert_eq!(padded.padding, 0x1234);
        assert_ne!(padded.crc, mii.crc);
    }
}
