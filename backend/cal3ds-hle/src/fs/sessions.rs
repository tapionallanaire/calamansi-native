// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/fs (file, directory). Copyright Citra / Azahar Emulator Project
// contributors.
//! Unit `fs-user-service`: sessions of open files and directories.

use super::Fs;
use super::archives::{Source, aborts_speculation};
use super::user::HostTime;
use cal3ds_api::{KRef, KResult, ObjId, ResultCode, StateError, StateReader, StateWriter};
use cal3ds_common::logging::PROFILING;
use cal3ds_common::speculation;
use cal3ds_fs::archive::{ArchiveDirectory, ArchiveFile, ArchiveId, ArchivePath, DirEntry, Mode};
use cal3ds_fs::errors;
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::{INVALID_BUFFER_DESCRIPTOR, INVALID_HANDLE};
use cal3ds_kernel::framework::{ModuleId, Target};
use cal3ds_kernel::ipc::{ClientSession, Lane, MappedBuffer, Request, Wake};
use cal3ds_kernel::svc::wait_trace;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

/// In `Fs::PORTS`.
pub(super) const FILE_PORT: u16 = 1;
pub(super) const DIRECTORY_PORT: u16 = 2;
/// While Run-Ahead runs, reads up to this size end at once also if they are not cached.
const SYNC_READ_SIZE: u32 = 64 * 1024;

/// How a file was opened, for opening it again when a state is loaded.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Origin {
    pub archive: Source,
    pub path: ArchivePath,
    pub mode: Mode,
    pub attributes: u32,
}
/// All sessions on one file share it.
pub(super) struct File {
    pub file: Arc<dyn ArchiveFile>,
    /// `None` for one from another service.
    origin: Option<Origin>,
}
impl File {
    pub fn new(file: Arc<dyn ArchiveFile>, origin: Option<Origin>) -> Self {
        Self { file, origin }
    }
    fn name(&self) -> String {
        self.origin.as_ref().map_or_else(|| "a file of another service".into(), |origin| format!("{:?}", origin.path))
    }
}
/// `FileSessionSlot`: the part of a file that a session has.
#[derive(Clone, Copy, Debug)]
pub(super) struct Slot {
    pub object: u32,
    pub priority: u32,
    pub offset: u64,
    pub size: u64,
    pub subfile: bool,
}
pub(super) struct Directory {
    directory: Arc<Mutex<Box<dyn ArchiveDirectory>>>,
    archive: Source,
    path: ArchivePath,
}

/// A file that the guest gave to a service. Not for keeping: no state can be loaded while somebody has it.
pub struct SessionFile {
    pub file: Arc<dyn ArchiveFile>,
    /// Where the session's part starts.
    pub offset: u64,
    pub size: u64,
}

/// Stands for a file of a state that is not there any more.
struct Gone;
impl ArchiveFile for Gone {
    fn read(&self, _offset: u64, _out: &mut [u8]) -> KResult<usize> {
        Err(errors::FILE_NOT_FOUND)
    }
    fn write(&self, _offset: u64, _data: &[u8], _flush: bool, _update_time: bool) -> KResult<usize> {
        Err(errors::FILE_NOT_FOUND)
    }
    fn size(&self) -> u64 {
        0
    }
    fn set_size(&self, _size: u64) -> bool {
        false
    }
}
impl ArchiveDirectory for Gone {
    fn read(&mut self, _out: &mut [DirEntry]) -> usize {
        0
    }
}

/// The first `size` bytes. A size of the command that is above that of the buffer ends the C++.
pub(super) fn read_buffer(buffer: &MappedBuffer, size: u32) -> KResult<Vec<u8>> {
    if size > buffer.len() {
        log::error!(target: "Service.FS", "{size:#x} bytes are not in a buffer of {:#x}", buffer.len());
        return Err(INVALID_BUFFER_DESCRIPTOR);
    }
    let mut data = vec![0; size as usize];
    if size != 0 {
        buffer.read(0, &mut data)?;
    }
    Ok(data)
}

