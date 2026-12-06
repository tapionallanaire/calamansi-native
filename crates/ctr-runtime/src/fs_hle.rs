//! Horizon OS `fs:USER` + RomFS (IVFC Level 3) + SaveData/SDMC HLE (`calamansi-3ds-rs`).
//!
//! Implements Horizon OS `fs:USER` archives, NCCH/IVFC RomFS access, and host save storage.

use ctr_recomp::ncch::CtrDumpInfo;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const RESULT_SUCCESS: u32 = 0;
/// `FileSys::ResultFileNotFound` (`0xC8804470`, ErrCodes::FileNotFound = 112) — exact SaveData missing file code!
pub const RESULT_FILE_NOT_FOUND: u32 = 0xC880_4470;
/// `FileSys::ResultNotFound` (`0xC8804478`, ErrCodes::NotFound = 120)
pub const RESULT_NOT_FOUND: u32 = 0xC880_4478;
/// `FileSys::ResultNotFoundInvalidState` (`0xC8A04478`) — returned when ExtSaveData does not exist yet
pub const RESULT_NOT_FOUND_INVALID_STATE: u32 = 0xC8A0_4478;
/// `FileSys::ResultInvalidPath` (`0xE0E046BE`)
pub const RESULT_INVALID_PATH: u32 = 0xE0E0_46BE;
/// `FileSys::ResultAlreadyExists` (`0xC82044BE`)
pub const RESULT_ALREADY_EXISTS: u32 = 0xC820_44BE;
/// `FileSys::ResultNotFormatted` (`0xC8A04554`, ErrCodes::NotFormatted = 340, InvalidState)
pub const RESULT_NOT_FORMATTED: u32 = 0xC8A0_4554;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    SelfNcch,
    SaveData,
    ExtSaveData,
    SharedExtSaveData,
    SystemSaveData,
    Sdmc,
    Ncch(u64),
    Unknown(u32),
}

impl ArchiveKind {
    pub fn from_id(id: u32) -> Self {
        match id {
            0x0000_0003 => Self::SelfNcch,
            0x0000_0004 => Self::SaveData,
            0x0000_0006 => Self::ExtSaveData,
            0x0000_0007 => Self::SharedExtSaveData,
            0x0000_0008 => Self::SystemSaveData,
            0x0000_0009 | 0x0000_000A => Self::Sdmc,
            0x2345_678A => Self::Ncch(0),
            other => Self::Unknown(other),
        }
    }
}

/// LowPathType values for Horizon OS FS archives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LowPathType {
    Invalid = 0,
    Empty = 1,
    Binary = 2,
    Char = 3,
    Wchar = 4,
}

impl LowPathType {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Empty,
            2 => Self::Binary,
            3 => Self::Char,
            4 => Self::Wchar,
            _ => Self::Invalid,
        }
    }
}

pub enum OpenFileBackend {
    /// Direct slice inside the `.cci`/`.3ds`/`.cxi` image (e.g. RomFS Level 3).
    RomSlice {
        file: File,
        base_offset: u64,
        size: u64,
    },
    /// In-memory read-only bytes (e.g. ExeFS `icon`/`banner`, or synthetic empty RomFS fallback).
    Memory(Vec<u8>),
    /// Host file inside `save_dir` / `sdmc` for SaveData / ExtSaveData / SDMC.
    HostFile {
        path: PathBuf,
        file: File,
    },
}

