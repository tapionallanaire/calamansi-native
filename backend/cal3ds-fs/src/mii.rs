// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `kernel-mii-romfs`: Mii data structures and in-memory RomFS lookup.
//!
//! Mii data, as the selector applet, NFC and the shared page pass it.

/// 0x5C bytes, partly big endian. Accessors come with the unit.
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

impl MiiData {
    pub fn name(&self) -> String {
        todo!("kernel-mii-romfs")
    }
    pub fn author(&self) -> String {
        todo!("kernel-mii-romfs")
    }
    pub fn mii_id(&self) -> u32 {
        todo!("kernel-mii-romfs")
    }
    pub fn system_id(&self) -> u64 {
        todo!("kernel-mii-romfs")
    }
    /// The Mii used when the user picks none.
    pub fn standard() -> Self {
        todo!("kernel-mii-romfs")
    }
}
impl From<MiiData> for ChecksummedMii {
    fn from(data: MiiData) -> Self {
        todo!("kernel-mii-romfs")
    }
}
impl ChecksummedMii {
    pub fn is_valid(&self) -> bool {
        todo!("kernel-mii-romfs")
    }
}
