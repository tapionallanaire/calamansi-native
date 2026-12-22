// SPDX-License-Identifier: GPL-3.0-or-later
//! `IOFile`: one open file.

use super::storage::{Place, place};
use super::{FileLayer, RandomRead, UserDirs};
use cal3ds_api::{StateError, StateReader, StateWriter};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The modes of `fopen`. All of them start at the beginning of the file, `a+` too: there bionic would start at the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OpenMode {
    /// `r`. The file must exist.
    Read,
    /// `r+`. The file must exist and keeps its contents.
    ReadWrite,
    /// `w`. Creates the file, or empties it.
    Write,
    /// `w+`
    WriteRead,
    /// `a`. Creates the file if it is missing. Whatever is written goes to the end, wherever the position is.
    Append,
    /// `a+`
    AppendRead,
}

impl OpenMode {
    const ALL: [Self; 6] = [Self::Read, Self::ReadWrite, Self::Write, Self::WriteRead, Self::Append, Self::AppendRead];

    fn reads(self) -> bool {
        matches!(self, Self::Read | Self::ReadWrite | Self::WriteRead | Self::AppendRead)
    }
    fn writes(self) -> bool {
        self != Self::Read
    }
    fn appends(self) -> bool {
        matches!(self, Self::Append | Self::AppendRead)
    }
    fn truncates(self) -> bool {
        matches!(self, Self::Write | Self::WriteRead)
    }
    pub(super) fn creates(self) -> bool {
        self.appends() || self.truncates()
    }
    /// As `ParcelFileDescriptor.parseMode` wants it.
    fn for_android(self, truncate: bool) -> &'static str {
        match self {
            Self::Read => "r",
            Self::Write if truncate => "wt",
            Self::Write => "w",
            Self::WriteRead if truncate => "rwt",
            Self::ReadWrite | Self::WriteRead => "rw",
            Self::Append => "wa",
            Self::AppendRead => "rwa",
        }
    }
}

/// A file with a position of its own.
///
/// Every access names its offset to the system. A descriptor from the app's storage access is a duplicate and shares the
/// position of the system with its siblings, so that position must be neither used nor moved.
#[derive(Debug)]
pub struct HostFile {
    file: File,
    path: PathBuf,
    mode: OpenMode,
    position: u64,
}

impl HostFile {
    pub fn open(path: &Path, mode: OpenMode) -> io::Result<Self> {
        Self::open_as(path, mode, mode.truncates())
    }
    /// The same file once more, at its beginning. Never empties it, also not in a mode that does so at first.
    pub fn reopen(&self) -> io::Result<Self> {
        Self::open_as(&self.path, self.mode, false)
    }

    fn open_as(path: &Path, mode: OpenMode, truncate: bool) -> io::Result<Self> {
        let file = if let Some(descriptor) = path.to_str().and_then(|path| path.strip_prefix("fd://")) {
            duplicate(descriptor, mode)?
        } else {
            match place(path) {
                Place::Host(path) => {
                    let mut options = OpenOptions::new();
                    options.read(mode.reads()).append(mode.appends()).write(mode.writes() && !mode.appends());
                    options.create(mode.creates()).truncate(truncate).open(path)?
                }
                Place::Provider(provider, path) => {
                    if mode.creates() && !provider.exists(path) {
                        provider.create_file(super::storage::folder_of(path), super::file_name(path))?;
                    }
                    provider.open_mode(path, mode.for_android(truncate))?
                }
            }
        };
        // Linux opens a folder too, and then fails at the first read.
        if file.metadata()?.is_dir() {
            return Err(io::ErrorKind::IsADirectory.into());
        }
        Ok(Self { file, path: path.to_owned(), mode, position: 0 })
    }

