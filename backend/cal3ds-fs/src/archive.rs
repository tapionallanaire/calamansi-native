// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/file_sys (archive_backend, file_backend, directory_backend, delay_generator).
// Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-archive-base`: Archive, file and directory traits, guest paths, error codes, delay model, host-disk files, save-data archive semantics.
//!
//! What `fs:USER` can open: archives by id, files and directories in them, and how long the console
//! would take for it.
//!
//! # States and Run-Ahead
//!
//! Boost rebuilt archives, files and directories from their class names. Here their owner does it: for each open file it
//! saves the archive, the [`ArchivePath`] and the [`Mode`], and calls [`ArchiveFile::save`]. To load, it keeps the file
//! it still has under that key, or opens it again **without `create`**, and calls [`ArchiveFile::load`]. A file that stays
//! in its box over a rollback keeps its handle and what it has cached.
//!
//! What changes the host during a frame of Run-Ahead that may be thrown away goes through [`speculation`].

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_common::bit_fields;
use cal3ds_common::math::utf16_to_string;
use std::any::Any;
use std::sync::atomic::AtomicU32;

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
impl Mode {
    pub const READ_ONLY: Self = Self(1);
}

/// `FileSys::Path`. `{:?}` is the text for the log (`DebugStr`).
#[derive(Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ArchivePath {
    #[default]
    Invalid,
    Empty,
    Binary(Vec<u8>),
    Char(String),
    Wide(Vec<u16>),
}
impl ArchivePath {
    /// From a command: kind and bytes, with the terminator. The last character goes, whatever it is. NULs before it stay,
    /// for games that give the size of their buffer.
    pub fn from_guest(kind: u32, data: &[u8]) -> Self {
        match kind {
            1 => Self::Empty,
            2 => Self::Binary(data.to_vec()),
            3 => {
                let text = &data[..data.len().saturating_sub(1)];
                // The C++ hands bytes that are no UTF-8 to the host as they are. Here each becomes a character of its own:
                // with U+FFFD for all of them, two names of the game could be one file.
                Self::Char(match std::str::from_utf8(text) {
                    Ok(text) => text.to_owned(),
                    Err(_) => text.iter().map(|&byte| char::from(byte)).collect(),
                })
            }
            4 => {
                let units = data.as_chunks().0.iter().map(|unit| u16::from_le_bytes(*unit));
                Self::Wide(units.take((data.len() / 2).saturating_sub(1)).collect())
            }
            _ => Self::Invalid,
        }
    }
    /// `LowPathType`, as in a command.
    pub fn kind(&self) -> u32 {
        match self {
            Self::Invalid => 0,
            Self::Empty => 1,
            Self::Binary(_) => 2,
            Self::Char(_) => 3,
            Self::Wide(_) => 4,
        }
    }
    /// The bytes without a terminator.
    pub fn as_binary(&self) -> Vec<u8> {
        match self {
            Self::Binary(data) => data.clone(),
            Self::Char(text) => text.clone().into_bytes(),
            Self::Wide(units) => units.iter().flat_map(|unit| unit.to_le_bytes()).collect(),
            Self::Empty => Vec::new(),
            Self::Invalid => {
                log::error!("an invalid path has no bytes");
                Vec::new()
            }
        }
    }
}
impl From<&str> for ArchivePath {
    fn from(path: &str) -> Self {
        Self::Char(path.to_owned())
    }
}
/// UTF-8 text of a path that names a file. Nothing for one that is no text.
impl std::fmt::Display for ArchivePath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Char(text) => f.write_str(text),
            Self::Wide(units) => f.write_str(&utf16_to_string(units)),
            Self::Empty => Ok(()),
            Self::Invalid | Self::Binary(_) => {
                log::error!("the path {self:?} is no text");
                Ok(())
            }
        }
    }
}
impl std::fmt::Debug for ArchivePath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid => f.write_str("[Invalid]"),
            Self::Empty => f.write_str("[Empty]"),
            Self::Binary(data) => {
                f.write_str("[Binary: ")?;
                data.iter().try_for_each(|byte| write!(f, "{byte:02x}"))?;
                f.write_str("]")
            }
            Self::Char(_) => write!(f, "[Char: {self}]"),
            Self::Wide(_) => write!(f, "[Wchar: {self}]"),
        }
    }
}
impl State for ArchivePath {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&self.kind());
        match self {
            Self::Invalid | Self::Empty => {}
            Self::Binary(data) => w.slice(data),
            Self::Char(text) => w.text(text),
            Self::Wide(units) => w.slice(units),
        }
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        *self = match r.pod::<u32>()? {
            0 => Self::Invalid,
            1 => Self::Empty,
            2 => Self::Binary(r.vec()?),
            3 => Self::Char(r.text()?),
            4 => Self::Wide(r.vec()?),
            _ => return Err(StateError::Invalid("unknown kind of a path")),
        };
        Ok(())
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