impl OpenFileBackend {
    pub fn read_at(&mut self, offset: u64, len: usize) -> Vec<u8> {
        let clamped = len.min(16 * 1024 * 1024);
        match self {
            Self::RomSlice {
                file,
                base_offset,
                size,
            } => {
                if offset >= *size {
                    return Vec::new();
                }
                let avail = (*size - offset).min(clamped as u64) as usize;
                let mut buf = vec![0u8; avail];
                if file.seek(SeekFrom::Start(*base_offset + offset)).is_ok() {
                    let n = file.read(&mut buf).unwrap_or(0);
                    buf.truncate(n);
                    buf
                } else {
                    Vec::new()
                }
            }
            Self::Memory(bytes) => {
                let start = (offset as usize).min(bytes.len());
                let end = start.saturating_add(clamped).min(bytes.len());
                bytes[start..end].to_vec()
            }
            Self::HostFile { file, .. } => {
                let mut buf = vec![0u8; clamped];
                if file.seek(SeekFrom::Start(offset)).is_ok() {
                    let n = file.read(&mut buf).unwrap_or(0);
                    buf.truncate(n);
                    buf
                } else {
                    Vec::new()
                }
            }
        }
    }

    pub fn write_at(&mut self, offset: u64, data: &[u8]) -> usize {
        match self {
            Self::HostFile { file, .. } => {
                if file.seek(SeekFrom::Start(offset)).is_ok() {
                    file.write(data).unwrap_or(0)
                } else {
                    0
                }
            }
            _ => 0,
        }
    }

    pub fn get_size(&mut self) -> u64 {
        match self {
            Self::RomSlice { size, .. } => *size,
            Self::Memory(bytes) => bytes.len() as u64,
            Self::HostFile { file, .. } => file.metadata().map(|m| m.len()).unwrap_or(0),
        }
    }

    pub fn set_size(&mut self, new_size: u64) -> bool {
        match self {
            Self::HostFile { file, .. } => file.set_len(new_size).is_ok(),
            _ => false,
        }
    }

    pub fn open_subfile(&self, sub_offset: u64, sub_size: u64) -> Option<Self> {
        match self {
            Self::RomSlice {
                file,
                base_offset,
                size,
            } => {
                if sub_offset > *size {
                    return None;
                }
                let avail = (*size - sub_offset).min(sub_size);
                let cloned = file.try_clone().ok()?;
                Some(Self::RomSlice {
                    file: cloned,
                    base_offset: base_offset.saturating_add(sub_offset),
                    size: avail,
                })
            }
            Self::Memory(bytes) => {
                let start = (sub_offset as usize).min(bytes.len());
                let end = start.saturating_add(sub_size as usize).min(bytes.len());
                Some(Self::Memory(bytes[start..end].to_vec()))
            }
            Self::HostFile { path, .. } => {
                let f = File::open(path).ok()?;
                let total = f.metadata().map(|m| m.len()).unwrap_or(0);
                let avail = total.saturating_sub(sub_offset).min(sub_size);
                Some(Self::RomSlice {
                    file: f,
                    base_offset: sub_offset,
                    size: avail,
                })
            }
        }
    }

    pub fn open_link(&self) -> Option<Self> {
        match self {
            Self::RomSlice {
                file,
                base_offset,
                size,
            } => Some(Self::RomSlice {
                file: file.try_clone().ok()?,
                base_offset: *base_offset,
                size: *size,
            }),
            Self::Memory(bytes) => Some(Self::Memory(bytes.clone())),
            Self::HostFile { path, .. } => {
                let file = OpenOptions::new().read(true).write(true).open(path).ok()?;
                Some(Self::HostFile {
                    path: path.clone(),
                    file,
                })
            }
        }
    }
}

pub struct OpenDirectoryState {
    pub entries: Vec<(String, bool, u64)>, // (name, is_dir, size)
    pub cursor: usize,
}

pub struct FsHle {
    pub rom_path: Option<PathBuf>,
    pub romfs_level3_offset: u64,
    pub romfs_level3_size: u64,
    pub exefs_sections: HashMap<String, Vec<u8>>,
    pub save_root: PathBuf,
    pub user_dir: PathBuf,
    pub title_id: u64,
    next_archive_handle: u64,
    pub open_archives: HashMap<u64, ArchiveKind>,
    pub open_files: HashMap<u32, OpenFileBackend>,
    pub open_dirs: HashMap<u32, OpenDirectoryState>,
}

