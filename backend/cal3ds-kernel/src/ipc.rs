// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle (ipc.h, ipc_helpers.h) and src/core/hle/kernel (hle_ipc, ipc, client_port,
// client_session, server_port, server_session, session, ipc_debugger/recorder). Copyright Citra / Azahar Emulator
// Project contributors.
//! Unit `kernel-ipc`: IPC: command buffers, HLE request context, LLE translation, ports and sessions, recorder.
//!
//! Ports, sessions, command buffer translation, and the request that an HLE handler works on.
//!
//! A handler reads its arguments, does the work and replies:
//! ```ignore
//! fn read(file: &mut Fs, m: &mut Machine, r: &mut Request) -> KResult {
//!     let mut args = r.args();
//!     let (offset, len) = (args.raw::<u64>()?, args.raw::<u32>()?);
//!     let buffer = args.mapped()?;
//!     let done = file.read(offset, len, &buffer)?;          // an `Err` becomes the error reply
//!     r.reply(ResultCode::SUCCESS, 2, 2).raw(done).mapped(&buffer);
//!     Ok(())
//! }
//! ```
//!
//! What this module does for others:
//!
//! - After each SVC and each round of events, before a core runs: [`Machine::deliver_wakes`], which also does
//!   [`Machine::run_deferred`]. A thread that woke in a request has no reply before that.
//! - After service calls and at VBlank: [`Machine::collect`].
//! - `svcReplyAndReceive`: [`Machine::translate_command_buffer`] for the reply, `Machine::receive_request` for what
//!   comes next. `svcAcceptSession`: [`Kernel::accept`].
//! - The framework tells the recorder of the command it found: [`Request::note_command`].

mod recorder;
mod sessions;
#[cfg(test)]
mod tests;
mod translate;
mod work;

pub use recorder::{IpcRecord, IpcState, RecordStatus};
pub use sessions::{ClientPort, ClientSession, ServerPort, ServerSession};
pub use translate::MappedContext;
pub use work::Lane;

use crate::Machine;
use crate::errors::INVALID_BUFFER_DESCRIPTOR;
use crate::framework::{ModuleId, Target};
use crate::kernel::Kernel;
use crate::objects::{Reset, Thread, ThreadStatus, WakeAction};
use crate::process::{Process, perm};
use cal3ds_api::{
    ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ObjId, PAddr, Pod, ResultCode, StateError, StateReader,
    StateWriter, VAddr,
};
use cal3ds_mem::{AddressSpace, GuestMemory};
use std::sync::Arc;
use std::time::Duration;

/// Words of a command buffer.
pub const COMMAND_WORDS: usize = 64;
/// Offset of the command buffer in thread-local storage, and of the static buffer descriptors.
pub const COMMAND_OFFSET: u32 = 0x80;
pub const STATIC_BUFFERS_OFFSET: u32 = 0x100;
/// Static buffers of a thread.
pub const MAX_STATIC_BUFFERS: usize = 16;

/// A command that is longer than the buffer, or a handle descriptor that goes past the end of its command.
const COMMAND_TOO_LARGE: ResultCode =
    ResultCode::new(54, ErrorModule::OS, ErrorSummary::InvalidState, ErrorLevel::Status);
/// Stands where the kernel puts the address of a static buffer.
const NO_ADDRESS_YET: u32 = 0xDEAD_C0DE;

/// Builds a header: command id, words of normal and of translate parameters.
pub const fn header(id: u16, normal: u32, translate: u32) -> u32 {
    ((id as u32) << 16) | ((normal & 0x3F) << 6) | (translate & 0x3F)
}
/// Descriptors of translate parameters.
pub const fn copy_handles(count: u32) -> u32 {
    (count - 1) << 26
}
pub const fn move_handles(count: u32) -> u32 {
    MOVE_ONE | ((count - 1) << 26)
}
pub const CALLING_PID: u32 = 0x20;
pub const fn static_buffer(size: u32, id: u8) -> u32 {
    0x2 | ((id as u32 & 0xF) << 10) | (size << 14)
}
/// `permissions`: 1 read, 2 write.
pub const fn mapped_buffer(size: u32, permissions: u32) -> u32 {
    0x8 | ((permissions & 3) << 1) | (size << 4)
}
/// The next word is the physical address of a table in the base region.
pub const fn pxi_buffer(size: u32, id: u8, read_only: bool) -> u32 {
    0x4 | ((read_only as u32) << 1) | ((id as u32 & 0xF) << 4) | (size << 8)
}

