// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/file_sys (archive_artic, artic_cache, secure_value_backend_artic, and the
// ArticRomFSReader of romfs_reader). Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-artic`: Artic Base: remote archives, cache, secure values and network loader.
//!
//! Archives, RomFS and secure values of a console that runs Artic Base. Every operation is a request that waits for the
//! console, so `is_slow` is true for all of it and `fs:USER` works on a thread. After the connection was lost each one
//! fails at once.
//!
//! Where this differs from the C++:
//!
//! - No lock is held while the console is asked, so a slow read does not keep `is_cached` waiting, which the emulation
//!   thread calls. What was read while the file changed is not kept.
//! - The cache forgets a file after it was changed and not before, and also when its size is set.
//! - A read that failed or came up short leaves nothing in the cache that looks like data.
//! - `is_cached` is false where `read` would ask the console all the same.
//! - An answer that is longer than what was asked for is an error. The C++ writes past the end of the buffer.

use crate::archive::{Archive, ArchiveDirectory, ArchiveFile, ArchiveId, ArchivePath, DirEntry, Mode};
use crate::romfs::RomFs;
use crate::save::{SecureValueBackend, artic_done, artic_path};
use crate::{LoadError, LoadResult};
use cal3ds_api::{KResult, ResultCode};
use cal3ds_common::host::LruCache;
use cal3ds_net::artic::{Client, Request, Response};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU32, Ordering::SeqCst};

#[cfg(test)]
pub(crate) mod fake_server;
#[cfg(test)]
mod tests;

/// Of `PerfArticEventBits` in [`Client::report_event`]: they turn on.
const EVENT_ON: u64 = 1 << 32;
/// A handle that was closed.
const CLOSED: i32 = -1;

/// The answer of a method that gives more than its result.
fn answer(response: Option<Response>) -> KResult<Response> {
    let response = response.ok_or(ResultCode::UNKNOWN)?;
    let code = ResultCode(response.result as u32);
    if code.is_error() { Err(code) } else { Ok(response) }
}

/// `IsSuccess`. Unlike for [`artic_done`], whose code goes to the game, a result above 0 is a success here.
fn succeeded(response: Option<Response>) -> bool {
    answer(response).is_ok()
}

/// Bytes of a file in one request. The rest of what the server can take is for the overhead.
fn chunk_size(client: &Client) -> KResult<usize> {
    const OVERHEAD: usize = 0x100;
    match client.max_request_size().saturating_sub(OVERHEAD).min(i32::MAX as usize) {
        0 => {
            log::error!("Artic: the server takes no more than {} bytes", client.max_request_size());
            Err(ResultCode::UNKNOWN)
        }
        size => Ok(size),
    }
}
/// `ReadFromArtic`. Stops at the first piece that comes up short.
fn read_remote(client: &Client, handle: i32, offset: u64, out: &mut [u8]) -> KResult<usize> {
    let mut done = 0;
    for part in out.chunks_mut(chunk_size(client)?) {
        let at = offset.wrapping_add(done as u64) as i64;
        let request = Request::new("FSFILE_Read").i32(handle).i64(at).i32(part.len() as i32);
        let response = answer(client.send(request))?;
        let data = response.buffer(0).unwrap_or_default();
        let Some(to) = part.get_mut(..data.len()) else {
            log::error!("Artic: the server sent {:#x} bytes instead of {:#x}", data.len(), part.len());
            return Err(ResultCode::UNKNOWN);
        };
        to.copy_from_slice(data);
        done += data.len();
        if data.len() != part.len() {
            break;
        }
    }
    Ok(done)
}
fn write_remote(client: &Client, handle: i32, offset: u64, data: &[u8], flags: i32) -> KResult<usize> {
    let mut done = 0;
    for part in data.chunks(chunk_size(client)?) {
        let at = offset.wrapping_add(done as u64) as i64;
        let request = Request::new("FSFILE_Write").i32(handle).i64(at).i32(part.len() as i32).i32(flags).buffer(part);
        let written = answer(client.send(request))?.value::<i32>(0).and_then(|written| usize::try_from(written).ok());
        let written = written.filter(|written| *written <= part.len()).ok_or(ResultCode::UNKNOWN)?;
        done += written;
        if written != part.len() {
            break;
        }
    }
    Ok(done)
}
fn remote_size(client: &Client, handle: i32) -> KResult<u64> {
    answer(client.send(Request::new("FSFILE_GetSize").i32(handle)))?.value(0).ok_or(ResultCode::UNKNOWN)
}