impl FsHle {
    pub fn new() -> Self {
        Self {
            rom_path: None,
            romfs_level3_offset: 0,
            romfs_level3_size: 0,
            exefs_sections: HashMap::new(),
            save_root: std::env::temp_dir().join("calamansi_3ds_save"),
            user_dir: PathBuf::from("/sdcard/calamansi"),
            title_id: 0,
            next_archive_handle: 1,
            open_archives: HashMap::new(),
            open_files: HashMap::new(),
            open_dirs: HashMap::new(),
        }
    }

    pub fn attach_app(&mut self, rom_path: &Path, app: &CtrDumpInfo, save_dir: &Path) {
        self.rom_path = Some(rom_path.to_path_buf());
        self.exefs_sections.clear();
        self.title_id = app.title_id;
        self.save_root = save_dir.join(format!("{:016X}", app.title_id));

        // Locate IVFC Level 3 inside NCCH RomFS.
        self.romfs_level3_offset = 0;
        self.romfs_level3_size = 0;
        if app.romfs_offset > 0 && app.romfs_size > 0x1000 {
            if let Ok(mut f) = File::open(rom_path) {
                let file_len = f.metadata().map(|m| m.len()).unwrap_or(0);
                // Check if the full RomFS is present in this image
                if app.romfs_offset + 0x1000 < file_len {
                    let mut ivfc = [0u8; 0x60];
                    if f.seek(SeekFrom::Start(app.romfs_offset)).is_ok()
                        && f.read_exact(&mut ivfc).is_ok()
                        && &ivfc[0..4] == b"IVFC"
                    {
                        // Standard 3DS NCCH IVFC: Level 3 begins at romfs_offset + 0x1000
                        // (`romfs_offset = ncch.romfs_offset * 0x200 + 0x1000`)
                        self.romfs_level3_offset = app.romfs_offset + 0x1000;
                        let max_avail = file_len.saturating_sub(self.romfs_level3_offset);
                        self.romfs_level3_size = (app.romfs_size - 0x1000).min(max_avail);
                    } else {
                        self.romfs_level3_offset = app.romfs_offset + 0x1000;
                        self.romfs_level3_size =
                            (app.romfs_size - 0x1000).min(file_len.saturating_sub(self.romfs_level3_offset));
                    }
                }
            }
        }
    }

    pub fn open_archive(&mut self, archive_id: u32) -> Result<u64, u32> {
        let kind = ArchiveKind::from_id(archive_id);
        match kind {
            ArchiveKind::SaveData => {
                // Unformatted SaveData returns ResultNotFormatted so games format & provision
                // initial save files.
                let save_dir = self.save_root.join("savedata");
                if !save_dir.is_dir() {
                    return Err(RESULT_NOT_FORMATTED);
                }
            }
            ArchiveKind::ExtSaveData => {
                // Match Horizon OS: do NOT auto-create ExtSaveData on OpenArchive!
                // If the title has not created extdata yet, return ResultNotFoundInvalidState so the
                // game cleanly calls CreateExtSaveData instead of thinking empty extdata is corrupted.
                let ext_dir = self.save_root.join("extdata");
                if !ext_dir.is_dir() {
                    return Err(RESULT_NOT_FOUND_INVALID_STATE);
                }
            }
            _ => {}
        }
        let h = self.next_archive_handle;
        self.next_archive_handle += 1;
        self.open_archives.insert(h, kind);
        Ok(h)
    }

    pub fn is_save_data_formatted(&self) -> bool {
        self.save_root.join("savedata").is_dir()
    }

    pub fn create_ext_save_data(&mut self) -> u32 {
        let ext_dir = self.save_root.join("extdata");
        if fs::create_dir_all(&ext_dir).is_ok() {
            RESULT_SUCCESS
        } else {
            RESULT_NOT_FOUND_INVALID_STATE
        }
    }

