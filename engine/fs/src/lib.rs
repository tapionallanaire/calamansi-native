//! ROM container parsing, NCSD cartridge images, CIA archives, NCCH partitions, ExeFS,
//! RomFS and the BLZ compression the CTR SDK applies to .code

pub mod cia;
pub mod data_archive;
pub mod dlp;
pub mod exefs;
pub mod layered;
pub mod lz77;
pub mod ncch;
pub mod ncsd;
pub mod patch;
mod reader;
pub mod romfs;
pub mod romfs_build;
pub mod smdh;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use memmap2::Mmap;

pub use cia::{version_name, Cia, Content, TitleKind};
pub use exefs::ExeFs;
pub use ncch::{CodeSetInfo, ExHeader, MemoryType, NcchHeader, SystemMode};
pub use ncsd::Ncsd;
pub use romfs::RomFs;

#[derive(Debug, thiserror::Error)]
pub enum FsError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    #[error("bad magic at 0x{offset:X}: expected {expected:?}, got {got:?}")]
    BadMagic {
        expected: [u8; 4],
        got: [u8; 4],
        offset: usize,
    },

    #[error("read past end of data: offset 0x{offset:X} in a {len}-byte region")]
    Truncated { offset: usize, len: usize },

    #[error("unrecognized ROM format")]
    UnknownFormat,

    #[error("cartridge has no executable partition")]
    NoExecutablePartition,

    #[error("this NCCH is encrypted (crypto method 0x{0:02X}); Zakuro needs a decrypted dump")]
    Encrypted(u8),

    #[error("this .cia is encrypted; Zakuro needs a decrypted one")]
    EncryptedCia,

    #[error("this .cia is {0}, not a game")]
    NotAGame(&'static str),

    #[error("malformed CIA: {0}")]
    BadCia(&'static str),

    #[error("the RomFS can't be read, the dump is still partly encrypted or damaged: {0}")]
    UnreadableRomFs(String),

    #[error("ExeFS has no .code section")]
    NoCode,

    #[error("malformed BLZ stream: {0}")]
    BadLz77(&'static str),

    #[error("malformed LZ11 stream: {0}")]
    BadLz11(&'static str),

    #[error("malformed RomFS: {0}")]
    BadRomFs(&'static str),

    #[error("malformed RomFS: {problem} (entry 0x{offset:X})")]
    BadRomFsEntry { problem: &'static str, offset: u32 },

    #[error("path not found in RomFS: {0}")]
    PathNotFound(String),

    #[error("malformed patch: {0}")]
    BadPatch(&'static str),

    #[error("the patch is for another version of the file")]
    PatchMismatch,

    /// a mod that can't be laid over the game whole, which refuses the
    /// launch, as Luma3DS does, rather than running half of it.
    #[error("the mod file {} can't be used ({why}). Turn that mod off or replace it.", file.display())]
    ModFile { file: PathBuf, why: String },
}

impl FsError {
    /// the mod file file, which can't be used for why.
    pub fn bad_mod(file: &Path, why: impl Into<String>) -> FsError {
        FsError::ModFile { file: file.to_path_buf(), why: why.into() }
    }

    /// this error, said of the mod file it came from. one that already names
    /// its mod file stays as it is.
    pub fn in_mod(self, file: &Path) -> FsError {
        match self {
            FsError::ModFile { .. } => self,
            why => FsError::bad_mod(file, why.to_string()),
        }
    }
}

/// a memory mapped ROM file, games are up to 4 GiB so nothing gets read eagerly
pub struct RomImage {
    path: PathBuf,
    map: Mmap,
}

impl std::fmt::Debug for RomImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RomImage").field("path", &self.path).field("len", &self.map.len()).finish()
    }
}

impl RomImage {
    pub fn open(path: impl AsRef<Path>) -> Result<RomImage, FsError> {
        let path = path.as_ref().to_path_buf();
        let file = std::fs::File::open(&path)?;
        RomImage::from_file(file, path)
    }

    /// an open file, for one that can't be opened by its path (a document
    /// Android's file picker gave), path is only what it is called.
    pub fn from_file(file: std::fs::File, path: PathBuf) -> Result<RomImage, FsError> {
        // SAFETY: the ROM is a regular file we only ever read.
        let map = unsafe { Mmap::map(&file)? };
        Ok(RomImage { path, map })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn data(&self) -> &[u8] {
        &self.map
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// a loaded title, the executable NCCH of a cartridge, w/ its headers parsed and its filesystems located
pub struct Title {
    image: Arc<RomImage>,
    /// offset of the CXI in the image
    ncch_offset: u64,
    pub ncch: NcchHeader,
    pub exheader: ExHeader,
    pub exefs: ExeFs,
    exefs_offset: u64,
    pub romfs: Option<RomFs>,
    /// the RomFS w/ mods over it, when there are any
    pub layered: Option<std::sync::Arc<layered::Layered>>,
    /// the update installed for it, whose code and exheader it runs
    update: Option<Box<Update>>,
}

/// a game's update, the code, exheader and data that replace the game's own, from the update's CIA
pub struct Update {
    pub title: Title,
    pub title_id: u64,
    pub version: u16,
}

impl Update {
    pub fn load(path: impl AsRef<Path>) -> Result<Update, FsError> {
        let image = Arc::new(RomImage::open(path)?);
        if !Cia::detect(image.data()) {
            return Err(FsError::BadCia("an update comes as a CIA"));
        }
        let cia = Cia::read(image.data())?;
        if cia.kind() != TitleKind::Update {
            return Err(FsError::BadCia("it is not an update"));
        }
        let content = cia.content(0).ok_or(FsError::NoExecutablePartition)?;
        let offset = content.offset.ok_or(FsError::NoExecutablePartition)?;
        if content.encrypted() {
            return Err(FsError::EncryptedCia);
        }
        let title = Title::from_image(image, offset)?;
        Ok(Update { title, title_id: cia.title_id, version: cia.version })
    }
}

/// downloadable content from its CIA, contents of data a game opens by index, each an NCCH w/ a RomFS
pub struct Dlc {
    image: Arc<RomImage>,
    pub title_id: u64,
    pub version: u16,
    /// every content its TMD lists, the ones the file holds w/ a place
    pub contents: Vec<Content>,
}

impl Dlc {
    pub fn load(path: impl AsRef<Path>) -> Result<Dlc, FsError> {
        Dlc::from_rom(RomImage::open(path)?)
    }

    pub fn from_rom(image: RomImage) -> Result<Dlc, FsError> {
        let image = Arc::new(image);
        if !Cia::detect(image.data()) {
            return Err(FsError::BadCia("DLC comes as a CIA"));
        }
        let cia = Cia::read(image.data())?;
        if cia.kind() != TitleKind::Dlc {
            return Err(FsError::BadCia("it is not DLC"));
        }
        if cia.contents.iter().any(|content| content.offset.is_some() && content.encrypted()) {
            return Err(FsError::EncryptedCia);
        }
        Ok(Dlc { image, title_id: cia.title_id, version: cia.version, contents: cia.contents })
    }

    pub fn image(&self) -> Arc<RomImage> {
        self.image.clone()
    }

    /// where the RomFS of the content of an index lies in the file (the window a game reads it thru),
    /// none when the file leaves the content out or it has no readable RomFS
    pub fn romfs(&self, index: u16) -> Option<(u64, u64)> {
        let offset = self.contents.iter().find(|content| content.index == index)?.offset?;
        let data = self.image.data();
        let ncch = NcchHeader::parse(data.get(offset as usize..)?).ok()?;
        if !ncch.has_romfs() || !ncch.is_readable(data.get(offset as usize..)?) {
            return None;
        }
        let romfs = RomFs::parse(data, offset + ncch.romfs_offset).ok()?;
        Some((romfs.base, (offset + ncch.romfs_offset + ncch.romfs_size).saturating_sub(romfs.base)))
    }
}

impl Title {
    pub fn load(path: impl AsRef<Path>) -> Result<Title, FsError> {
        Title::from_rom(RomImage::open(path)?)
    }

    pub fn from_rom(image: RomImage) -> Result<Title, FsError> {
        let image = Arc::new(image);
        let data = image.data();

        let ncch_offset = if Ncsd::detect(data) {
            let ncsd = Ncsd::parse(data)?;
            log::info!(
                "NCSD cartridge, media id {:016X}, image size {} MiB",
                ncsd.media_id,
                ncsd.image_size / (1024 * 1024)
            );
            ncsd.executable_partition()?.offset
        } else if Cia::detect(data) {
            let cia = Cia::parse(data)?;
            log::info!("CIA archive, title {:016X}", cia.title_id);
            cia.executable().ok_or(FsError::NoExecutablePartition)?.0
        } else if NcchHeader::detect(data) {
            0
        } else {
            return Err(FsError::UnknownFormat);
        };
        Title::from_image(image, ncch_offset)
    }

    /// the title whose NCCH is at ncch_offset in image
    fn from_image(image: Arc<RomImage>, ncch_offset: u64) -> Result<Title, FsError> {
        let data = image.data();
        let start = usize::try_from(ncch_offset).map_err(|_| FsError::NoExecutablePartition)?;
        let ncch_data = data.get(start..).ok_or(FsError::NoExecutablePartition)?;
        let ncch = NcchHeader::parse(ncch_data)?;

        if !ncch.is_readable(ncch_data) {
            return Err(FsError::Encrypted(ncch.crypto_method()));
        }
        if !ncch.is_decrypted() && ncch.crypto_method() != 0 {
            log::info!("the partition says crypto method {:#04X} without NoCrypto, but its stored hashes match: read as plaintext", ncch.crypto_method());
        }

        let ncch_data = if ncch.content_size != 0 {
            let end = usize::try_from(ncch.content_size)
                .map_err(|_| FsError::Truncated { offset: usize::MAX, len: ncch_data.len() })?;
            ncch_data.get(..end)
                .ok_or(FsError::Truncated { offset: end, len: ncch_data.len() })?
        } else {
            ncch_data
        };

        let exheader_end = NcchHeader::SIZE + ExHeader::HASHED_SIZE;
        let exheader_raw = ncch_data.get(NcchHeader::SIZE..exheader_end)
            .ok_or(FsError::Truncated { offset: exheader_end, len: ncch_data.len() })?;
        let exheader = ExHeader::parse(exheader_raw)?;

        let exefs_start = usize::try_from(ncch.exefs_offset).ok()
            .filter(|&offset| offset <= ncch_data.len())
            .ok_or(FsError::Truncated { offset: usize::MAX, len: ncch_data.len() })?;
        let exefs_data = &ncch_data[exefs_start..];
        let exefs_data = if ncch.exefs_size != 0 {
            let end = usize::try_from(ncch.exefs_size)
                .map_err(|_| FsError::Truncated { offset: usize::MAX, len: exefs_data.len() })?;
            exefs_data.get(..end)
                .ok_or(FsError::Truncated { offset: end, len: exefs_data.len() })?
        } else {
            exefs_data
        };
        let exefs = ExeFs::parse(exefs_data)?;
        for entry in &exefs.entries {
            let end = exefs::HEADER_SIZE.checked_add(entry.offset)
                .and_then(|offset| offset.checked_add(entry.size))
                .and_then(|end| usize::try_from(end).ok())
                .ok_or(FsError::Truncated { offset: usize::MAX, len: exefs_data.len() })?;
            if end > exefs_data.len() {
                return Err(FsError::Truncated { offset: end, len: exefs_data.len() });
            }
        }
        let exefs_offset = (start + exefs_start) as u64;

        // a game reads its data from the RomFS, w/o one it stops on its first file
        let romfs = if ncch.has_romfs() {
            let fs = RomFs::parse(data, ncch_offset + ncch.romfs_offset)
                .map_err(|error| FsError::UnreadableRomFs(error.to_string()))?;
            Some(fs)
        } else {
            None
        };

        Ok(Title {
            image,
            ncch_offset,
            ncch,
            exheader,
            exefs,
            exefs_offset,
            romfs,
            layered: None,
            update: None,
        })
    }

    /// runs the update's code and exheader from now on, and has its RomFS for the game to open besides its own
    pub fn attach_update(&mut self, update: Update) {
        self.exheader = update.title.exheader.clone();
        self.update = Some(Box::new(update));
    }

    pub fn update(&self) -> Option<&Update> {
        self.update.as_deref()
    }

    pub fn update_mut(&mut self) -> Option<&mut Update> {
        self.update.as_deref_mut()
    }

    /// the image the title is read from, to read it elsewhere
    pub fn shared_image(&self) -> Arc<RomImage> {
        self.image.clone()
    }

    /// the exheader's bytes that describe the program, the update's when there's one
    pub fn exheader_bytes(&self) -> &[u8] {
        if let Some(update) = &self.update {
            return update.title.exheader_bytes();
        }
        let start = self.ncch_offset as usize + NcchHeader::SIZE;
        &self.image.data()[start..start + ExHeader::HASHED_SIZE]
    }

    /// lays the mod in dir over the RomFS. what it changed, when it changed
    /// anything. its file patches go in patches, applied or not.
    pub fn lay_mods(&mut self, dir: &Path, patches: &mut layered::Patches) -> Result<Option<layered::Changes>, FsError> {
        let Some(romfs) = &self.romfs else {
            return Ok(None);
        };
        let layered = layered::Layered::new(romfs, self.image.data(), dir, patches)?;
        let changes = layered.as_ref().map(|layered| layered.changes);
        self.layered = layered.map(std::sync::Arc::new);
        Ok(changes)
    }

    pub fn image(&self) -> &RomImage {
        &self.image
    }

    pub fn ncch_offset(&self) -> u64 {
        self.ncch_offset
    }

    /// raw bytes of an ExeFS entry, from the update when it has it
    pub fn exefs_file(&self, name: &str) -> Option<&[u8]> {
        if let Some(file) = self.update.as_ref().and_then(|update| update.title.exefs_file(name)) {
            return Some(file);
        }
        let entry = self.exefs.find(name)?;
        let start = usize::try_from(self.exefs_offset.checked_add(exefs::HEADER_SIZE)?.checked_add(entry.offset)?).ok()?;
        let end = start.checked_add(usize::try_from(entry.size).ok()?)?;
        self.image.data().get(start..end)
    }

    /// the executable image, decompressed if the exheader says it's BLZ'd, the update's when there's one
    pub fn code(&self) -> Result<Vec<u8>, FsError> {
        if let Some(update) = &self.update {
            return update.title.code();
        }
        let raw = self.exefs_file(".code").ok_or(FsError::NoCode)?;
        if self.exheader.compress_code {
            lz77::decompress(raw)
        } else {
            Ok(raw.to_vec())
        }
    }

    /// reads len bytes at offset from a RomFS file
    pub fn read_romfs(&self, file: &romfs::FileEntry, offset: u64, len: usize) -> Option<&[u8]> {
        let fs = self.romfs.as_ref()?;
        if offset >= file.data_size {
            return Some(&[]);
        }
        let avail = (file.data_size - offset) as usize;
        let len = len.min(avail);
        let start = (fs.file_data_offset(file) + offset) as usize;
        self.image.data().get(start..start.checked_add(len)?)
    }

    /// the whole RomFS file at path as the game reads it: the update's where it has one, else
    /// the title's own, each with its mods over it. none where no RomFS has it or a mod's file
    /// can't be read.
    pub fn romfs_file(&self, path: &str) -> Option<Vec<u8>> {
        self.update().and_then(|update| update.title.own_romfs_file(path)).or_else(|| self.own_romfs_file(path))
    }

    /// the file at path in this title's RomFS, through its mods when it has any.
    fn own_romfs_file(&self, path: &str) -> Option<Vec<u8>> {
        let Some(layered) = &self.layered else {
            let file = self.romfs.as_ref()?.lookup(path).ok()?;
            return self.read_romfs(&file, 0, file.data_size as usize).map(<[u8]>::to_vec);
        };
        let romfs = RomFs::parse_level3(layered.metadata(), 0).ok()?;
        let file = romfs.lookup(path).ok()?;
        let mut bytes = vec![0; file.data_size as usize];
        let read = layered.read(self.image.data(), romfs.file_data_offset(&file), &mut bytes).ok()?;
        (read == bytes.len()).then_some(bytes)
    }

    pub fn program_id(&self) -> u64 {
        self.ncch.program_id
    }

    /// readable one liner for the log banner
    pub fn describe(&self) -> String {
        format!(
            "{} [{}] title={:016X} v{}",
            self.exheader.title, self.ncch.product_code, self.ncch.program_id, self.ncch.version
        )
    }
}

#[cfg(test)]
mod addon_tests {
    use super::*;
    use crate::testing::{cia, ncch, write};

    const GAME: u64 = 0x0004_0000_00AB_CD00;
    const UPDATE: u64 = 0x0004_000E_00AB_CD00;
    const DLC: u64 = 0x0004_008C_00AB_CD00;

    /// a decryptor that leaves a newer crypto method set and NoCrypto clear still writes
    /// plaintext: such a partition loads when every stored hash matches, and stays refused
    /// when .code or the RomFS doesn't match, as when they are encrypted.
    #[test]
    fn a_plaintext_partition_flagged_with_a_newer_crypto_method_loads_when_its_hashes_match() {
        use sha2::{Digest, Sha256};
        let mut plain = ncch(GAME, Some(&[1; 8]), &[("a.bin", b"plain")]);
        plain[0x18B] = 1; // crypto method 1
        plain[0x18F] = 0; // NoCrypto clear
        plain[0x1A4..0x1A8].copy_from_slice(&2u32.to_le_bytes()); // ExeFS: header and .code
        plain[0x1A8..0x1AC].copy_from_slice(&1u32.to_le_bytes()); // ExeFS superblock
        plain[0x1B8..0x1BC].copy_from_slice(&1u32.to_le_bytes()); // RomFS superblock
        let romfs = u32::from_le_bytes(plain[0x1B0..0x1B4].try_into().unwrap()) as usize * 0x200;
        let mut store = |at: usize, from: usize, len: usize| {
            let hash = Sha256::digest(&plain[from..from + len]);
            plain[at..at + 0x20].copy_from_slice(&hash);
        };
        store(0x7E0, 0x800, 8); // .code, the ExeFS's first file, its hash last in the header
        store(0x160, 0x200, 0x400);
        store(0x1C0, 0x600, 0x200);
        store(0x1E0, romfs, 0x200);

        let path = write("plaintext", "flagged.cxi", &plain);
        assert_eq!(Title::load(&path).unwrap().program_id(), GAME);
        for (name, at) in [("code", 0x800), ("romfs", romfs + 0x10)] {
            let mut encrypted = plain.clone();
            encrypted[at] ^= 0xFF;
            let path = write("plaintext", &format!("{name}-encrypted.cxi"), &encrypted);
            assert!(matches!(Title::load(&path), Err(FsError::Encrypted(1))), "{name}");
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn truncated_executable_regions_return_errors_without_panicking() {
        let valid = ncch(GAME, Some(&[1; 8]), &[]);
        for len in [0x200, 0x5ff, 0x600, 0x7ff, 0x807] {
            let path = write("bounds", &format!("truncated-{len}.cxi"), &valid[..len]);
            assert!(matches!(Title::load(&path), Err(FsError::Truncated { .. })), "length {len:#x}");
            std::fs::remove_file(path).unwrap();
        }
        for (field, value) in [(0x1a0, u32::MAX), (0x1a4, 1), (0x104, 1), (0x104, u32::MAX), (0x608, u32::MAX), (0x60c, u32::MAX)] {
            let mut bytes = valid.clone();
            bytes[field..field + 4].copy_from_slice(&value.to_le_bytes());
            let path = write("bounds", &format!("invalid-{field}-{value}.cxi"), &bytes);
            assert!(matches!(Title::load(&path), Err(FsError::Truncated { .. })), "field {field:#x} = {value:#x}");
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn decrypted_ncch_executable_accepts_exact_region_boundaries() {
        let mut bytes = ncch(GAME, Some(&[1; 8]), &[]);
        let units = (bytes.len() / 0x200) as u32;
        bytes[0x104..0x108].copy_from_slice(&units.to_le_bytes());
        bytes[0x1a4..0x1a8].copy_from_slice(&2u32.to_le_bytes());
        let path = write("bounds", "valid.cxi", &bytes);
        let mut title = Title::load(&path).unwrap();
        assert_eq!(title.code().unwrap(), [1; 8]);
        assert_eq!(title.exheader_bytes().len(), ExHeader::HASHED_SIZE);
        let entry = &mut title.exefs.entries[0];
        entry.offset = u64::MAX;
        assert!(title.exefs_file(".code").is_none());
        drop(title);
        std::fs::remove_file(path).unwrap();
    }

    /// a game runs its update's code and exheader, and has the update's
    /// RomFS besides its own
    #[test]
    fn a_game_runs_its_updates_code() {
        let game = write("update", "game.cxi", &ncch(GAME, Some(&[1; 8]), &[("a.bin", b"game"), ("b.bin", b"base")]));
        let update = write("update", "update.cia", &cia(UPDATE, 0x0410, &[(0, Some(&ncch(UPDATE, Some(&[2; 12]), &[("a.bin", b"update")])))]));
        let mut title = Title::load(&game).unwrap();
        let loaded = Update::load(&update).unwrap();
        assert_eq!((loaded.title_id, loaded.version), (UPDATE, 0x0410));
        title.attach_update(loaded);
        assert_eq!(title.code().unwrap(), vec![2; 12]);
        assert_eq!(title.exheader.text.size, 12);
        assert_eq!(title.program_id(), GAME);
        let update_romfs = title.update().unwrap().title.romfs.as_ref().unwrap();
        assert!(update_romfs.lookup("a.bin").is_ok());
        assert!(title.romfs.as_ref().unwrap().lookup("a.bin").is_ok());
        // a file the update has is read from it, any other from the game
        assert_eq!(title.romfs_file("a.bin").as_deref(), Some(&b"update"[..]));
        assert_eq!(title.romfs_file("b.bin").as_deref(), Some(&b"base"[..]));
        assert_eq!(title.romfs_file("c.bin"), None);
        // a mod over the game's RomFS is read through, as the game reads it
        let mods = std::env::temp_dir().join(format!("zakuro-{}-update-mod", std::process::id()));
        std::fs::create_dir_all(mods.join("romfs")).unwrap();
        std::fs::write(mods.join("romfs/b.bin"), b"modded").unwrap();
        title.lay_mods(&mods, &mut layered::Patches::default()).unwrap();
        assert_eq!(title.romfs_file("b.bin").as_deref(), Some(&b"modded"[..]));
        assert_eq!(title.romfs_file("a.bin").as_deref(), Some(&b"update"[..]));
        std::fs::remove_dir_all(mods).unwrap();
        assert!(Update::load(&game).is_err(), "a game is not an update");
        std::fs::remove_file(game).unwrap();
        std::fs::remove_file(update).unwrap();
    }

    /// DLC lists every content its TMD has, and the RomFS of each it holds
    /// reads by its index
    #[test]
    fn dlc_contents_open_by_their_index() {
        let first = ncch(DLC, None, &[("quests/1.bin", b"one")]);
        let third = ncch(DLC, None, &[("quests/3.bin", b"three")]);
        let path = write("dlc", "dlc.cia", &cia(DLC, 3, &[(0, Some(&first)), (1, None), (2, Some(&third))]));
        let dlc = Dlc::load(&path).unwrap();
        assert_eq!((dlc.title_id, dlc.version, dlc.contents.len()), (DLC, 3, 3));
        assert!(dlc.romfs(1).is_none(), "the file leaves content 1 out");
        let image = dlc.image();
        for (index, path, data) in [(0, "quests/1.bin", &b"one"[..]), (2, "quests/3.bin", b"three")] {
            let (offset, size) = dlc.romfs(index).unwrap();
            let window = &image.data()[offset as usize..(offset + size) as usize];
            let romfs = RomFs::parse_level3(window, 0).unwrap();
            let file = romfs.lookup(path).unwrap();
            let at = romfs.file_data_offset(&file) as usize;
            assert_eq!(&window[at..at + file.data_size as usize], data);
        }
        std::fs::remove_file(path).unwrap();
    }
}