const MOVE_ONE: u32 = 0x10;

/// What a descriptor says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Descriptor {
    Handles {
        count: usize,
        moved: bool,
    },
    CallingPid,
    Static {
        id: usize,
        size: usize,
    },
    Mapped {
        size: u32,
        permissions: u32,
    },
    /// PXI buffers and what does not exist. The C++ logs them and goes on with their next word as if it was a
    /// descriptor. Here that word is passed on as it is, so that what follows is understood.
    Other,
}

impl Descriptor {
    /// The order of the checks matters: buffers have rights in the bits that tell handles apart, and a mapped buffer in
    /// the one of a PXI buffer.
    fn of(raw: u32) -> Self {
        if raw & 0xF == 0 {
            let count = (raw >> 26) as usize + 1;
            match raw & 0x30 {
                0x00 => Self::Handles { count, moved: false },
                0x10 => Self::Handles { count, moved: true },
                CALLING_PID => Self::CallingPid,
                _ => Self::Other,
            }
        } else if raw & 0x8 != 0 {
            Self::Mapped { size: raw >> 4, permissions: (raw >> 1) & 3 }
        } else if raw & 0x4 != 0 {
            Self::Other
        } else {
            Self::Static { id: (raw >> 10) as usize & 0xF, size: (raw >> 14) as usize }
        }
    }
}

type Words = [u32; COMMAND_WORDS];

/// Where the translate parameters of a command start and end.
fn extent(header: u32) -> KResult<(usize, usize)> {
    let start = 1 + (header as usize >> 6 & 0x3F);
    let end = start + (header as usize & 0x3F);
    if end > COMMAND_WORDS {
        log::error!("Command {header:#010X} does not fit into the command buffer");
        return Err(COMMAND_TOO_LARGE);
    }
    Ok((start, end))
}

/// Goes through the translate parameters of a command: calls `each` with a descriptor, its raw value, and the word or
/// words that belong to it, for it to change.
fn translate(cmd: &mut Words, mut each: impl FnMut(Descriptor, u32, &mut [u32]) -> KResult) -> KResult {
    let (mut at, end) = extent(cmd[0])?;
    while at < end {
        let raw = cmd[at];
        let descriptor = Descriptor::of(raw);
        let (first, words) = (at + 1, if let Descriptor::Handles { count, .. } = descriptor { count } else { 1 });
        // The C++ lets a buffer's word be the one behind the end of the command. Only for handles it checks.
        let limit = if matches!(descriptor, Descriptor::Handles { .. }) { end } else { COMMAND_WORDS };
        if first + words > limit {
            log::error!("Descriptor {raw:#010X} goes past the end of its command");
            return Err(COMMAND_TOO_LARGE);
        }
        if descriptor == Descriptor::Other {
            log::error!("Unsupported descriptor {raw:#010X}");
        }
        at = first + words;
        each(descriptor, raw, &mut cmd[first..at])?;
    }
    Ok(())
}

/// Plain data that a sleeping request needs when it goes on, so that it can be saved. `tag` is the
/// module's own number.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wake {
    pub tag: u16,
    pub data: Vec<u8>,
}

/// An IPC request to a module. While its thread sleeps it is kept in `Thread::request`.
///
/// In its words a handle is an index into `objects`, and the address of a mapped buffer one into `mapped`: services
/// have no handle table and no address space.
pub struct Request {
    cmd: Words,
    cursor: usize,
    pub session: ObjId,
    pub thread: ObjId,
    pub process: ObjId,
    pub target: Target,
    /// Objects that the command sent, and then those that the reply sends.
    objects: Vec<Option<KRef>>,
    statics: [Vec<u8>; MAX_STATIC_BUFFERS],
    mapped: Vec<MappedBuffer>,
    sleeping: Option<Wake>,
    /// Second half of `run_async`; cannot be saved.
    finish: Option<work::Finish>,
}