const PAGE_SIZE: usize = 4 << 10;
const PAGE_COUNT: usize = 256;
/// Longer reads are kept as a whole, not by page: they will hardly come again in another shape.
const MAX_PAGED: usize = 8 << 10;
/// Reads up to 1 MiB, and longer ones. At worst they take 512 and 160 MiB, which no real game comes near.
const BIG_COUNT: usize = 1024;
const MAX_BIG: usize = 1 << 20;
const VERY_BIG_COUNT: usize = 24;
/// From here on nothing is kept.
const MAX_VERY_BIG: usize = 10 << 20;

/// By offset and the length that was asked for. The data is shorter where the file ends.
type Reads = LruCache<(u64, usize), Vec<u8>>;

/// `ArticCache`: what was read of a remote file.
#[derive(Default)]
pub struct FileCache(Mutex<Cached>);

struct Cached {
    pages: Reads,
    big: Reads,
    very_big: Reads,
    size: Option<u64>,
    /// Counts how often everything was forgotten, so that what a read brings that began before is not kept.
    generation: u64,
}
impl Default for Cached {
    fn default() -> Self {
        let reads = |count| LruCache::new(count, Vec::new);
        let (pages, big, very_big) = (reads(PAGE_COUNT), reads(BIG_COUNT), reads(VERY_BIG_COUNT));
        Self { pages, big, very_big, size: None, generation: 0 }
    }
}
impl Cached {
    fn reads(&mut self, len: usize) -> &mut Reads {
        match len {
            PAGE_SIZE => &mut self.pages,
            ..MAX_BIG => &mut self.big,
            _ => &mut self.very_big,
        }
    }
}

impl FileCache {
    fn read(&self, client: &Client, handle: i32, offset: u64, out: &mut [u8]) -> KResult<usize> {
        let len = out.len();
        if len >= MAX_VERY_BIG {
            return read_remote(client, handle, offset, out);
        }
        if len > MAX_PAGED {
            return self.piece(client, handle, (offset, len), 0, out);
        }
        let mut done = 0;
        while done < len {
            let at = offset.wrapping_add(done as u64);
            let in_page = (at % PAGE_SIZE as u64) as usize;
            let wanted = (len - done).min(PAGE_SIZE - in_page);
            let page = (at - in_page as u64, PAGE_SIZE);
            let copied = self.piece(client, handle, page, in_page, &mut out[done..done + wanted])?;
            done += copied;
            if copied != wanted {
                break;
            }
        }
        Ok(done)
    }
    /// Fills `out` from `skip` on in the piece `key`, which is read if it is not there.
    fn piece(&self, client: &Client, handle: i32, key: (u64, usize), skip: usize, out: &mut [u8]) -> KResult<usize> {
        let mut copy = |data: &[u8]| {
            let data = data.get(skip..).unwrap_or_default();
            let len = data.len().min(out.len());
            out[..len].copy_from_slice(&data[..len]);
            len
        };
        let generation = {
            let mut cached = self.0.lock();
            if let Some(data) = cached.reads(key.1).get(&key) {
                return Ok(copy(data));
            }
            cached.generation
        };
        let mut data = vec![0; key.1];
        let len = read_remote(client, handle, key.0, &mut data)?;
        data.truncate(len);
        let copied = copy(&data);
        let mut cached = self.0.lock();
        if len != 0 && cached.generation == generation {
            *cached.reads(key.1).request(key).1 = data;
        }
        Ok(copied)
    }

    /// `CacheReady`. Long reads never count, although some are there.
    fn has(&self, offset: u64, len: usize) -> bool {
        if len == 0 || len > MAX_PAGED {
            return len == 0;
        }
        let cached = self.0.lock();
        let end = offset.saturating_add(len as u64);
        (offset - offset % PAGE_SIZE as u64..end)
            .step_by(PAGE_SIZE)
            .all(|page| cached.pages.contains(&(page, PAGE_SIZE)))
    }

    fn size(&self, client: &Client, handle: i32) -> KResult<u64> {
        let generation = {
            let cached = self.0.lock();
            if let Some(size) = cached.size {
                return Ok(size);
            }
            cached.generation
        };
        let size = remote_size(client, handle)?;
        let mut cached = self.0.lock();
        if cached.generation == generation {
            cached.size = Some(size);
        }
        Ok(size)
    }
    fn clear(&self) {
        let mut cached = self.0.lock();
        *cached = Cached { generation: cached.generation + 1, ..Cached::default() };
    }
}