/// Directory entry as the guest reads it, 0x228 bytes. <http://3dbrew.org/wiki/FSDir:Read#Entry_format>
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct DirEntry {
    /// NUL-terminated.
    pub name: [u16; 0x106],
    /// 8.3 name, NUL-terminated: `longfilename` is `LONGFI~1`.
    pub short_name: [u8; 9],
    /// The console has 0x0A, 0x70 or 0xFD here.
    pub unknown1: u8,
    /// Spaces for a directory, NUL-terminated.
    pub extension: [u8; 4],
    /// On the console 1, and 0 or 8.
    pub unknown2: [u8; 2],
    pub is_directory: u8,
    pub is_hidden: u8,
    pub is_archive: u8,
    pub is_read_only: u8,
    pub size: u64,
}
const _: () = {
    assert!(size_of::<FormatInfo>() == 16);
    assert!(size_of::<DirEntry>() == 0x228);
    assert!(std::mem::offset_of!(DirEntry, short_name) == 0x20C);
    assert!(std::mem::offset_of!(DirEntry, extension) == 0x216);
    assert!(std::mem::offset_of!(DirEntry, is_archive) == 0x21E);
    assert!(std::mem::offset_of!(DirEntry, size) == 0x220);
};

/// An open file. Reads may come from a worker thread.
///
/// `Any` is for `am`, which takes back the file that it gave to a session: `(file as &mut dyn Any).downcast_mut()`.
pub trait ArchiveFile: Any + Send + Sync {
    /// Fewer bytes than asked for only at the end of the file.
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
    /// What a state needs beside archive, path and mode. See the module's text.
    fn save(&self, w: &mut StateWriter<'_>) {}
    /// Reads what [`save`](Self::save) wrote.
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        Ok(())
    }
}
pub trait ArchiveDirectory: Send {
    /// Fills entries from the current position; returns how many.
    fn read(&mut self, out: &mut [DirEntry]) -> usize;
    fn is_slow(&self) -> bool {
        false
    }
    /// As for a file: how far the guest has read, and in what.
    fn save(&self, w: &mut StateWriter<'_>) {}
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        Ok(())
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
        log::warn!(
            "{}: control {action:#010x} is not implemented, {:#x} bytes in, {:#x} out",
            self.name(),
            input.len(),
            output.len()
        );
        Ok(())
    }
    fn set_secure_value(&self, slot: u32, value: u64, flush: bool) -> KResult {
        log::warn!("{}: secure value {slot:#x} = {value:#018x} is not kept, flush {flush}", self.name());
        Ok(())
    }
    /// Exists, belongs to a game card, value.
    fn secure_value(&self, slot: u32) -> KResult<(bool, bool, u64)> {
        log::warn!("{}: secure value {slot:#x} is not implemented", self.name());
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
    /// Measured for a RomFS, and taken for all that has no numbers of its own.
    pub const DEFAULT: Self =
        Self { open_ns: 9_438_006, read_ns_per_byte: 94.0, read_offset_ns: 582_778.0, read_minimum_ns: 663_124 };
    /// Files of save data and of the SD card: averages of an O3DS and an O2DS, measured with
    /// <https://gist.github.com/B3n30/ac40eac20603f519ff106107f4ac9182> (reading) and
    /// <https://gist.github.com/FearlessTobi/c37e143c314789251f98f2c45cd706d2> (opening).
    pub const SAVE_DATA: Self =
        Self { open_ns: 269_082, read_ns_per_byte: 183.0, read_offset_ns: 524_879.0, read_minimum_ns: 631_826 };

    pub fn read_ns(&self, len: usize) -> u64 {
        ((len as f64 * self.read_ns_per_byte + self.read_offset_ns) as u64).max(self.read_minimum_ns)
    }
}

/// For measurements: the nanoseconds per byte that a RomFS read takes instead of its own, or 0. The C++ has it in profile
/// builds, and Android sets it from `debug.azahar.read_slope`.
pub static DEBUG_ROMFS_NS_PER_BYTE: AtomicU32 = AtomicU32::new(0);

/// Whether this thread emulates a frame that Run-Ahead may throw away.
///
/// Files on the host do not come back with a checkpoint. Who changes one during such a frame calls [`note_abort`], and
/// Run-Ahead then goes back and emulates the frame again as the real one. The state is one per emulation thread; it needs
/// no `Machine`, which a file does not have.
///
/// `fs` closes files on a worker, whose own state is never active. What may be called there keeps a [`Handle`] from the
/// emulation thread.
///
/// [`note_abort`]: speculation::note_abort
/// [`Handle`]: speculation::Handle
pub mod speculation {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    struct Frame {
        active: AtomicBool,
        aborted: AtomicBool,
    }
    thread_local! {
        static FRAME: Handle = Handle(Arc::default());
    }

    /// The state of one emulation thread, for use on another.
    #[derive(Clone)]
    pub struct Handle(Arc<Frame>);
    impl Handle {
        /// Of the thread that calls this.
        pub fn current() -> Self {
            FRAME.with(Self::clone)
        }
        /// Does nothing in a real frame.
        pub fn note_abort(&self) {
            if self.0.active.load(Ordering::Acquire) {
                self.0.aborted.store(true, Ordering::Release);
            }
        }
    }