impl Request {
    /// Translates the command buffer of `thread`: takes objects out of its handle table and copies
    /// static buffers.
    pub fn from_guest(m: &mut Machine, session: ObjId, thread: ObjId, target: Target) -> KResult<Self> {
        let client = m.kernel.end_of(thread)?;
        let process = client.process;
        let mut request = Self {
            cmd: [0; COMMAND_WORDS],
            cursor: 1,
            session,
            thread,
            process,
            target,
            objects: Vec::new(),
            statics: Default::default(),
            mapped: Vec::new(),
            sleeping: None,
            finish: None,
        };
        client.space.read_block(client.buffer, bytemuck::cast_slice_mut(&mut request.cmd));
        let original = request.cmd;
        let Self { cmd, objects, statics, mapped, .. } = &mut request;
        translate(cmd, |descriptor, raw, words| {
            match descriptor {
                Descriptor::Handles { .. } => {
                    for word in words {
                        let handle = std::mem::replace(word, objects.len() as u32);
                        let object = m.kernel.resolve(process, handle).ok();
                        if object.is_none() && handle != 0 {
                            // The C++ ends the program. The console sends a null handle.
                            log::error!("Command {:#010X} has the bad handle {handle:#010X}", original[0]);
                        }
                        // As the C++ compares the whole word, several handles under one descriptor stay open.
                        if raw == MOVE_ONE && object.is_some() {
                            let _ = m.kernel.close_handle(process, handle);
                        }
                        objects.push(object);
                    }
                }
                Descriptor::CallingPid => words[0] = m.kernel.get::<Process>(process).map_or(0, |process| process.id),
                Descriptor::Static { id, size } => {
                    statics[id] = vec![0; size];
                    client.space.read_block(VAddr(words[0]), &mut statics[id]);
                }
                Descriptor::Mapped { size, permissions } => {
                    let index = mapped.len() as u32;
                    let address = VAddr(std::mem::replace(&mut words[0], index));
                    let space = Some(client.space.clone());
                    mapped.push(MappedBuffer { space, address, len: size, permissions, index });
                }
                Descriptor::Other => {}
            }
            Ok(())
        })?;
        m.kernel.record_request(thread, None, &original, &request.cmd);
        Ok(request)
    }
    /// Writes the reply and the static buffers into the thread's TLS.
    pub fn write_back(&mut self, m: &mut Machine) -> KResult {
        let client = m.kernel.end_of(self.thread)?;
        let mut out = self.cmd;
        translate(&mut out, |descriptor, _, words| {
            match descriptor {
                // Services have no handles, so there is nothing to close for a moved one.
                Descriptor::Handles { .. } => {
                    for word in words {
                        let object = self.objects.get(*word as usize).ok_or_else(|| {
                            log::error!("Reply {:#010X} has no object {word}", self.cmd[0]);
                            INVALID_BUFFER_DESCRIPTOR
                        })?;
                        *word = match object {
                            Some(object) => m.kernel.open_handle(client.process, object.clone())?,
                            None => 0,
                        };
                    }
                }
                Descriptor::Static { id, .. } => words[0] = client.receive_static(id, &self.statics[id])?.0,
                Descriptor::Mapped { .. } => {
                    let buffer = self.mapped.get(words[0] as usize).ok_or_else(|| {
                        log::error!("Reply {:#010X} has no mapped buffer {}", self.cmd[0], words[0]);
                        INVALID_BUFFER_DESCRIPTOR
                    })?;
                    words[0] = buffer.address.0;
                }
                Descriptor::CallingPid => log::error!("Reply {:#010X} asks for a process id", self.cmd[0]),
                Descriptor::Other => {}
            }
            Ok(())
        })?;
        let (_, end) = extent(out[0])?;
        client.space.write_block(client.buffer, bytemuck::cast_slice(&out[..end]));
        m.kernel.record_reply(self.thread, &self.cmd, &out);
        Ok(())
    }
    pub fn command_id(&self) -> u16 {
        (self.cmd[0] >> 16) as u16
    }
    pub fn words(&self) -> &[u32; COMMAND_WORDS] {
        &self.cmd
    }