/// Caches by archive and file path. A factory keeps one, so that reopening a file is fast.
#[derive(Default)]
pub struct Caches {
    files: Mutex<BTreeMap<Vec<u8>, Arc<FileCache>>>,
}
impl Caches {
    pub fn clear(&self) {
        self.files.lock().clear();
    }
    fn get(&self, key: &[u8]) -> Arc<FileCache> {
        let mut files = self.files.lock();
        if let Some(cache) = files.get(key) {
            return cache.clone();
        }
        files.entry(key.to_vec()).or_default().clone()
    }
    /// Not after [`clear`](Self::clear): then a read that has begun gives what it brings to nobody.
    fn forget(&self, key: &[u8]) {
        let cache = self.files.lock().get(key).cloned();
        if let Some(cache) = cache {
            cache.clear();
        }
    }
}
/// `PathsToVector`
fn cache_key(archive: &ArchivePath, file: &ArchivePath) -> Vec<u8> {
    let (archive_kind, file_kind) = (archive.kind() as u8, file.kind() as u8);
    [&[file_kind][..], &archive.as_binary(), &[archive_kind], &file.as_binary()].concat()
}

/// Tells how many files and directories of an archive are open, for the display of the traffic.
struct OpenFileReporter {
    client: Arc<Client>,
    event: u32,
    open: AtomicU32,
}
impl OpenFileReporter {
    fn report(&self, on: bool) {
        if self.event != 0 {
            self.client.report_event(u64::from(self.event) | if on { EVENT_ON } else { 0 });
        }
    }
    fn opened(&self) {
        if self.open.fetch_add(1, SeqCst) == 0 {
            self.report(true);
        }
    }
    fn closed(&self) {
        if self.open.fetch_sub(1, SeqCst) == 1 {
            self.report(false);
        }
    }
}

struct ArticArchive {
    client: Arc<Client>,
    /// `CLOSED` once it is.
    handle: AtomicI64,
    path: ArchivePath,
    reporter: Arc<OpenFileReporter>,
    caches: Arc<Caches>,
    clear_on_close: bool,
}

/// `event` is the traffic bit shown while a file is open.
pub fn open_archive(
    client: &Arc<Client>,
    id: ArchiveId,
    path: &ArchivePath,
    event: u32,
    caches: &Arc<Caches>,
    clear_on_close: bool,
) -> KResult<Box<dyn Archive>> {
    let request = Request::new("FSUSER_OpenArchive").i32(id as i32).buffer(artic_path(path));
    let handle = answer(client.send(request))?.value(0).ok_or(ResultCode::UNKNOWN)?;
    Ok(Box::new(ArticArchive {
        client: client.clone(),
        handle: AtomicI64::new(handle),
        path: path.clone(),
        reporter: Arc::new(OpenFileReporter { client: client.clone(), event, open: AtomicU32::new(0) }),
        caches: caches.clone(),
        clear_on_close,
    }))
}

