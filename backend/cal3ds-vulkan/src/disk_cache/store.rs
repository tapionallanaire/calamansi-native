// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-shader-disk-cache`: the files, as lists of entries that are only ever added to.
//!
//! An entry is a [`Header`], the payload, and a [`Footer`] with a hash of both. The app can be killed at any moment, so
//! the last entry may be half written: reading stops at the first entry that is not whole and cuts the file there. What
//! was gathered before it stays.

use super::LOG;
use bytemuck::{Pod, Zeroable, bytes_of, pod_read_unaligned};
use cal3ds_common::container::{compress, decompress};
use cal3ds_common::files::{self, HostFile, OpenMode};
use cal3ds_common::host::ThreadWorker;
use cal3ds_common::math::hash64;
use parking_lot::Mutex;
use std::borrow::Cow;
use std::io::{self, Write};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

/// Also of what a compressed payload may grow to.
const MAX_ENTRY_SIZE: usize = 4 * 1024 * 1024;
const AROUND: usize = size_of::<Header>() + size_of::<Footer>();

/// The numbers are in the files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum EntryKind {
    FileInfo,
    VertexConfig,
    VertexProgram,
    VertexSpirv,
    FragmentConfig,
    FragmentSpirv,
    GeometryConfig,
    GeometrySpirv,
    Pipeline,
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Header {
    version: u8,
    compressed: u8,
    kind: u16,
    /// Of the whole entry.
    size: u32,
    id: u64,
}
impl Header {
    const VERSION: u8 = 1;
}
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Footer {
    /// Of all before it.
    hash: u64,
}

pub struct Entry {
    /// An [`EntryKind`], or something else.
    kind: u16,
    pub id: u64,
    compressed: bool,
    payload: Range<usize>,
}
impl Entry {
    pub fn is(&self, kind: EntryKind) -> bool {
        self.kind == kind as u16
    }
}

/// A file as it was when it was read.
// ponytail: the whole file is in memory while it is loaded, some tens of megabytes for a title with thousands of
// shaders. Read it in windows, as the C++ does, if that is too much for a device.
pub struct Contents {
    data: Vec<u8>,
    pub entries: Vec<Entry>,
}
impl Contents {
    /// Cuts off what follows the last whole entry, also on disk, so that it can be added to.
    pub fn read(path: &Path) -> io::Result<Self> {
        let mut data = files::read(path)?;
        let mut entries = Vec::new();
        let mut end = 0;
        while let Some((entry, size)) = entry_at(&data[end..]) {
            let Range { start, end: payload_end } = entry.payload;
            entries.push(Entry { payload: end + start..end + payload_end, ..entry });
            end += size;
        }
        if end < data.len() {
            let dropped = data.len() - end;
            log::warn!(target: LOG, "Shader cache {} ends in an entry that was not written out: {dropped} bytes dropped, {end} kept", path.display());
            HostFile::open(path, OpenMode::ReadWrite)?.set_len(end as u64)?;
            data.truncate(end);
        }
        Ok(Self { data, entries })
    }
    /// `None` if it is damaged.
    pub fn payload(&self, entry: &Entry) -> Option<Cow<'_, [u8]>> {
        let stored = &self.data[entry.payload.clone()];
        if entry.compressed { decompress(stored, MAX_ENTRY_SIZE).ok().map(Cow::Owned) } else { Some(stored.into()) }
    }
    /// `None` also if it has another size.
    pub fn pod<T: Pod>(&self, entry: &Entry) -> Option<T> {
        let payload = self.payload(entry)?;
        (payload.len() == size_of::<T>()).then(|| pod_read_unaligned(&payload))
    }
    pub fn words(&self, entry: &Entry) -> Option<Vec<u32>> {
        let payload = self.payload(entry)?;
        (payload.len() % 4 == 0)
            .then(|| payload.as_chunks::<4>().0.iter().map(|word| u32::from_ne_bytes(*word)).collect())
    }
}

/// The entry that `data` begins with, and its size.
fn entry_at(data: &[u8]) -> Option<(Entry, usize)> {
    let header: Header = pod_read_unaligned(data.get(..size_of::<Header>())?);
    let size = header.size as usize;
    if header.version != Header::VERSION || !(AROUND..=MAX_ENTRY_SIZE).contains(&size) {
        return None;
    }
    let (hashed, footer) = data.get(..size)?.split_at(size - size_of::<Footer>());
    if pod_read_unaligned::<Footer>(footer).hash != hash64(hashed) {
        return None;
    }
    let payload = size_of::<Header>()..hashed.len();
    Some((Entry { kind: header.kind, id: header.id, compressed: header.compressed != 0, payload }, size))
}

/// Adds entries to a file, on a thread of its own. Dropping it waits until all are written.
pub struct Writer {
    worker: Arc<ThreadWorker>,
    /// `None` after an error: what follows a half-written entry could not be read again.
    file: Arc<Mutex<Option<HostFile>>>,
}
impl Writer {
    /// `mode` says whether the file is emptied first.
    pub fn open(worker: &Arc<ThreadWorker>, path: &Path, mode: OpenMode) -> io::Result<Self> {
        let file = HostFile::open(path, mode)?;
        Ok(Self { worker: worker.clone(), file: Arc::new(Mutex::new(Some(file))) })
    }
    pub fn append(&self, kind: EntryKind, id: u64, payload: Vec<u8>) {
        let file = self.file.clone();
        self.worker.queue(move || {
            let mut file = file.lock();
            let Some(open) = &mut *file else { return };
            // The first entry is read before anything is known of the file.
            let compressed = kind != EntryKind::FileInfo;
            let whole = payload.len();
            let payload = if compressed { compress(&payload, 0) } else { payload };
            let size = AROUND + payload.len();
            // Either would make the file unreadable: from here on, or as a whole.
            if size.max(whole) > MAX_ENTRY_SIZE {
                log::error!(target: LOG, "A shader of {whole} bytes is too large for the disk cache");
                return;
            }
            let (version, compressed) = (Header::VERSION, compressed.into());
            let header = Header { version, compressed, kind: kind as u16, size: size as u32, id };
            let mut entry = Vec::with_capacity(size);
            entry.extend_from_slice(bytes_of(&header));
            entry.extend_from_slice(&payload);
            entry.extend_from_slice(bytes_of(&Footer { hash: hash64(&entry) }));
            if let Err(error) = open.write_all(&entry) {
                log::error!(target: LOG, "Could not write to the shader cache {}: {error}", open.path().display());
                *file = None;
            }
        });
    }
    /// Waits for what was added, and says whether all of it is in the file.
    pub fn finish(self) -> bool {
        self.worker.wait_idle();
        self.file.lock().is_some()
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        // The worker leaves out what it has not begun when it goes.
        self.worker.wait_idle();
    }
}