    /// Reads arguments in order, starting after the header.
    pub fn args(&mut self) -> Args<'_> {
        self.cursor = 1;
        Args(self)
    }
    /// Starts the reply. `normal` counts the result word; `normal` and `translate` go into the header.
    pub fn reply(&mut self, result: ResultCode, normal: u32, translate: u32) -> Reply<'_> {
        // The words of the command are overwritten from here on, so its objects cannot be reached any more.
        self.objects.clear();
        self.cmd[0] = header(self.command_id(), normal, translate);
        self.cursor = 1;
        let mut reply = Reply(self);
        reply.raw(result.0);
        reply
    }
    /// The whole reply of most setters.
    pub fn reply_ok(&mut self) {
        self.reply(ResultCode::SUCCESS, 1, 0);
    }
    /// What becomes of the `Err` of a handler.
    fn reply_error(&mut self, result: KResult) {
        if let Err(code) = result {
            self.reply(code, 1, 0);
        }
    }

    /// Puts the client thread to sleep. `Module::woken` gets `wake` once the returned event is signalled
    /// or the timeout is over, and writes the reply then. The handler returns `Ok` without a reply. A timeout of 0 is
    /// none: `Kernel::wait_on` gets -1 for both, because the C++ schedules a wakeup only for one above 0.
    ///
    /// A handler that only wants its reply to be late writes it before or after this, and leaves `woken` as it is.
    /// `woken` itself cannot sleep again, as in the C++: its thread is ready by then.
    pub fn sleep(&mut self, m: &mut Machine, why: &'static str, timeout: Option<Duration>, wake: Wake) -> KRef {
        let event = m.kernel.create_event(Reset::OneShot, &format!("HLE Pause Event: {why}"));
        self.sleeping = Some(wake);
        self.wait(m, vec![event.clone()], timeout.unwrap_or_default());
        event
    }
    fn wait(&self, m: &mut Machine, objects: Vec<KRef>, timeout: Duration) {
        let status = m.kernel.get::<Thread>(self.thread).map(|thread| thread.status);
        if status != Some(ThreadStatus::Running) {
            log::error!("Command {:#010X} puts a thread to sleep that is {status:?}", self.cmd[0]);
        }
        let ns = i64::try_from(timeout.as_nanos()).ok().filter(|ns| *ns > 0).unwrap_or(-1);
        m.kernel.wait_on(&mut m.timing, self.thread, objects, ThreadStatus::WaitHle, WakeAction::Hle, ns);
    }
    /// The module's reply is not written yet: the thread sleeps or waits for async work.
    pub fn is_pending(&self) -> bool {
        self.sleeping.is_some() || self.finish.is_some()
    }

    /// For a thread that sleeps in this request. `finish` cannot be saved: a state is only taken without async work.
    pub(crate) fn save_state(&self, w: &mut StateWriter<'_>) {
        debug_assert!(self.finish.is_none());
        w.pod(&self.cmd);
        w.pod(&[self.session, self.thread, self.process]);
        w.pod(&[self.target.module.0, self.target.port]);
        w.pod(&self.target.object);
        w.pod(&(self.objects.len() as u32));
        self.objects.iter().for_each(|object| w.object(object.as_ref()));
        self.statics.iter().for_each(|data| w.slice(data));
        w.pod(&(self.mapped.len() as u32));
        for buffer in &self.mapped {
            w.pod(&[buffer.address.0, buffer.len, buffer.permissions]);
        }
        w.flag(self.sleeping.is_some());
        if let Some(wake) = &self.sleeping {
            w.pod(&wake.tag);
            w.slice(&wake.data);
        }
    }
    /// The process may come later in the state, so mapped buffers get its memory when the thread wakes.
    pub(crate) fn load_state(r: &mut StateReader<'_>, _mem: &Arc<GuestMemory>) -> Result<Self, StateError> {
        let cmd = r.pod()?;
        let [session, thread, process] = r.pod()?;
        let [module, port] = r.pod()?;
        let target = Target { module: ModuleId(module), port, object: r.pod()? };
        let objects = (0..r.pod::<u32>()?).map(|_| r.object()).collect::<Result<_, _>>()?;
        let mut statics: [Vec<u8>; MAX_STATIC_BUFFERS] = Default::default();
        for data in &mut statics {
            *data = r.vec()?;
        }
        let mapped = (0..r.pod::<u32>()?).map(|index| {
            let [address, len, permissions] = r.pod()?;
            Ok(MappedBuffer { space: None, address: VAddr(address), len, permissions, index })
        });
        let mapped = mapped.collect::<Result<_, _>>()?;
        let sleeping = if r.flag()? { Some(Wake { tag: r.pod()?, data: r.vec()? }) } else { None };
        Ok(Self { cmd, cursor: 1, session, thread, process, target, objects, statics, mapped, sleeping, finish: None })
    }
}

/// Arguments of a command. An argument of the wrong kind gives `INVALID_BUFFER_DESCRIPTOR`.
///
/// Reading past the end of a command that is shorter than it should be gives what the thread has there, as on the
/// console; past the end of the buffer it is an error.
pub struct Args<'a>(&'a mut Request);

