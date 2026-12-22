// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-archive-base`: Archive, file and directory traits, guest paths, error codes, delay model, host-disk files, save-data archive semantics.
//!
//! What `fs:USER` can open: archives by id, files and directories in them, and how long the console
//! would take for it.

use cal3ds_api::KResult;
use cal3ds_common::bit_fields;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u32)]
pub enum ArchiveId {
    SelfNcch = 0x0000_0003,
    SaveData = 0x0000_0004,
    ExtSaveData = 0x0000_0006,
    SharedExtSaveData = 0x0000_0007,
    SystemSaveData = 0x0000_0008,
    Sdmc = 0x0000_0009,
    SdmcWriteOnly = 0x0000_000A,
    BossExtSaveData = 0x1234_5678,
    NandRw = 0x1234_567D,
    NandRo = 0x1234_567E,
    NandRoW = 0x1234_567F,
    Ncch = 0x2345_678A,
    OtherSaveDataGeneral = 0x5678_90B2,
    OtherSaveDataPermitted = 0x5678_90B4,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u32)]
pub enum MediaType {
    #[default]
    Nand = 0,
    Sdmc = 1,
    GameCard = 2,
}

bit_fields! {
    pub struct Mode: u32 {
        read, set_read: 0, 1;
        write, set_write: 1, 1;
        create, set_create: 2, 1;
    }
}

/// `FileSys::Path`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ArchivePath {
    #[default]
    Invalid,
    Empty,
    Binary(Vec<u8>),
    Char(String),
    Wide(Vec<u16>),
}
impl ArchivePath {
    /// From a command: kind and bytes, with the terminator.
    pub fn from_guest(kind: u32, data: &[u8]) -> Self {
        todo!("fs-archive-base")
    }
    pub fn as_binary(&self) -> Vec<u8> {
        todo!("fs-archive-base")
    }
}
/// UTF-8 text of a path that names a file.
impl std::fmt::Display for ArchivePath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        todo!("fs-archive-base")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct FormatInfo {
    pub total_size: u32,
    pub directories: u32,
    pub files: u32,
    pub duplicate_data: u8,
    pub padding: [u8; 3],
}

/// Directory entry as the guest reads it, 0x228 bytes.
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct DirEntry {
    pub name: [u16; 0x106],
    pub short_name: [u8; 9],
    pub unknown1: u8,
    pub extension: [u8; 4],
    pub unknown2: [u8; 2],
    pub is_directory: u8,
    pub is_hidden: u8,
    pub is_archive: u8,
    pub is_read_only: u8,
    pub size: u64,
}
const _: () = assert!(size_of::<DirEntry>() == 0x228);

/// An open file. Reads may come from a worker thread.
pub trait ArchiveFile: Send + Sync {
    fn read(&self, offset: u64, out: &mut [u8]) -> KResult<usize>;
    fn write(&self, offset: u64, data: &[u8], flush: bool, update_time: bool) -> KResult<usize>;
    fn size(&self) -> u64;
    fn set_size(&self, size: u64) -> bool;
    fn flush(&self) {}
    fn close(&self) {}
    fn delays(&self) -> Delays {
        Delays::DEFAULT
    }
    /// Reads take real time and go to a worker; those that `is_cached` do not.
    fn is_slow(&self) -> bool {
        false
    }
    fn is_cached(&self, offset: u64, len: usize) -> bool {
        false
    }
}
pub trait ArchiveDirectory: Send {
    /// Fills entries from the current position; returns how many.
    fn read(&mut self, out: &mut [DirEntry]) -> usize;
    fn is_slow(&self) -> bool {
        false
    }
}
pub trait Archive: Send + Sync {
    fn name(&self) -> String;
    fn open_file(&self, path: &ArchivePath, mode: Mode, attributes: u32) -> KResult<Box<dyn ArchiveFile>>;
    fn open_directory(&self, path: &ArchivePath) -> KResult<Box<dyn ArchiveDirectory>>;
    fn delete_file(&self, path: &ArchivePath) -> KResult;
    fn rename_file(&self, from: &ArchivePath, to: &ArchivePath) -> KResult;
    fn delete_directory(&self, path: &ArchivePath, recursively: bool) -> KResult;
    fn create_file(&self, path: &ArchivePath, size: u64, attributes: u32) -> KResult;
    fn create_directory(&self, path: &ArchivePath, attributes: u32) -> KResult;
    fn rename_directory(&self, from: &ArchivePath, to: &ArchivePath) -> KResult;
    fn free_bytes(&self) -> u64;
    fn close(&self) {}
    fn control(&self, action: u32, input: &[u8], output: &mut [u8]) -> KResult {
        log::warn!("archive control {action:#x} is not implemented");
        Ok(())
    }
    fn set_secure_value(&self, slot: u32, value: u64, flush: bool) -> KResult {
        Ok(())
    }
    /// Exists, belongs to a game card, value.
    fn secure_value(&self, slot: u32) -> KResult<(bool, bool, u64)> {
        Ok((false, true, 0))
    }
    fn open_delay_ns(&self) -> u64 {
        Delays::DEFAULT.open_ns
    }
    fn is_slow(&self) -> bool {
        false
    }
}
pub trait ArchiveFactory: Send + Sync {
    fn name(&self) -> &'static str;
    fn open(&self, path: &ArchivePath, program_id: u64) -> KResult<Box<dyn Archive>>;
    fn format(&self, path: &ArchivePath, info: &FormatInfo, program_id: u64, buckets: (u32, u32)) -> KResult;
    fn format_info(&self, path: &ArchivePath, program_id: u64) -> KResult<FormatInfo>;
    fn is_slow(&self) -> bool {
        false
    }
}

/// `DelayGenerator`: guest time for opening, and for reading by length.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Delays {
    pub open_ns: u64,
    pub read_ns_per_byte: f64,
    pub read_offset_ns: f64,
    pub read_minimum_ns: u64,
}
impl Delays {
    pub const DEFAULT: Self =
        Self { open_ns: 171_700, read_ns_per_byte: 94.0, read_offset_ns: 582_778.0, read_minimum_ns: 663_124 };
    pub fn read_ns(&self, len: usize) -> u64 {
        ((len as f64 * self.read_ns_per_byte + self.read_offset_ns) as u64).max(self.read_minimum_ns)
    }
}