    /// As it was given to [`open`](Self::open).
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn mode(&self) -> OpenMode {
        self.mode
    }
    /// Its position in the system is not that of the `HostFile`.
    pub fn file(&self) -> &File {
        &self.file
    }
    pub fn into_file(self) -> File {
        self.file
    }
    /// Cuts the file or fills it up with zeros. The position stays.
    pub fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.file.set_len(len)
    }
    /// Until the data is on the disk.
    pub fn sync(&self) -> io::Result<()> {
        if self.mode.writes() { sync(&self.file) } else { Ok(()) }
    }

    /// For a save state: path, mode and position. The contents are not in it.
    pub fn save(&self, w: &mut StateWriter<'_>, dirs: &UserDirs, rom: &str) {
        w.text(&dirs.portable_path(&self.path.to_string_lossy(), rom));
        w.pod(&(self.mode as u8));
        w.pod(&self.position);
    }
    /// `None` if the file cannot be opened any more. It may have become shorter: then the position is its end.
    pub fn load(r: &mut StateReader<'_>, dirs: &UserDirs, rom: &str) -> Result<Option<Self>, StateError> {
        let path = PathBuf::from(dirs.local_path(&r.text()?, rom));
        let mode = r.pod::<u8>()?;
        let mode = *OpenMode::ALL.get(mode as usize).ok_or(StateError::Invalid("unknown mode of a file"))?;
        let position = r.pod::<u64>()?;
        Ok(match Self::open_as(&path, mode, false) {
            Ok(mut file) => {
                file.position = position.min(file.len());
                Some(file)
            }
            Err(error) => {
                log::error!("could not open {} of the state: {error}", path.display());
                None
            }
        })
    }
}

/// `fsync`, where not every file system can do it: that is not an error of the data.
pub(super) fn sync(file: &File) -> io::Result<()> {
    match file.sync_all() {
        #[cfg(unix)]
        Err(error) if matches!(error.raw_os_error(), Some(libc::EINVAL | libc::EROFS | libc::EBADF)) => Ok(()),
        result => result,
    }
}

/// The app opens a file whose path it does not know, and keeps its descriptor.
#[cfg(unix)]
fn duplicate(descriptor: &str, mode: OpenMode) -> io::Result<File> {
    use std::os::fd::FromRawFd;
    // `parse` alone would take a sign.
    let digits = descriptor.bytes().all(|byte| byte.is_ascii_digit());
    let descriptor: i32 = descriptor.parse().ok().filter(|_| digits).ok_or(io::ErrorKind::InvalidInput)?;
    // SAFETY: no pointers. The kernel checks the number.
    let copy = unsafe { libc::fcntl(descriptor, libc::F_DUPFD_CLOEXEC, 0) };
    if copy < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: new, and nobody else has it.
    let file = unsafe { File::from_raw_fd(copy) };
    // SAFETY: no pointers.
    let access = unsafe { libc::fcntl(copy, libc::F_GETFL) } & libc::O_ACCMODE;
    if mode.reads() && access == libc::O_WRONLY || mode.writes() && access == libc::O_RDONLY {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}
#[cfg(not(unix))]
fn duplicate(_: &str, _: OpenMode) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}

fn read_once(file: &File, offset: u64, out: &mut [u8]) -> io::Result<usize> {
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::read_at(file, out, offset);
    #[cfg(windows)]
    return std::os::windows::fs::FileExt::seek_read(file, out, offset);
}
fn write_once(file: &File, offset: u64, data: &[u8]) -> io::Result<usize> {
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::write_at(file, data, offset);
    #[cfg(windows)]
    return std::os::windows::fs::FileExt::seek_write(file, data, offset);
}

impl RandomRead for HostFile {
    /// 0 if the system does not say.
    fn len(&self) -> u64 {
        self.file.metadata().map_or(0, |data| data.len())
    }
    fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
        let mut done = 0;
        while done < out.len() {
            match read_once(&self.file, offset.saturating_add(done as u64), &mut out[done..]) {
                Ok(0) => break,
                Ok(read) => done += read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(done)
    }
    fn layers(&self) -> Vec<FileLayer> {
        vec![FileLayer::Host]
    }
}

impl RandomRead for Vec<u8> {
    fn len(&self) -> u64 {
        Vec::len(self) as u64
    }
    fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
        let rest = usize::try_from(offset).ok().and_then(|offset| self.get(offset..)).unwrap_or_default();
        let len = rest.len().min(out.len());
        out[..len].copy_from_slice(&rest[..len]);
        Ok(len)
    }
}

/// Reads less than asked only at the end.
impl Read for HostFile {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let read = self.read_at(self.position, out)?;
        self.position += read as u64;
        Ok(read)
    }
}
impl Write for HostFile {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.mode.appends() {
            // A duplicated descriptor may have been opened without `O_APPEND`.
            self.position = self.file.metadata()?.len();
        }
        let written = write_once(&self.file, self.position, data)?;
        self.position += written as u64;
        Ok(written)
    }
    /// Nothing is held back here.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Seek for HostFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let position = match to {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(by) => self.position.checked_add_signed(by),
            SeekFrom::End(by) => self.file.metadata()?.len().checked_add_signed(by),
        };
        self.position = position.filter(|&at| at <= i64::MAX as u64).ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}
