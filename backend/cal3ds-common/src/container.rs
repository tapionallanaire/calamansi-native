// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-container-files`: Encrypted, sub-range and compressed files (AES-CTR, Z3DS seekable zstd) and TAR bundles.

use crate::files::RandomRead;
use std::io::{self, Seek, Write};
use std::path::Path;
use std::sync::Arc;

/// Z3DS: independent zstd frames, the seek table of zstd's `contrib/seekable_format`, and a small header. `None` if the file is not one.
pub fn open_z3ds(file: Arc<dyn RandomRead>) -> io::Result<Option<Arc<dyn RandomRead>>> {
    todo!("common-container-files")
}
/// The magic of the content inside a Z3DS file (`NCSD`, `CIA\0`, `3DSX`...).
pub fn z3ds_inner_magic(file: &dyn RandomRead) -> io::Result<Option<[u8; 4]>> {
    todo!("common-container-files")
}
/// `progress` gets bytes done and total, and returns `false` to cancel.
pub fn compress_z3ds(
    from: &dyn RandomRead,
    to: &Path,
    magic: [u8; 4],
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> io::Result<()> {
    todo!("common-container-files")
}
/// Compresses what is written to it (`Z3DSWriteIOFile`). A title that is installed compressed is written through it into
/// a file that may be encrypted for the console. The size in the header comes last, so `W` has to seek back for it.
pub struct Z3dsWriter<W: Write + Seek> {
    file: W,
}
impl<W: Write + Seek> Z3dsWriter<W> {
    pub const DEFAULT_FRAME_SIZE: usize = 256 * 1024;
    /// For CIA files.
    pub const CIA_FRAME_SIZE: usize = 32 * 1024 * 1024;

    /// `magic` is that of the content.
    pub fn new(file: W, magic: [u8; 4], frame_size: usize) -> io::Result<Self> {
        todo!("common-container-files")
    }
    /// Ends the last frame and writes seek table and header. Without this the file is of no use.
    pub fn finish(self) -> io::Result<W> {
        todo!("common-container-files")
    }
}
impl<W: Write + Seek> Write for Z3dsWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        todo!("common-container-files")
    }
    fn flush(&mut self) -> io::Result<()> {
        todo!("common-container-files")
    }
}
pub fn compress(data: &[u8], level: i32) -> Vec<u8> {
    todo!("common-container-files")
}
/// `limit` bounds the output, because the data may come from an untrusted file.
pub fn decompress(data: &[u8], limit: usize) -> io::Result<Vec<u8>> {
    todo!("common-container-files")
}

/// One file inside a tar archive, readable without unpacking. Names with `..` or a root are refused.
pub fn open_in_tar(archive: Arc<dyn RandomRead>, name: &str) -> io::Result<Arc<dyn RandomRead>> {
    todo!("common-container-files")
}