impl Args<'_> {
    /// A `T` from as many words as it needs; 64-bit values are not aligned.
    pub fn raw<T: Pod>(&mut self) -> KResult<T> {
        let bytes: &[u8] = bytemuck::cast_slice(self.0.cmd.get(self.0.cursor..).unwrap_or_default());
        let value = bytes.get(..size_of::<T>()).ok_or(INVALID_BUFFER_DESCRIPTOR)?;
        self.0.cursor += size_of::<T>().div_ceil(4);
        Ok(bytemuck::pod_read_unaligned(value))
    }
    pub fn flag(&mut self) -> KResult<bool> {
        Ok(self.raw::<u32>()? & 0xFF != 0)
    }
    pub fn skip(&mut self, words: usize) {
        self.0.cursor += words;
    }
    fn wrong<T>(&self, descriptor: u32, want: &str) -> KResult<T> {
        log::error!("Command {:#010X}: {descriptor:#010X} is not {want}", self.0.cmd[0]);
        Err(INVALID_BUFFER_DESCRIPTOR)
    }
    pub fn pid(&mut self) -> KResult<u32> {
        match self.raw()? {
            CALLING_PID => self.raw(),
            other => self.wrong(other, "a process id"),
        }
    }
    /// `None` for a null handle.
    pub fn object(&mut self) -> KResult<Option<KRef>> {
        Ok(self.objects(1)?.pop().flatten())
    }
    /// `count` handles under one descriptor.
    pub fn objects(&mut self, count: usize) -> KResult<Vec<Option<KRef>>> {
        let raw = self.raw()?;
        match Descriptor::of(raw) {
            Descriptor::Handles { count: sent, .. } if sent == count => {}
            _ => return self.wrong(raw, "the handles that this command takes"),
        }
        let mut object = || {
            let index = self.raw::<u32>()?;
            self.0.objects.get(index as usize).cloned().ok_or(INVALID_BUFFER_DESCRIPTOR)
        };
        (0..count).map(|_| object()).collect()
    }
    pub fn static_buffer(&mut self) -> KResult<Vec<u8>> {
        let raw = self.raw()?;
        let Descriptor::Static { id, .. } = Descriptor::of(raw) else { return self.wrong(raw, "a static buffer") };
        self.skip(1);
        Ok(self.0.statics[id].clone())
    }
    pub fn mapped(&mut self) -> KResult<MappedBuffer> {
        let raw = self.raw()?;
        let Descriptor::Mapped { .. } = Descriptor::of(raw) else { return self.wrong(raw, "a mapped buffer") };
        let index = self.raw::<u32>()?;
        self.0.mapped.get(index as usize).cloned().ok_or(INVALID_BUFFER_DESCRIPTOR)
    }
}

/// Has to write as many words as its header says, which a debug build checks when it is dropped.
pub struct Reply<'a>(&'a mut Request);

impl Reply<'_> {
    /// Padded with zeroes to whole words.
    pub fn raw<T: Pod>(&mut self, value: T) -> &mut Self {
        let request = &mut *self.0;
        let end = request.cursor + size_of::<T>().div_ceil(4);
        let words = &mut request.cmd[request.cursor..end];
        words.fill(0);
        bytemuck::cast_slice_mut(words)[..size_of::<T>()].copy_from_slice(bytemuck::bytes_of(&value));
        request.cursor = end;
        self
    }
    pub fn flag(&mut self, value: bool) -> &mut Self {
        self.raw(value as u32)
    }
    /// Leaves words as the command had them (`Skip` of the C++ without `set_to_null`).
    pub fn skip(&mut self, words: usize) -> &mut Self {
        self.0.cursor += words;
        self
    }
    fn objects(
        &mut self,
        descriptor: fn(u32) -> u32,
        objects: impl ExactSizeIterator<Item = Option<KRef>>,
    ) -> &mut Self {
        if objects.len() != 0 {
            self.raw(descriptor(objects.len() as u32));
        }
        for object in objects {
            self.raw(self.0.objects.len() as u32);
            self.0.objects.push(object);
        }
        self
    }
    /// The client gets the only handle.
    pub fn move_object(&mut self, object: KRef) -> &mut Self {
        self.objects(move_handles, [Some(object)].into_iter())
    }
    /// Under one descriptor; `None` is a null handle.
    pub fn move_objects(&mut self, objects: Vec<Option<KRef>>) -> &mut Self {
        self.objects(move_handles, objects.into_iter())
    }
    pub fn copy_object(&mut self, object: &KRef) -> &mut Self {
        self.objects(copy_handles, [Some(object.clone())].into_iter())
    }
    pub fn copy_objects(&mut self, objects: &[Option<KRef>]) -> &mut Self {
        self.objects(copy_handles, objects.iter().cloned())
    }
    /// `id` is below [`MAX_STATIC_BUFFERS`].
    pub fn static_buffer(&mut self, id: u8, data: Vec<u8>) -> &mut Self {
        self.raw([static_buffer(data.len() as u32, id), NO_ADDRESS_YET]);
        self.0.statics[usize::from(id)] = data;
        self
    }
    pub fn mapped(&mut self, buffer: &MappedBuffer) -> &mut Self {
        self.raw([mapped_buffer(buffer.len, buffer.permissions), buffer.index])
    }
}