/// What a read asks for, after the session's offset.
#[derive(Clone, Copy)]
struct Span {
    offset: u64,
    len: u32,
}
impl Span {
    fn read(self, file: &dyn ArchiveFile, room: u32) -> KResult<Vec<u8>> {
        // Only a broken command asks for more than its buffer has room for, and then there is no need for memory that
        // the file cannot fill.
        let most = file.size().saturating_sub(self.offset).max(u64::from(room));
        let mut data = vec![0; u64::from(self.len).min(most) as usize];
        let read = file.read(self.offset, &mut data)?;
        data.truncate(read);
        Ok(data)
    }
}
/// Writes the reply of a read, with the data into the guest's memory.
fn reply_read(r: &mut Request, buffer: &MappedBuffer, data: KResult<Vec<u8>>) -> KResult {
    let (code, read) = match data {
        Ok(data) => {
            if !data.is_empty() {
                buffer.write(0, &data)?;
            }
            (ResultCode::SUCCESS, data.len() as u32)
        }
        Err(code) => (code, 0),
    };
    r.reply(code, 2, 2).raw(read).mapped(buffer);
    Ok(())
}
/// Every read of a file as it is handed to the game, where in its memory it goes and what its first bytes are. In builds
/// for profiling, with `Service.FS:Debug`.
fn log_read(name: &str, how: &str, span: Span, buffer: &MappedBuffer, data: &KResult<Vec<u8>>) {
    if let (true, Ok(data)) = (PROFILING, data) {
        let first: String = data.iter().take(8).map(|byte| format!("{byte:02X}")).collect();
        log::debug!(
            target: "Service.FS",
            "Read {name} {how}: offset {:#x} length {:#x} -> {:#x} bytes into {:08X} (buffer of {:#x}), first bytes {first}",
            span.offset,
            span.len,
            data.len(),
            buffer.address().0,
            buffer.len()
        );
    }
}

impl Fs {
    /// A new session with the whole file.
    pub(super) fn serve_file(&mut self, m: &mut Machine, module: ModuleId, file: File) -> KRef {
        let (object, size) = (self.new_object(), file.file.size());
        self.files.insert(object, file);
        self.connect_file(m, module, Slot { object, priority: 0, offset: 0, size, subfile: false })
    }
    pub(super) fn serve_sdmc_part(
        &mut self,
        m: &mut Machine,
        module: ModuleId,
        path: ArchivePath,
        offset: u64,
        size: u64,
    ) -> KResult<KRef> {
        let archive = Source { id: ArchiveId::Sdmc, path: ArchivePath::Empty, program_id: 0 };
        let origin = Origin { archive, path, mode: Mode::READ_ONLY, attributes: 0 };
        let file = File::new(self.reopen_file(Some(&origin))?, Some(origin));
        let object = self.new_object();
        self.files.insert(object, file);
        Ok(self.connect_file(m, module, Slot { object, priority: 0, offset, size, subfile: true }))
    }
    fn connect_file(&mut self, m: &mut Machine, module: ModuleId, slot: Slot) -> KRef {
        let client = m.connect_hle(Target { module, port: FILE_PORT, object: slot.object });
        // The module is on the stack, so nobody calls `Module::connected`.
        if let Some(server) = m.kernel.get::<ClientSession>(client.id()).and_then(|client| client.server) {
            self.slots.insert(server, slot);
        }
        client
    }
    pub(super) fn serve_directory(
        &mut self,
        m: &mut Machine,
        module: ModuleId,
        directory: Box<dyn ArchiveDirectory>,
        archive: Source,
        path: ArchivePath,
    ) -> KRef {
        let object = self.new_object();
        self.directories.insert(object, Directory { directory: Arc::new(Mutex::new(directory)), archive, path });
        m.connect_hle(Target { module, port: DIRECTORY_PORT, object })
    }
    fn new_object(&mut self) -> u32 {
        self.next_object += 1;
        self.next_object - 1
    }
    fn slot(&mut self, r: &Request) -> KResult<&mut Slot> {
        self.slots.get_mut(&r.session).ok_or(INVALID_HANDLE)
    }
    /// Another thread may have closed the session while a worker was busy. The command went well all the same.
    fn resized(&mut self, r: &Request, size: u64) {
        if let Some(slot) = self.slots.get_mut(&r.session) {
            slot.size = size;
        }
    }
    fn file(&self, r: &Request) -> KResult<&File> {
        self.files.get(&r.target.object).ok_or(INVALID_HANDLE)
    }