impl ArticArchive {
    /// All methods but the first start with the archive.
    fn request(&self, method: &str) -> Request {
        Request::new(method).i64(self.handle.load(SeqCst))
    }
    fn request_for(&self, method: &str, path: &ArchivePath) -> Request {
        self.request(method).buffer(artic_path(path))
    }
    fn rename(&self, method: &str, from: &ArchivePath, to: &ArchivePath) -> KResult {
        let request = self.request_for(method, from).i64(self.handle.load(SeqCst)).buffer(artic_path(to));
        artic_done(self.client.send(request))
    }
    fn forget(&self, file: &ArchivePath) {
        self.caches.forget(&cache_key(&self.path, file));
    }
}
impl Archive for ArticArchive {
    fn name(&self) -> String {
        "ArticArchive".into()
    }
    fn open_file(&self, path: &ArchivePath, mode: Mode, attributes: u32) -> KResult<Box<dyn ArchiveFile>> {
        let request = self.request_for("FSUSER_OpenFile", path).i32(mode.0 as i32).i32(attributes as i32);
        let response = answer(self.client.send(request));
        let key = cache_key(&self.path, path);
        if mode.create() != 0 {
            self.caches.forget(&key);
        }
        let response = response?;
        let handle = response.value(0).ok_or(ResultCode::UNKNOWN)?;
        if let Some(size) = response.value(1) {
            self.caches.get(&key).0.lock().size = Some(size);
        }
        self.reporter.opened();
        Ok(Box::new(ArticFile {
            client: self.client.clone(),
            handle: AtomicI32::new(handle),
            reporter: self.reporter.clone(),
            caches: self.caches.clone(),
            key,
        }))
    }
    fn open_directory(&self, path: &ArchivePath) -> KResult<Box<dyn ArchiveDirectory>> {
        let response = answer(self.client.send(self.request_for("FSUSER_OpenDirectory", path)))?;
        let handle = response.value(0).ok_or(ResultCode::UNKNOWN)?;
        self.reporter.opened();
        Ok(Box::new(ArticDirectory { client: self.client.clone(), handle, reporter: self.reporter.clone() }))
    }
    fn delete_file(&self, path: &ArchivePath) -> KResult {
        let result = artic_done(self.client.send(self.request_for("FSUSER_DeleteFile", path)));
        self.forget(path);
        result
    }
    fn rename_file(&self, from: &ArchivePath, to: &ArchivePath) -> KResult {
        let result = self.rename("FSUSER_RenameFile", from, to);
        self.forget(from);
        self.forget(to);
        result
    }
    fn delete_directory(&self, path: &ArchivePath, recursively: bool) -> KResult {
        let method = if recursively { "FSUSER_DeleteDirectoryRec" } else { "FSUSER_DeleteDirectory" };
        let result = artic_done(self.client.send(self.request_for(method, path)));
        self.caches.clear();
        result
    }
    fn create_file(&self, path: &ArchivePath, size: u64, attributes: u32) -> KResult {
        let request = self.request_for("FSUSER_CreateFile", path).i32(attributes as i32).i64(size as i64);
        let result = artic_done(self.client.send(request));
        self.forget(path);
        result
    }
    fn create_directory(&self, path: &ArchivePath, attributes: u32) -> KResult {
        artic_done(self.client.send(self.request_for("FSUSER_CreateDirectory", path).i32(attributes as i32)))
    }
    fn rename_directory(&self, from: &ArchivePath, to: &ArchivePath) -> KResult {
        let result = self.rename("FSUSER_RenameDirectory", from, to);
        self.caches.clear();
        result
    }
    fn free_bytes(&self) -> u64 {
        // TODO of the C++: give the error to the game.
        let response = answer(self.client.send(self.request("FSUSER_GetFreeBytes")));
        response.ok().and_then(|response| response.value(0)).unwrap_or(0)
    }
    fn close(&self) {
        if self.handle.load(SeqCst) == i64::from(CLOSED) {
            return;
        }
        if self.clear_on_close {
            self.caches.clear();
        }
        if succeeded(self.client.send(self.request("FSUSER_CloseArchive"))) {
            self.handle.store(i64::from(CLOSED), SeqCst);
            self.reporter.report(false);
        }
    }
    fn control(&self, action: u32, input: &[u8], output: &mut [u8]) -> KResult {
        let request = self.request("FSUSER_ControlArchive").i32(action as i32).buffer(input).i32(output.len() as i32);
        control_result(self.client.send(request), output)
    }
    fn set_secure_value(&self, slot: u32, value: u64, flush: bool) -> KResult {
        let request = self.request("FSUSER_SetSaveDataSecureValue").i32(slot as i32).i64(value as i64).i8(flush.into());
        artic_done(self.client.send(request))
    }
    fn secure_value(&self, slot: u32) -> KResult<(bool, bool, u64)> {
        secure_value(self.client.send(self.request("FSUSER_GetSaveDataSecureValue").i32(slot as i32)))
    }
    fn is_slow(&self) -> bool {
        true
    }
}
/// Tries once more if the console refused to close it, and whatever it says, nobody has it open any more.
impl Drop for ArticArchive {
    fn drop(&mut self) {
        self.close();
        if self.handle.load(SeqCst) != i64::from(CLOSED) {
            self.reporter.report(false);
        }
    }
}