    pub fn close_archive(&mut self, handle: u64) {
        self.open_archives.remove(&handle);
    }

    pub fn decode_path(path_type: LowPathType, raw: &[u8]) -> String {
        match path_type {
            LowPathType::Char => {
                let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                String::from_utf8_lossy(&raw[..end]).into_owned()
            }
            LowPathType::Wchar => {
                let units: Vec<u16> = raw
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .take_while(|&u| u != 0)
                    .collect();
                String::from_utf16_lossy(&units)
            }
            _ => String::new(),
        }
    }

    fn resolve_host_path(&self, kind: ArchiveKind, rel: &str) -> PathBuf {
        let sub = match kind {
            ArchiveKind::SaveData => "savedata",
            ArchiveKind::ExtSaveData => "extdata",
            ArchiveKind::SharedExtSaveData => "shared_extdata",
            ArchiveKind::SystemSaveData => "sysdata",
            ArchiveKind::Sdmc => "sdmc",
            _ => "other",
        };
        let mut p = self.save_root.join(sub);
        for seg in rel.split(['/', '\\']) {
            if !seg.is_empty() && seg != "." && seg != ".." {
                p.push(seg);
            }
        }
        p
    }

    /// Open a file inside `kind` (SelfNCCH RomFS/ExeFS or host save archives).
    pub fn open_file(
        &mut self,
        kind: ArchiveKind,
        path_type: LowPathType,
        raw_path: &[u8],
        mode: u32,
    ) -> Result<OpenFileBackend, u32> {
        match kind {
            ArchiveKind::SelfNcch => {
                if path_type != LowPathType::Binary || raw_path.len() < 4 {
                    return Err(RESULT_INVALID_PATH);
                }
                let self_type = u32::from_le_bytes(raw_path[0..4].try_into().unwrap_or([0; 4]));
                match self_type {
                    0 => {
                        // RomFS
                        if let Some(ref rom_path) = self.rom_path {
                            if self.romfs_level3_size > 0 {
                                if let Ok(file) = File::open(rom_path) {
                                    return Ok(OpenFileBackend::RomSlice {
                                        file,
                                        base_offset: self.romfs_level3_offset,
                                        size: self.romfs_level3_size,
                                    });
                                }
                            }
                        }
                        Err(RESULT_NOT_FOUND)
                    }
                    2 => {
                        // ExeFS section (8-byte name at raw_path[4..12])
                        let name_bytes = raw_path.get(4..12).unwrap_or(&[]);
                        let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(name_bytes.len());
                        let name = String::from_utf8_lossy(&name_bytes[..end]).into_owned();
                        if let Some(bytes) = self.exefs_sections.get(&name) {
                            Ok(OpenFileBackend::Memory(bytes.clone()))
                        } else {
                            Err(RESULT_NOT_FOUND)
                        }
                    }
                    5 => {
                        // UpdateRomFS -> no update patch installed
                        Err(RESULT_NOT_FOUND)
                    }
                    _ => Err(RESULT_NOT_FOUND),
                }
            }
            ArchiveKind::SaveData
            | ArchiveKind::ExtSaveData
            | ArchiveKind::SharedExtSaveData
            | ArchiveKind::SystemSaveData
            | ArchiveKind::Sdmc => {
                let rel = Self::decode_path(path_type, raw_path);
                let host_path = self.resolve_host_path(kind, &rel);
                let create = (mode & 0x04) != 0;
                let write = (mode & 0x02) != 0 || create;
                if create {
                    if let Some(parent) = host_path.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                }
                let mut opts = OpenOptions::new();
                opts.read(true);
                if write {
                    opts.write(true);
                }
                if create {
                    opts.create(true);
                }
                match opts.open(&host_path) {
                    Ok(file) => Ok(OpenFileBackend::HostFile {
                        path: host_path,
                        file,
                    }),
                    Err(_) => Err(RESULT_FILE_NOT_FOUND),
                }
            }
            ArchiveKind::Ncch(ncch_tid) => {
                // First try real NAND shared data archives (`0004009b/00010202`, `0004009b/00010402`,
                // `000400db/00010302`, etc.) from `<user_dir>/nand/...` or `/sdcard/calamansi/nand/...`!
                if ncch_tid != 0 {
                    let hi = format!("{:08x}", (ncch_tid >> 32) as u32);
                    let lo = format!("{:08x}", (ncch_tid & 0xFFFF_FFFF) as u32);
                    let roots = [
                        self.user_dir.clone(),
                        PathBuf::from("/sdcard/calamansi-native"),
                        PathBuf::from("/sdcard/calamansi"),
                        PathBuf::from("/sdcard/citra-emu"),
                        PathBuf::from("/storage/emulated/0/citra-emu"),
                        PathBuf::from("/sdcard/azahar"),
                    ];
                    for root in roots {
                        let content_dir = root
                            .join("nand")
                            .join("00000000000000000000000000000000")
                            .join("title")
                            .join(&hi)
                            .join(&lo)
                            .join("content");
                        if let Ok(entries) = fs::read_dir(&content_dir) {
                            for e in entries.flatten() {
                                let p = e.path();
                                let fname = e.file_name().to_string_lossy().to_ascii_lowercase();
                                if p.is_file() && fname.ends_with(".app.romfs") {
                                    if let Ok(f) = File::open(&p) {
                                        let size = f.metadata().map(|m| m.len()).unwrap_or(0);
                                        if size > 0 {
                                            return Ok(OpenFileBackend::RomSlice {
                                                file: f,
                                                base_offset: 0,
                                                size,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                // Fallback minimal valid empty RomFS when NAND shared archive isn't present on disk
                let mut romfs = vec![0u8; 0x80];
                romfs[0x00..0x04].copy_from_slice(&0x28u32.to_le_bytes()); // header size
                romfs[0x04..0x08].copy_from_slice(&0x28u32.to_le_bytes()); // dir hash offset
                romfs[0x08..0x0C].copy_from_slice(&4u32.to_le_bytes());    // dir hash len
                romfs[0x0C..0x10].copy_from_slice(&0x2Cu32.to_le_bytes()); // dir meta offset
                romfs[0x10..0x14].copy_from_slice(&0x18u32.to_le_bytes()); // dir meta len
                romfs[0x14..0x18].copy_from_slice(&0x44u32.to_le_bytes()); // file hash offset
                romfs[0x18..0x1C].copy_from_slice(&4u32.to_le_bytes());    // file hash len
                romfs[0x1C..0x20].copy_from_slice(&0x48u32.to_le_bytes()); // file meta offset
                romfs[0x20..0x24].copy_from_slice(&0u32.to_le_bytes());    // file meta len
                romfs[0x24..0x28].copy_from_slice(&0x50u32.to_le_bytes()); // file data offset
                // Root dir hash bucket = 0 (root dir at offset 0)
                romfs[0x28..0x2C].copy_from_slice(&0u32.to_le_bytes());
                // Root dir metadata (parent=0, sibling=FFFF_FFFF, child_dir=FFFF_FFFF, child_file=FFFF_FFFF, hash_next=FFFF_FFFF, name_len=0)
                romfs[0x2C..0x30].copy_from_slice(&0u32.to_le_bytes());
                romfs[0x30..0x34].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                romfs[0x34..0x38].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                romfs[0x38..0x3C].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                romfs[0x3C..0x40].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                romfs[0x40..0x44].copy_from_slice(&0u32.to_le_bytes());
                // Empty file hash bucket = FFFF_FFFF
                romfs[0x44..0x48].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                Ok(OpenFileBackend::Memory(romfs))
            }
            ArchiveKind::Unknown(_) => Err(RESULT_NOT_FOUND),
        }
    }

    pub fn create_file(&mut self, kind: ArchiveKind, path_type: LowPathType, raw_path: &[u8], size: u64) -> u32 {
        let rel = Self::decode_path(path_type, raw_path);
        let host_path = self.resolve_host_path(kind, &rel);
        if let Some(parent) = host_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(f) = OpenOptions::new().write(true).create(true).truncate(true).open(&host_path) {
            let _ = f.set_len(size);
            RESULT_SUCCESS
        } else {
            RESULT_INVALID_PATH
        }
    }

    pub fn delete_file(&mut self, kind: ArchiveKind, path_type: LowPathType, raw_path: &[u8]) -> u32 {
        let rel = Self::decode_path(path_type, raw_path);
        let host_path = self.resolve_host_path(kind, &rel);
        if host_path.is_file() {
            let _ = fs::remove_file(&host_path);
            RESULT_SUCCESS
        } else {
            RESULT_FILE_NOT_FOUND
        }
    }

    pub fn rename_file(
        &mut self,
        src_kind: ArchiveKind,
        src_type: LowPathType,
        src_raw: &[u8],
        dst_kind: ArchiveKind,
        dst_type: LowPathType,
        dst_raw: &[u8],
    ) -> u32 {
        let src_path = self.resolve_host_path(src_kind, &Self::decode_path(src_type, src_raw));
        let dst_path = self.resolve_host_path(dst_kind, &Self::decode_path(dst_type, dst_raw));
        if let Some(parent) = dst_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if fs::rename(&src_path, &dst_path).is_ok() {
            RESULT_SUCCESS
        } else {
            RESULT_FILE_NOT_FOUND
        }
    }

    pub fn delete_dir(&mut self, kind: ArchiveKind, path_type: LowPathType, raw_path: &[u8], recursive: bool) -> u32 {
        let rel = Self::decode_path(path_type, raw_path);
        let host_path = self.resolve_host_path(kind, &rel);
        let ok = if recursive {
            fs::remove_dir_all(&host_path).is_ok()
        } else {
            fs::remove_dir(&host_path).is_ok()
        };
        if ok { RESULT_SUCCESS } else { RESULT_FILE_NOT_FOUND }
    }

    pub fn format_save_data(&mut self) -> u32 {
        let save_dir = self.save_root.join("savedata");
        let _ = fs::remove_dir_all(&save_dir);
        let _ = fs::create_dir_all(&save_dir);
        RESULT_SUCCESS
    }

    pub fn create_dir(&mut self, kind: ArchiveKind, path_type: LowPathType, raw_path: &[u8]) -> u32 {
        let rel = Self::decode_path(path_type, raw_path);
        let host_path = self.resolve_host_path(kind, &rel);
        if fs::create_dir_all(&host_path).is_ok() {
            RESULT_SUCCESS
        } else {
            RESULT_INVALID_PATH
        }
    }

    pub fn open_dir(&mut self, kind: ArchiveKind, path_type: LowPathType, raw_path: &[u8]) -> Result<OpenDirectoryState, u32> {
        let rel = Self::decode_path(path_type, raw_path);
        let host_path = self.resolve_host_path(kind, &rel);
        let is_root = rel.trim_matches(['/', '\\']).is_empty();
        if is_root {
            let _ = fs::create_dir_all(&host_path);
        } else if !host_path.is_dir() {
            return Err(RESULT_NOT_FOUND);
        }
        let mut entries = Vec::new();
        if let Ok(rd) = fs::read_dir(&host_path) {
            for ent in rd.flatten() {
                let name = ent.file_name().to_string_lossy().into_owned();
                let meta = ent.metadata().ok();
                let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
                let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                entries.push((name, is_dir, size));
            }
        }
        Ok(OpenDirectoryState { entries, cursor: 0 })
    }
}

impl Default for FsHle {
    fn default() -> Self {
        Self::new()
    }
}