    pub(super) fn file_read(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let mut span = Span { offset: args.raw()?, len: args.raw()? };
        let buffer = args.mapped()?;
        let slot = *self.slot(r)?;
        if slot.subfile && u64::from(span.len) > slot.size {
            log::debug!(target: "Service.FS", "Trying to read beyond the subfile size, truncating");
            span.len = slot.size as u32;
        }
        span.offset = span.offset.wrapping_add(slot.offset);

        let file = self.file(r)?;
        let name = if PROFILING { file.name() } else { String::new() };
        let file = file.file.clone();
        let len = span.len as usize;
        let on_worker = file.is_slow() && !speculation::is_active();
        let is_cached = on_worker && file.is_cached(span.offset, len);
        if wait_trace::points_armed(m) {
            let Span { offset, len } = span;
            let details = format!("{name} offset={offset:#x} length={len:#x} cached={on_worker} ready={is_cached}");
            wait_trace::note_point(m, "FSQ", &details);
        }
        let delay = Duration::from_nanos(file.delays().read_ns(len));

        // Never on a worker because of `async_fs_operations`: most games read many small pieces, and the way to a thread
        // and back would take longer than the reads.
        if !on_worker {
            let data = span.read(&*file, buffer.len());
            log_read(&name, "at once", span, &buffer, &data);
            reply_read(r, &buffer, data)?;
            r.sleep(m, "file::read", Some(delay), Wake::default());
            return Ok(());
        }

        // The guest would notice, and a run that is to be the same each time has no worker to avoid.
        let may_hurry = self.run_ahead && !m.settings.deterministic_async_operations;
        let at_once = may_hurry && (is_cached || span.len <= SYNC_READ_SIZE);
        let inline = is_cached || at_once;
        let time = HostTime::start(m, inline);
        let room = buffer.len();
        r.run_async(
            m,
            Lane::Files,
            inline,
            move |_| {
                let data = span.read(&*file, room);
                let host = time.elapsed();
                let delay = if at_once { Duration::ZERO } else { delay.saturating_sub(host) };
                ((data, delay, host), delay)
            },
            move |m, r, (data, delay, host)| {
                log_read(&name, if is_cached { "from the cache" } else { "on a worker" }, span, &buffer, &data);
                if wait_trace::points_armed(m) {
                    let ms = |time: Duration| time.as_secs_f64() * 1000.0;
                    let details = format!(
                        "{name} offset={:#x} length={:#x} into={:08X} delay={:.3}ms host={:.3}ms {}",
                        span.offset,
                        span.len,
                        buffer.address().0,
                        ms(delay),
                        ms(host),
                        if is_cached { "cache" } else { "worker" }
                    );
                    wait_trace::note_point(m, "FSD", &details);
                }
                reply_read(r, &buffer, data)
            },
        );
        Ok(())
    }

    pub(super) fn file_write(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (offset, len, flags) = (args.raw::<u64>()?, args.raw::<u32>()?, args.raw::<u32>()?);
        let buffer = args.mapped()?;
        if self.slot(r)?.subfile {
            r.reply(errors::UNSUPPORTED_OPEN_FLAGS, 2, 2).raw(0u32).mapped(&buffer);
            return Ok(());
        }
        // Run-Ahead goes back and the real frame writes.
        if aborts_speculation() {
            r.reply(ResultCode::SUCCESS, 2, 2).raw(len).mapped(&buffer);
            return Ok(());
        }
        let (flush, update_time) = (flags & 0xFF != 0, flags & 0xFF00 != 0);
        let file = self.file(r)?.file.clone();
        // On a worker only if it is slow, for the same reason as reads.
        let inline = !file.is_slow();
        let source = buffer.clone();
        self.run(
            m,
            r,
            inline,
            move || {
                let written = read_buffer(&source, len).and_then(|data| file.write(offset, &data, flush, update_time));
                ((written, file.size()), Duration::ZERO)
            },
            move |fs, _, r, (written, size)| {
                fs.resized(r, size);
                let (code, written) = written.map_or_else(|code| (code, 0), |len| (ResultCode::SUCCESS, len as u32));
                r.reply(code, 2, 2).raw(written).mapped(&buffer);
                Ok(())
            },
        )
    }