    /// Run-Ahead says when such a frame starts and ends. A start forgets an old abort.
    pub fn set_active(active: bool) {
        FRAME.with(|Handle(frame)| {
            if active {
                frame.aborted.store(false, Ordering::Relaxed);
            }
            frame.active.store(active, Ordering::Release);
        });
    }
    pub fn is_active() -> bool {
        FRAME.with(|Handle(frame)| frame.active.load(Ordering::Relaxed))
    }
    /// [`Handle::note_abort`] for the emulation thread itself.
    pub fn note_abort() {
        FRAME.with(Handle::note_abort);
    }
    /// Whether the frame has to be emulated again. Asking resets it.
    pub fn take_abort() -> bool {
        FRAME.with(|Handle(frame)| frame.aborted.swap(false, Ordering::AcqRel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::StateMode;

    #[test]
    fn delays_are_those_of_the_cpp() {
        let default = |len: u64| (len * 94 + 582_778).max(663_124);
        let save = |len: u64| (len * 183 + 524_879).max(631_826);
        for len in [0, 1, 584, 585, 854, 855, 4096, 0x10_0000, u32::MAX as usize] {
            assert_eq!(Delays::DEFAULT.read_ns(len), default(len as u64), "{len}");
            assert_eq!(Delays::SAVE_DATA.read_ns(len), save(len as u64), "{len}");
        }
        assert_eq!((Delays::DEFAULT.open_ns, Delays::SAVE_DATA.open_ns), (9_438_006, 269_082));
    }

    #[test]
    fn paths_from_the_guest() {
        let wide: Vec<u8> = "/é\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let path = ArchivePath::from_guest(4, &wide);
        assert_eq!(path, ArchivePath::Wide(vec![0x2F, 0xE9]));
        assert_eq!((path.to_string(), format!("{path:?}")), ("/é".into(), "[Wchar: /é]".into()));
        assert_eq!(path.as_binary(), [0x2F, 0, 0xE9, 0]);
        // An odd byte at the end is not part of a character.
        assert_eq!(ArchivePath::from_guest(4, &[0x2F, 0, 0, 0, 7]), ArchivePath::Wide(vec![0x2F]));

        let path = ArchivePath::from_guest(3, b"/a\0\0");
        assert_eq!(path, ArchivePath::Char("/a\0".into()));
        assert_eq!(path.as_binary(), b"/a\0");
        // Two names in Shift-JIS stay two names.
        assert_ne!(ArchivePath::from_guest(3, b"/\x82\xA0\0"), ArchivePath::from_guest(3, b"/\x82\xA2\0"));

        let path = ArchivePath::from_guest(2, &[0x0A, 0xFF, 0]);
        assert_eq!(format!("{path:?}"), "[Binary: 0aff00]");
        assert_eq!((path.to_string(), path.as_binary()), (String::new(), vec![0x0A, 0xFF, 0]));

        assert_eq!(ArchivePath::from_guest(1, &[0]), ArchivePath::Empty);
        assert_eq!(ArchivePath::from_guest(0, &[0]), ArchivePath::Invalid);
        assert_eq!(ArchivePath::from_guest(5, &[0]), ArchivePath::Invalid);
        // The C++ throws at these.
        assert_eq!(ArchivePath::from_guest(3, &[]), ArchivePath::Char(String::new()));
        assert_eq!(ArchivePath::from_guest(4, &[1]), ArchivePath::Wide(Vec::new()));
    }

    #[test]
    fn paths_in_a_state() {
        let paths = [
            ArchivePath::Invalid,
            ArchivePath::Empty,
            ArchivePath::Binary(vec![1, 2, 3]),
            "/a/b".into(),
            ArchivePath::Wide(vec![0x2F, 0xD800]),
        ];
        let mut out = Vec::new();
        let mut w = StateWriter::new(&mut out, StateMode::SaveState);
        paths.iter().for_each(|path| path.save(&mut w));
        w.pod(&5u32);
        let mut r = StateReader::new(&out, StateMode::SaveState);
        for path in &paths {
            let mut loaded = ArchivePath::Invalid;
            loaded.load(&mut r).unwrap();
            assert_eq!(&loaded, path);
        }
        assert!(ArchivePath::Invalid.load(&mut r).is_err());
    }

    #[test]
    fn speculation_is_only_aborted_while_it_runs() {
        speculation::note_abort();
        assert!(!speculation::take_abort());
        speculation::set_active(true);
        assert!(!speculation::take_abort());
        speculation::note_abort();
        speculation::set_active(false);
        assert!(speculation::take_abort());
        assert!(!speculation::take_abort());
    }

    #[test]
    fn a_worker_aborts_through_a_handle() {
        let handle = speculation::Handle::current();
        let on_worker = |work: &(dyn Fn() + Sync)| std::thread::scope(|scope| scope.spawn(work).join().unwrap());
        on_worker(&|| handle.note_abort());
        assert!(!speculation::take_abort());
        speculation::set_active(true);
        // The worker is not the thread that emulates.
        on_worker(&|| assert!(!speculation::is_active()));
        on_worker(&|| handle.note_abort());
        assert!(speculation::take_abort());
        speculation::set_active(false);
    }
}
