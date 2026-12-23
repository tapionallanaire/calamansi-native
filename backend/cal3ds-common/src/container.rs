// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-container-files`: Encrypted, sub-range and compressed files (AES-CTR, Z3DS seekable zstd) and TAR bundles.
//!
//! | C++ | Rust |
//! |---|---|
//! | `SubIOFile` | [`sub_file`], to read. Nothing in the C++ writes through one |
//! | `NullIOFile` | an error or `None` where the C++ hands one out |
//! | `CryptoIOFile` | `UniqueCrypto` of `cal3ds-fs`, its only user |
//! | `Z3DSReadIOFile`, `Z3DSWriteIOFile` | [`open_z3ds`], [`Z3dsWriter`] |
//! | `TarArchive` | [`TarArchive`], [`create_tar`], [`extract_tar`] |
//! | `ZstdIStreamBuf`, `ZstdOStreamBuf` | [`ZstdReader`], [`ZstdWriter`] |
//! | `OpenCopy` | a clone of the `Arc` |
//!
//! Files inside files are not part of a save state: who opened them opens them again after a load.

use crate::files::{self, FileLayer, HostFile, RandomRead};
use std::io;
use std::path::Path;
use std::sync::Arc;

mod tar;
mod xxh64;
mod z3ds;
mod zstd_stream;

pub use tar::{TarArchive, TarFile, create_tar, extract_tar, open_in_tar};
pub use z3ds::{
    Z3dsMetadata, Z3dsWriter, compress_z3ds, compress_z3ds_with, decompress_z3ds, open_z3ds, z3ds_inner_magic,
    z3ds_metadata,
};
pub use zstd_stream::{ZstdReader, ZstdWriter, compress, decompress, zstd_reader};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// The part of `file` from `offset` on, as a file of its own. An error if `file` does not have all of it.
pub fn sub_file(file: Arc<dyn RandomRead>, offset: u64, len: u64) -> io::Result<Arc<dyn RandomRead>> {
    Ok(Arc::new(SubFile::new(file, offset, len, FileLayer::Range)?))
}

struct SubFile {
    file: Arc<dyn RandomRead>,
    offset: u64,
    len: u64,
    layer: FileLayer,
}
impl SubFile {
    fn new(file: Arc<dyn RandomRead>, offset: u64, len: u64, layer: FileLayer) -> io::Result<Self> {
        if file.len().checked_sub(offset).is_none_or(|rest| len > rest) {
            return Err(invalid("the file does not have the part that is wanted of it"));
        }
        Ok(Self { file, offset, len, layer })
    }
}
impl RandomRead for SubFile {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
        let rest = self.len.saturating_sub(offset);
        let len = out.len().min(usize::try_from(rest).unwrap_or(usize::MAX));
        if len == 0 {
            return Ok(0);
        }
        self.file.read_at(self.offset + offset, &mut out[..len])
    }
    fn layers(&self) -> Vec<FileLayer> {
        around(self.layer, &*self.file)
    }
}

fn around(layer: FileLayer, inner: &dyn RandomRead) -> Vec<FileLayer> {
    let mut layers = vec![layer];
    layers.extend(inner.layers());
    layers
}

/// Of one step of a copy. Big enough that a call per step costs nothing, small enough for a smooth progress bar.
const COPY_SIZE: usize = 1 << 20;

/// Hands `file` to `write` piece by piece. `progress` gets the bytes so far, and returns `false` to cancel.
fn copy_all(
    file: &dyn RandomRead,
    write: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<()> {
    let len = file.len();
    let mut buffer = vec![0; COPY_SIZE.min(usize::try_from(len).unwrap_or(COPY_SIZE))];
    let mut done = 0;
    while done < len {
        let step = &mut buffer[..(len - done).min(COPY_SIZE as u64) as usize];
        file.read_exact_at(done, step)?;
        write(step)?;
        done += step.len() as u64;
        if !progress(done) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
    }
    Ok(())
}

/// [`files::replace_file`] that leaves no half file behind either where it has to write in place.
fn write_whole(to: &Path, body: impl FnOnce(&mut HostFile) -> io::Result<()>) -> io::Result<()> {
    let result = files::replace_file(to, body);
    if result.is_err() && !files::can_atomic_rename(to) {
        let _ = files::delete(to);
    }
    result
}

/// For the metadata of a container.
fn program_name() -> String {
    format!("Calamansi Native {}", env!("CARGO_PKG_VERSION"))
}
/// As `2026-01-31T23:59:59Z`.
fn utc_now() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    utc_text(now.as_secs())
}
fn utc_text(seconds: u64) -> String {
    // Years that start in March, so that the day of a leap year comes last ("days_from_civil" by Howard Hinnant).
    let days = seconds / 86400 + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let march_month = (5 * day + 2) / 153;
    let day = day - (153 * march_month + 2) / 5 + 1;
    let month = if march_month < 10 { march_month + 3 } else { march_month - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    let (hour, minute, second) = (seconds / 3600 % 24, seconds / 60 % 60, seconds % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests;