    pub(super) fn file_get_size(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let size = self.slot(r)?.size;
        r.reply(ResultCode::SUCCESS, 3, 0).raw(size);
        Ok(())
    }
    pub(super) fn file_set_size(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let size: u64 = r.args().raw()?;
        self.whole_file(r)?;
        if aborts_speculation() {
            r.reply_ok();
            return Ok(());
        }
        let file = self.file(r)?.file.clone();
        let inline = !file.is_slow() && !m.settings.async_fs_operations;
        self.run(
            m,
            r,
            inline,
            move || (file.set_size(size), Duration::ZERO),
            move |fs, _, r, resized| {
                if !resized {
                    return Err(errors::INSUFFICIENT_SPACE);
                }
                fs.resized(r, size);
                r.reply_ok();
                Ok(())
            },
        )
    }
    /// Subfiles cannot be written to, flushed or given another size.
    fn whole_file(&mut self, r: &Request) -> KResult {
        if self.slot(r)?.subfile { Err(errors::UNSUPPORTED_OPEN_FLAGS) } else { Ok(()) }
    }
    pub(super) fn file_close(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        // TODO of the C++: only close the file if this session is the only one left.
        let sessions = self.slots.values().filter(|slot| slot.object == r.target.object).count();
        if sessions > 1 {
            log::warn!(target: "Service.FS", "Closing File backend but {sessions} clients still connected");
        }
        self.on_file(m, r, |file| file.close())
    }
    pub(super) fn file_flush(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.whole_file(r)?;
        self.on_file(m, r, |file| file.flush())
    }
    fn on_file(&mut self, m: &mut Machine, r: &mut Request, work: fn(&dyn ArchiveFile)) -> KResult {
        let file = self.file(r)?.file.clone();
        let inline = !file.is_slow() && !m.settings.async_fs_operations;
        self.run(
            m,
            r,
            inline,
            move || (work(&*file), Duration::ZERO),
            |_, _, r, ()| {
                r.reply_ok();
                Ok(())
            },
        )
    }
    pub(super) fn file_set_priority(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let priority = r.args().raw()?;
        self.slot(r)?.priority = priority;
        r.reply_ok();
        Ok(())
    }
    pub(super) fn file_get_priority(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let priority = self.slot(r)?.priority;
        r.reply(ResultCode::SUCCESS, 2, 0).raw(priority);
        Ok(())
    }

    /// Another session on the same file, always with the whole of it.
    pub(super) fn file_open_link_file(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FS", "(STUBBED) File command OpenLinkFile {}", self.file(r)?.name());
        let (slot, size) = (*self.slot(r)?, self.file(r)?.file.size());
        let link = self.connect_file(m, r.target.module, Slot { offset: 0, size, subfile: false, ..slot });
        r.reply(ResultCode::SUCCESS, 1, 2).move_object(link);
        Ok(())
    }
    /// A session on a part of the file. The part of a part does not exist.
    pub(super) fn file_open_sub_file(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (offset, size) = (args.raw::<i64>()?, args.raw::<i64>()?);
        let slot = *self.slot(r)?;
        let part = match (u64::try_from(offset), u64::try_from(size)) {
            _ if slot.subfile => Err(errors::UNSUPPORTED_OPEN_FLAGS),
            // Two numbers of 63 bits, so the sum fits.
            (Ok(offset), Ok(size)) if offset + size <= slot.size => Ok(Slot { offset, size, subfile: true, ..slot }),
            _ => Err(errors::WRITE_BEYOND_END),
        };
        let session = part.map(|part| self.connect_file(m, r.target.module, part));
        reply_session(r, session);
        Ok(())
    }

    fn directory(&self, r: &Request) -> KResult<Arc<Mutex<Box<dyn ArchiveDirectory>>>> {
        Ok(self.directories.get(&r.target.object).ok_or(INVALID_HANDLE)?.directory.clone())
    }
    pub(super) fn directory_read(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let count: u32 = args.raw()?;
        let buffer = args.mapped()?;
        let directory = self.directory(r)?;
        // Those that have no room come with the next read. The C++ ends if there are any.
        let count = (count as usize).min(buffer.len() as usize / size_of::<DirEntry>());
        let (inline, out) = (!m.settings.async_fs_operations, buffer.clone());
        self.run(
            m,
            r,
            inline,
            move || {
                let mut entries: Vec<DirEntry> = bytemuck::zeroed_vec(count);
                let read = directory.lock().read(&mut entries);
                let written = out.write(0, bytemuck::cast_slice(&entries[..read]));
                (written.map(|()| read as u32), Duration::ZERO)
            },
            move |_, _, r, read| {
                r.reply(ResultCode::SUCCESS, 2, 2).raw(read?).mapped(&buffer);
                Ok(())
            },
        )
    }
    /// A directory holds nothing of the host, so there is nothing to close.
    pub(super) fn directory_close(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let inline = !m.settings.async_fs_operations;
        self.run(
            m,
            r,
            inline,
            || ((), Duration::ZERO),
            |_, _, r, ()| {
                r.reply_ok();
                Ok(())
            },
        )
    }