/// An answer without a buffer leaves the output as it is.
fn control_result(response: Option<Response>, output: &mut [u8]) -> KResult {
    let response = answer(response)?;
    if let Some(data) = response.buffer(0) {
        if data.len() != output.len() {
            return Err(ResultCode::UNKNOWN);
        }
        output.copy_from_slice(data);
    }
    artic_done(Some(response))
}
/// Exists, belongs to a game card, value. The value is at 8: the structure is that of a C compiler.
fn secure_value(response: Option<Response>) -> KResult<(bool, bool, u64)> {
    let [flags, value] = answer(response)?.value::<[[u8; 8]; 2]>(0).ok_or(ResultCode::UNKNOWN)?;
    Ok((flags[0] != 0, flags[1] != 0, u64::from_le_bytes(value)))
}

struct ArticFile {
    client: Arc<Client>,
    /// `CLOSED` once it is.
    handle: AtomicI32,
    reporter: Arc<OpenFileReporter>,
    caches: Arc<Caches>,
    /// The cache is looked up each time, because another session may have emptied all of them.
    key: Vec<u8>,
}
impl ArticFile {
    fn handle(&self) -> i32 {
        self.handle.load(SeqCst)
    }
    fn cache(&self) -> Arc<FileCache> {
        self.caches.get(&self.key)
    }
}
impl ArchiveFile for ArticFile {
    fn read(&self, offset: u64, out: &mut [u8]) -> KResult<usize> {
        // Up to the end of the file the console has the word.
        if offset.saturating_add(out.len() as u64) < self.size() {
            self.cache().read(&self.client, self.handle(), offset, out)
        } else {
            read_remote(&self.client, self.handle(), offset, out)
        }
    }
    fn write(&self, offset: u64, data: &[u8], flush: bool, update_time: bool) -> KResult<usize> {
        let flags = i32::from(flush) | i32::from(update_time) << 8;
        let result = write_remote(&self.client, self.handle(), offset, data, flags);
        // Writes come mostly at the end, so it does not matter that all of the file goes.
        self.caches.forget(&self.key);
        result
    }
    fn size(&self) -> u64 {
        self.cache().size(&self.client, self.handle()).unwrap_or(0)
    }
    fn set_size(&self, size: u64) -> bool {
        let request = Request::new("FSFILE_SetSize").i32(self.handle()).i64(size as i64);
        let is_set = succeeded(self.client.send(request));
        self.caches.forget(&self.key);
        is_set
    }
    fn flush(&self) {
        self.client.send(Request::new("FSFILE_Flush").i32(self.handle()));
    }
    fn close(&self) {
        if self.handle() != CLOSED && close_file(&self.client, self.handle()) {
            self.handle.store(CLOSED, SeqCst);
            self.reporter.closed();
        }
    }
    fn is_slow(&self) -> bool {
        true
    }
    fn is_cached(&self, offset: u64, len: usize) -> bool {
        let cache = self.cache();
        let size = cache.0.lock().size;
        size.is_some_and(|size| offset.saturating_add(len as u64) < size) && cache.has(offset, len)
    }
}
impl Drop for ArticFile {
    fn drop(&mut self) {
        self.close();
        if self.handle() != CLOSED {
            self.reporter.closed();
        }
    }
}
fn close_file(client: &Client, handle: i32) -> bool {
    succeeded(client.send(Request::new("FSFILE_Close").i32(handle)))
}

struct ArticDirectory {
    client: Arc<Client>,
    handle: i32,
    reporter: Arc<OpenFileReporter>,
}
impl ArchiveDirectory for ArticDirectory {
    fn read(&mut self, out: &mut [DirEntry]) -> usize {
        let request = Request::new("FSDIR_Read").i32(self.handle).i32(out.len() as i32);
        let Ok(response) = answer(self.client.send(request)) else { return 0 };
        let data = response.buffer(0).unwrap_or_default();
        let count = (data.len() / size_of::<DirEntry>()).min(out.len());
        let out: &mut [u8] = bytemuck::cast_slice_mut(&mut out[..count]);
        out.copy_from_slice(&data[..out.len()]);
        count
    }
    fn is_slow(&self) -> bool {
        true
    }
}
impl Drop for ArticDirectory {
    fn drop(&mut self) {
        self.client.send(Request::new("FSDIR_Close").i32(self.handle));
        self.reporter.closed();
    }
}

