// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-ncch-container`: NCSD, NCCH and ExeFS container, code patches and external mods, SMDH, NCCH and SelfNCCH archives.
//!
//! NCCH and NCSD: headers, ExeFS sections, extended header, RomFS, and overrides from the mods folder.

use crate::layered::RomFsMod;
use crate::romfs::RomFs;
use crate::{LoadError, LoadResult};
use cal3ds_common::files::RandomRead;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Header at 0 or 0x4000 (`NCSD`). Byte views, because the format is unaligned.
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct NcchHeader {
    pub signature: [u8; 0x100],
    pub magic: [u8; 4],
    pub content_size: u32,
    pub partition_id: [u8; 8],
    pub maker_code: [u8; 2],
    pub version: u16,
    pub reserved0: [u8; 4],
    pub program_id: [u8; 8],
    pub reserved1: [u8; 0x10],
    pub logo_hash: [u8; 0x20],
    pub product_code: [u8; 0x10],
    pub exheader_hash: [u8; 0x20],
    pub exheader_size: u32,
    pub reserved2: [u8; 4],
    /// Flag 3 is the second key slot, 4 the platform, 5 the content type, 6 the unit size, 7 crypto.
    pub flags: [u8; 8],
    pub plain_offset: u32,
    pub plain_size: u32,
    pub logo_offset: u32,
    pub logo_size: u32,
    pub exefs_offset: u32,
    pub exefs_size: u32,
    pub exefs_hash_size: u32,
    pub reserved3: [u8; 4],
    pub romfs_offset: u32,
    pub romfs_size: u32,
    pub romfs_hash_size: u32,
    pub reserved4: [u8; 4],
    pub exefs_hash: [u8; 0x20],
    pub romfs_hash: [u8; 0x20],
}
const _: () = assert!(size_of::<NcchHeader>() == 0x200);

/// What the emulator uses of the extended header.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExHeader {
    /// The 0x800 bytes, for `fs:USER` and process creation.
    pub raw: Vec<u8>,
    pub name: String,
    pub compressed_code: bool,
    pub sd_application: bool,
    pub remaster_version: u16,
    /// Address, pages, size of code, read-only data and data.
    pub text: [u32; 3],
    pub rodata: [u32; 3],
    pub data: [u32; 3],
    pub stack_size: u32,
    pub bss_size: u32,
    pub save_data_size: u64,
    pub jump_id: u64,
    pub program_id: u64,
    pub core_version: u32,
    /// L2 cache, 804 MHz.
    pub new_3ds_flags: u8,
    pub new_3ds_mode: u8,
    pub ideal_processor: u8,
    pub system_mode: u8,
    pub priority: u8,
    pub core1_max_cpu: u8,
    pub core1_multi: bool,
    pub ext_save_data_id: u64,
    pub access_info: [u8; 7],
    pub other_attributes: u8,
    pub services: Vec<String>,
    pub resource_limit_category: u8,
    pub kernel_caps: [u32; 28],
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodePatchInfo {
    pub applied: bool,
    pub used_bps: bool,
    pub ips_ranges: Vec<(u32, u32)>,
    pub names: Vec<String>,
}

pub struct Ncch {
    pub header: NcchHeader,
    pub exheader: Option<ExHeader>,
    /// Partition in the file.
    pub offset: u64,
    pub is_ncsd: bool,
    pub path: PathBuf,
    file: Arc<dyn RandomRead>,
}

impl Ncch {
    /// Opens a file, unpacks Z3DS, and finds the partition of an NCSD. Encrypted titles need the keys.
    pub fn open(path: &Path, partition: u32) -> LoadResult<Self> {
        todo!("fs-ncch-container")
    }
    pub fn from_file(file: Arc<dyn RandomRead>, path: PathBuf, partition: u32) -> LoadResult<Self> {
        todo!("fs-ncch-container")
    }
    pub fn program_id(&self) -> u64 {
        u64::from_le_bytes(self.header.program_id)
    }
    /// `.code`, `icon`, `banner` or `logo`, decrypted and unpacked.
    pub fn exefs_section(&self, name: &str) -> LoadResult<Vec<u8>> {
        todo!("fs-ncch-container")
    }
    /// The RomFS, below `mods` if there are any.
    pub fn romfs(&self, mods: Option<&ModSources>) -> LoadResult<Arc<dyn RomFs>> {
        todo!("fs-ncch-container")
    }
    pub fn has_romfs(&self) -> bool {
        self.header.romfs_size != 0
    }
    /// The code patches of the mods folder, in order. One that writes where an earlier one did ([`patch::ips_ranges`])
    /// is left out with a notice, before it changes anything.
    ///
    /// [`patch::ips_ranges`]: crate::patch::ips_ranges
    pub fn patch_code(&self, code: &mut Vec<u8>, mods: &ModSources) -> LoadResult<CodePatchInfo> {
        todo!("fs-ncch-container")
    }
    pub fn is_compressed_file(&self) -> bool {
        todo!("fs-ncch-container")
    }
}

/// Folders that change a title, first to last. `cal3ds-core` builds it from the user's folder, the
/// bundled mods and external mods.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModSources {
    pub romfs: Vec<RomFsMod>,
    /// `code.ips`, `code.bps` or a whole `code.bin`, with a name for the log.
    pub code: Vec<(String, PathBuf)>,
    pub exheader: Option<PathBuf>,
}

pub fn parse_exheader(data: &[u8]) -> Result<ExHeader, LoadError> {
    todo!("fs-ncch-container")
}
/// The LZ of `.code` (backwards).
pub fn decompress_code(data: &[u8]) -> LoadResult<Vec<u8>> {
    todo!("fs-ncch-container")
}