    pub(super) fn save_sessions(&self, w: &mut StateWriter<'_>) {
        w.pod(&self.next_object);
        w.pod(&(self.files.len() as u32));
        for (object, File { file, origin }) in &self.files {
            w.pod(object);
            w.flag(origin.is_some());
            if let Some(origin) = origin {
                origin.archive.save(w);
                cal3ds_api::State::save(&origin.path, w);
                w.pod(&[origin.mode.0, origin.attributes]);
            }
            w.section(*b"FILE", 1, |w| file.save(w));
        }
        w.pod(&(self.slots.len() as u32));
        for (session, slot) in &self.slots {
            w.pod(session);
            w.pod(&[slot.object, slot.priority, slot.subfile.into()]);
            w.pod(&[slot.offset, slot.size]);
        }
        w.pod(&(self.directories.len() as u32));
        for (object, directory) in &self.directories {
            w.pod(object);
            directory.archive.save(w);
            cal3ds_api::State::save(&directory.path, w);
            w.section(*b"DIR ", 1, |w| directory.directory.lock().save(w));
        }
    }
    /// After the archives.
    pub(super) fn load_sessions(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let load_path = |r: &mut StateReader<'_>| {
            let mut path = ArchivePath::Invalid;
            cal3ds_api::State::load(&mut path, r).map(|()| path)
        };
        self.next_object = r.pod()?;
        let mut files = BTreeMap::new();
        for _ in 0..r.pod::<u32>()? {
            let object = r.pod()?;
            let origin = if r.flag()? {
                let (archive, path) = (Source::read(r)?, load_path(r)?);
                let [mode, attributes] = r.pod()?;
                Some(Origin { archive, path, mode: Mode(mode), attributes })
            } else {
                None
            };
            let same = self.files.remove(&object).filter(|file| file.origin == origin);
            let mut file = same.unwrap_or_else(|| {
                let file = self.reopen_file(origin.as_ref()).unwrap_or_else(|code| {
                    log::error!(target: "Service.FS", "could not open {origin:?} of the state: {code:?}");
                    Arc::new(Gone)
                });
                File { file, origin }
            });
            // Workers are done before a state is loaded, so nobody else has it.
            let own = Arc::get_mut(&mut file.file).ok_or(StateError::Invalid("a file is in use"))?;
            r.section(*b"FILE", |r, _| own.load(r))?;
            files.insert(object, file);
        }
        self.files = files;
        let slots = (0..r.pod::<u32>()?).map(|_| {
            let session: ObjId = r.pod()?;
            let [object, priority, subfile] = r.pod()?;
            let [offset, size] = r.pod()?;
            Ok((session, Slot { object, priority, offset, size, subfile: subfile != 0 }))
        });
        self.slots = slots.collect::<Result<_, StateError>>()?;
        let mut directories = BTreeMap::new();
        for _ in 0..r.pod::<u32>()? {
            let object = r.pod()?;
            let (archive, path) = (Source::read(r)?, load_path(r)?);
            let same = self.directories.remove(&object).filter(|old| old.archive == archive && old.path == path);
            let directory = same.unwrap_or_else(|| {
                let opened = self.archives.reopen(&archive).and_then(|archive| archive.open_directory(&path));
                let opened = opened.unwrap_or_else(|code| {
                    log::error!(target: "Service.FS", "could not open {path:?} of the state: {code:?}");
                    Box::new(Gone)
                });
                Directory { directory: Arc::new(Mutex::new(opened)), archive, path }
            });
            r.section(*b"DIR ", |r, _| directory.directory.lock().load(r))?;
            directories.insert(object, directory);
        }
        self.directories = directories;
        Ok(())
    }
    fn reopen_file(&self, origin: Option<&Origin>) -> KResult<Arc<dyn ArchiveFile>> {
        let origin = origin.ok_or(ResultCode::UNKNOWN)?;
        let mut mode = origin.mode;
        mode.set_create(0);
        let archive = self.archives.reopen(&origin.archive)?;
        Ok(archive.open_file(&origin.path, mode, origin.attributes)?.into())
    }
}

/// The reply of what opens something: its session, or a null handle.
pub(super) fn reply_session(r: &mut Request, session: KResult<KRef>) {
    let (code, session) = session.map_or_else(|code| (code, None), |session| (ResultCode::SUCCESS, Some(session)));
    r.reply(code, 1, 2).move_objects(vec![session]);
}