/// `ArticRomFSReader`: the RomFS of the title that the server has open.
pub struct ArticRomFs {
    client: Arc<Client>,
    /// `CLOSED` once it is.
    handle: AtomicI32,
    size: u64,
    cache: FileCache,
}
impl ArticRomFs {
    /// [`LoadError::NotUsed`] if the title has none.
    pub fn open(client: &Arc<Client>, update: bool) -> LoadResult<Arc<Self>> {
        // Here every result but 0 counts, not only errors.
        let ask = |request| match client.send(request) {
            None => Err(LoadError::Error),
            Some(response) if response.result != 0 => Err(LoadError::NotUsed),
            Some(response) => Ok(response),
        };
        let mut path = vec![0; 12];
        path[0] = if update { 5 } else { 0 };
        let request = Request::new("FSUSER_OpenFileDirectly")
            .i32(ArchiveId::SelfNcch as i32)
            .buffer(artic_path(&ArchivePath::Empty))
            .buffer(artic_path(&ArchivePath::Binary(path)))
            .i32(Mode::READ_ONLY.0 as i32)
            .i32(0);
        let handle = ask(request)?.value(0).ok_or(LoadError::Error)?;
        let handle = AtomicI32::new(handle);
        // From here on dropping it closes the file.
        let mut romfs = Self { client: client.clone(), handle, size: 0, cache: FileCache::default() };
        let size = ask(Request::new("FSFILE_GetSize").i32(romfs.handle.load(SeqCst)))?;
        romfs.size = size.value(0).ok_or(LoadError::Error)?;
        Ok(Arc::new(romfs))
    }
    /// For the end of the connection, which does not wait until the last session has let go of the file. Reads give
    /// nothing afterwards.
    pub fn close(&self) {
        let handle = self.handle.swap(CLOSED, SeqCst);
        if handle != CLOSED {
            close_file(&self.client, handle);
            self.cache.clear();
        }
    }
    fn clamp(&self, offset: u64, len: usize) -> usize {
        self.size.saturating_sub(offset).min(len as u64) as usize
    }
}
impl RomFs for ArticRomFs {
    fn size(&self) -> u64 {
        self.size
    }
    fn read(&self, offset: u64, out: &mut [u8]) -> usize {
        let len = self.clamp(offset, out.len());
        let handle = self.handle.load(SeqCst);
        if handle == CLOSED {
            return 0;
        }
        self.cache.read(&self.client, handle, offset, &mut out[..len]).unwrap_or(0)
    }
    fn allows_cached_reads(&self) -> bool {
        true
    }
    fn is_cached(&self, offset: u64, len: usize) -> bool {
        self.cache.has(offset, self.clamp(offset, len))
    }
}
impl Drop for ArticRomFs {
    fn drop(&mut self) {
        self.close();
    }
}
pub fn romfs(client: &Arc<Client>, update: bool) -> LoadResult<Arc<dyn RomFs>> {
    Ok(ArticRomFs::open(client, update)?)
}

pub fn secure_values(client: &Arc<Client>) -> Arc<dyn SecureValueBackend> {
    Arc::new(ArticSecureValues(client.clone()))
}
struct ArticSecureValues(Arc<Client>);
impl SecureValueBackend for ArticSecureValues {
    fn obsolete_get(&self, slot: u32, title_unique_id: u32, title_variation: u8) -> KResult<(bool, u64)> {
        let request = Request::new("FSUSER_ObsGetSaveDataSecureVal")
            .i32(slot as i32)
            .i32(title_unique_id as i32)
            .i8(title_variation as i8);
        secure_value(self.0.send(request)).map(|(exists, _, value)| (exists, value))
    }
    fn obsolete_set(&self, slot: u32, title_unique_id: u32, title_variation: u8, value: u64) -> KResult {
        let request = Request::new("FSUSER_ObsSetSaveDataSecureVal")
            .i64(value as i64)
            .i32(slot as i32)
            .i32(title_unique_id as i32)
            .i8(title_variation as i8);
        artic_done(self.0.send(request))
    }
    fn control(&self, action: u32, input: &[u8], output: &mut [u8]) -> KResult {
        let request =
            Request::new("FSUSER_ControlSecureSave").i32(action as i32).buffer(input).i32(output.len() as i32);
        control_result(self.0.send(request), output)
    }
    fn get_this(&self, slot: u32) -> KResult<(bool, bool, u64)> {
        secure_value(self.0.send(Request::new("FSUSER_GetThisSaveDataSecVal").i32(slot as i32)))
    }
    fn set_this(&self, slot: u32, value: u64) -> KResult {
        let request = Request::new("FSUSER_SetThisSaveDataSecVal").i32(slot as i32).i64(value as i64);
        artic_done(self.0.send(request))
    }
    fn is_slow(&self) -> bool {
        true
    }
}