impl Drop for Reply<'_> {
    fn drop(&mut self) {
        if cfg!(debug_assertions) && !std::thread::panicking() {
            let header = self.0.cmd[0];
            let words = 1 + (header >> 6 & 0x3F) + (header & 0x3F);
            assert_eq!(self.0.cursor, words as usize, "the reply does not match its header {header:#010X}");
        }
    }
}

/// Memory of the client that a command lends to the service. Workers may use it: accesses go through
/// the guest path, so GPU caches hear of them on the emulation thread before the work starts.
#[derive(Clone)]
pub struct MappedBuffer {
    /// `None` after a state was loaded, until the thread wakes.
    space: Option<AddressSpace>,
    address: VAddr,
    len: u32,
    /// 1 read, 2 write.
    permissions: u32,
    index: u32,
}

impl MappedBuffer {
    pub fn len(&self) -> u32 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn address(&self) -> VAddr {
        self.address
    }
    /// The memory, if the client allows this and has that much. The C++ ends the program otherwise.
    fn part(&self, offset: u32, len: usize, permission: u32) -> KResult<(&AddressSpace, VAddr)> {
        let inside = u64::from(offset) + len as u64 <= u64::from(self.len);
        match &self.space {
            Some(space) if inside && self.permissions & permission != 0 => Ok((space, self.address.offset(offset))),
            _ => {
                log::error!(
                    "Mapped buffer at {:?}, {:#X} bytes, permissions {}: no access {permission} to {len:#X} bytes at {offset:#X}",
                    self.address,
                    self.len,
                    self.permissions
                );
                Err(INVALID_BUFFER_DESCRIPTOR)
            }
        }
    }
    pub fn read(&self, offset: u32, out: &mut [u8]) -> KResult {
        let (space, address) = self.part(offset, out.len(), perm::READ)?;
        space.read_block(address, out);
        Ok(())
    }
    pub fn write(&self, offset: u32, data: &[u8]) -> KResult {
        let (space, address) = self.part(offset, data.len(), perm::WRITE)?;
        space.write_block(address, data);
        Ok(())
    }
    pub fn read_all(&self) -> KResult<Vec<u8>> {
        let mut out = vec![0; self.len as usize];
        self.read(0, &mut out)?;
        Ok(out)
    }
}

/// One side of a request: a thread with its process and command buffer.
struct End {
    process: ObjId,
    space: AddressSpace,
    buffer: VAddr,
}

impl End {
    /// Copies `data` to where the thread wants static buffer `id`, and returns that address.
    fn receive_static(&self, id: usize, data: &[u8]) -> KResult<VAddr> {
        let entry = STATIC_BUFFERS_OFFSET + 8 * id as u32;
        let [descriptor, address] = self.space.read::<[u32; 2]>(self.buffer.offset(entry));
        // The console has no error for this either. The C++ ends the program.
        if ((descriptor >> 14) as usize) < data.len() {
            log::error!("{:#X} bytes are too many for static buffer {id}, {descriptor:#010X}", data.len());
            return Err(INVALID_BUFFER_DESCRIPTOR);
        }
        self.space.write_block(VAddr(address), data);
        Ok(VAddr(address))
    }
}

impl Kernel {
    fn end_of(&self, thread: ObjId) -> KResult<End> {
        let ends = self.get::<Thread>(thread).and_then(|thread| {
            let space = self.get::<Process>(thread.owner)?.vm.space.clone();
            Some(End { process: thread.owner, space, buffer: thread.command_buffer() })
        });
        ends.ok_or(crate::errors::INVALID_HANDLE)
    }
}

/// `true` if the whole range can take part in a mapping of a buffer in place, not by copy.
pub fn is_page_aligned(addr: PAddr, len: u32) -> bool {
    (addr.0 | len) & cal3ds_api::regions::PAGE_MASK == 0
}
