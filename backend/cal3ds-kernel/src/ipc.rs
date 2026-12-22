// SPDX-License-Identifier: GPL-3.0-or-later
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

use crate::Machine;
use crate::framework::Target;
use crate::kernel::Kernel;
use cal3ds_api::{KRef, KResult, ObjId, PAddr, Pod, ResultCode, StateError, StateReader, StateWriter, VAddr};
use cal3ds_mem::{AddressSpace, GuestMemory};
use std::sync::Arc;
use std::time::Duration;

/// Words of a command buffer.
pub const COMMAND_WORDS: usize = 64;
/// Offset of the command buffer in thread-local storage, and of the static buffer descriptors.
pub const COMMAND_OFFSET: u32 = 0x80;
pub const STATIC_BUFFERS_OFFSET: u32 = 0x100;

/// Builds a header: command id, words of normal and of translate parameters.
pub const fn header(id: u16, normal: u32, translate: u32) -> u32 {
    ((id as u32) << 16) | ((normal & 0x3F) << 6) | (translate & 0x3F)
}

#[derive(Default)]
pub struct ServerPort {
    pub name: String,
    pub pending: Vec<KRef>,
    /// Set if a module serves it.
    pub hle: Option<Target>,
    pub waiters: Vec<ObjId>,
}
#[derive(Default)]
pub struct ClientPort {
    pub name: String,
    pub server: ObjId,
    pub max_sessions: u32,
    pub active_sessions: u32,
}
#[derive(Default)]
pub struct ClientSession {
    pub name: String,
    /// `None` once the server side is gone.
    pub server: Option<ObjId>,
    pub port: Option<KRef>,
}
#[derive(Default)]
pub struct ServerSession {
    pub name: String,
    pub client: Option<ObjId>,
    pub hle: Option<Target>,
    /// Threads with a request that is not received yet.
    pub pending: Vec<ObjId>,
    pub handling: Option<ObjId>,
    pub mapped: Vec<MappedContext>,
    pub waiters: Vec<ObjId>,
}
/// Buffer that the kernel mapped into a server process for the time of a request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MappedContext {
    pub permissions: u32,
    pub size: u32,
    pub source: VAddr,
    pub target: VAddr,
}

/// Call log for the debugger (`ipc_debugger/recorder`).
#[derive(Default)]
pub struct IpcState {
    pub recording: bool,
    pub records: Vec<IpcRecord>,
}
#[derive(Clone, Debug, Default)]
pub struct IpcRecord {
    pub process: u32,
    pub thread: u32,
    pub service: String,
    pub function: String,
    pub request: Vec<u32>,
    pub reply: Vec<u32>,
}

/// Plain data that a sleeping request needs when it goes on, so that it can be saved. `tag` is the
/// module's own number.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wake {
    pub tag: u16,
    pub data: Vec<u8>,
}

/// Which worker runs async work. Work of one lane runs in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lane {
    Files,
    Net,
    Other,
}

type Finish = Box<dyn FnOnce(&mut Machine, &mut Request) + Send>;

/// An IPC request to a module. While its thread sleeps it is kept in `Thread::request`.
pub struct Request {
    cmd: [u32; COMMAND_WORDS],
    cursor: usize,
    pub session: ObjId,
    pub thread: ObjId,
    pub process: ObjId,
    pub target: Target,
    /// Objects that the command sent, taken by `Args::object`.
    objects: Vec<Option<KRef>>,
    statics: Vec<(u8, Vec<u8>)>,
    mapped: Vec<MappedBuffer>,
    sleeping: Option<Wake>,
    /// Second half of `run_async`; cannot be saved.
    finish: Option<Finish>,
}

impl Request {
    /// Translates the command buffer of `thread`: takes objects out of its handle table and copies
    /// static buffers.
    pub fn from_guest(m: &mut Machine, session: ObjId, thread: ObjId, target: Target) -> KResult<Self> {
        todo!("kernel-ipc")
    }
    /// Writes the reply and the static buffers into the thread's TLS.
    pub fn write_back(&mut self, m: &mut Machine) -> KResult {
        todo!("kernel-ipc")
    }
    pub fn command_id(&self) -> u16 {
        (self.cmd[0] >> 16) as u16
    }
    pub fn words(&self) -> &[u32; COMMAND_WORDS] {
        &self.cmd
    }

    /// Reads arguments in order, starting after the header.
    pub fn args(&mut self) -> Args<'_> {
        todo!("kernel-ipc")
    }
    /// Starts the reply. `normal` counts the result word; `normal` and `translate` go into the header.
    pub fn reply(&mut self, result: ResultCode, normal: u32, translate: u32) -> Reply<'_> {
        todo!("kernel-ipc")
    }
    /// The whole reply of most setters.
    pub fn reply_ok(&mut self) {
        self.reply(ResultCode::SUCCESS, 1, 0);
    }

    /// Puts the client thread to sleep. `Module::woken` gets `wake` once the returned event is signalled
    /// or the timeout is over, and writes the reply then. The handler returns `Ok` without a reply. A timeout of 0 is
    /// none: `Kernel::wait_on` gets -1 for both, because the C++ schedules a wakeup only for one above 0.
    pub fn sleep(&mut self, m: &mut Machine, why: &'static str, timeout: Option<Duration>, wake: Wake) -> KRef {
        todo!("kernel-ipc")
    }
    /// `work` runs on a worker, `done` on the emulation thread after the guest delay that `work` returns.
    /// With `deterministic_async_operations`, or `inline`, both run before this returns.
    pub fn run_async<T: Send + 'static>(
        &mut self,
        m: &mut Machine,
        lane: Lane,
        inline: bool,
        work: impl FnOnce(&[MappedBuffer]) -> (T, Duration) + Send + 'static,
        done: impl FnOnce(&mut Machine, &mut Request, T) -> KResult + Send + 'static,
    ) {
        todo!("kernel-ipc")
    }
    /// For a thread that sleeps in this request. `finish` cannot be saved: a state is only taken without async work.
    pub(crate) fn save_state(&self, w: &mut StateWriter<'_>) {
        todo!("kernel-ipc")
    }
    pub(crate) fn load_state(r: &mut StateReader<'_>, mem: &Arc<GuestMemory>) -> Result<Self, StateError> {
        todo!("kernel-ipc")
    }
    /// The module's reply is not written yet: the thread sleeps or waits for async work.
    pub fn is_pending(&self) -> bool {
        self.sleeping.is_some() || self.finish.is_some()
    }
}

/// Arguments of a command. An argument of the wrong kind gives `INVALID_BUFFER_DESCRIPTOR`.
pub struct Args<'a>(&'a mut Request);

impl Args<'_> {
    /// A `T` from as many words as it needs; 64-bit values are not aligned.
    pub fn raw<T: Pod>(&mut self) -> KResult<T> {
        todo!("kernel-ipc")
    }
    pub fn flag(&mut self) -> KResult<bool> {
        Ok(self.raw::<u32>()? & 0xFF != 0)
    }
    pub fn skip(&mut self, words: usize) {
        self.0.cursor += words;
    }
    pub fn pid(&mut self) -> KResult<u32> {
        todo!("kernel-ipc")
    }
    /// `None` for a null handle.
    pub fn object(&mut self) -> KResult<Option<KRef>> {
        todo!("kernel-ipc")
    }
    /// `count` handles under one descriptor.
    pub fn objects(&mut self, count: usize) -> KResult<Vec<Option<KRef>>> {
        todo!("kernel-ipc")
    }
    pub fn static_buffer(&mut self) -> KResult<Vec<u8>> {
        todo!("kernel-ipc")
    }
    pub fn mapped(&mut self) -> KResult<MappedBuffer> {
        todo!("kernel-ipc")
    }
}

pub struct Reply<'a>(&'a mut Request);

impl Reply<'_> {
    pub fn raw<T: Pod>(&mut self, value: T) -> &mut Self {
        todo!("kernel-ipc")
    }
    pub fn flag(&mut self, value: bool) -> &mut Self {
        self.raw(value as u32)
    }
    /// The client gets the only handle.
    pub fn move_object(&mut self, object: KRef) -> &mut Self {
        todo!("kernel-ipc")
    }
    pub fn copy_object(&mut self, object: &KRef) -> &mut Self {
        todo!("kernel-ipc")
    }
    pub fn copy_objects(&mut self, objects: &[Option<KRef>]) -> &mut Self {
        todo!("kernel-ipc")
    }
    pub fn static_buffer(&mut self, id: u8, data: Vec<u8>) -> &mut Self {
        todo!("kernel-ipc")
    }
    pub fn mapped(&mut self, buffer: &MappedBuffer) -> &mut Self {
        todo!("kernel-ipc")
    }
}

/// Memory of the client that a command lends to the service. Workers may use it: accesses go through
/// the guest path, so GPU caches hear of them on the emulation thread before the work starts.
#[derive(Clone)]
pub struct MappedBuffer {
    space: AddressSpace,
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
    pub fn read(&self, offset: u32, out: &mut [u8]) -> KResult {
        todo!("kernel-ipc")
    }
    pub fn write(&self, offset: u32, data: &[u8]) -> KResult {
        todo!("kernel-ipc")
    }
    pub fn read_all(&self) -> KResult<Vec<u8>> {
        let mut out = vec![0; self.len as usize];
        self.read(0, &mut out)?;
        Ok(out)
    }
}

impl Kernel {
    /// Server and client side.
    pub fn create_port(&mut self, max_sessions: u32, name: &str, hle: Option<Target>) -> (KRef, KRef) {
        todo!("kernel-ipc")
    }
    pub fn create_session(&mut self, name: &str, port: Option<KRef>, hle: Option<Target>) -> (KRef, KRef) {
        todo!("kernel-ipc")
    }
}

impl Machine {
    /// Connects to a client port. `MAX_CONNECTIONS_REACHED` when it is full.
    pub fn connect(&mut self, client_port: ObjId) -> KResult<KRef> {
        todo!("kernel-ipc")
    }
    /// A client session to a module's object, such as an open file. The caller sends it to the game.
    pub fn connect_hle(&mut self, target: Target) -> KRef {
        todo!("kernel-ipc")
    }
    /// `svcSendSyncRequest`: runs the module at once, or wakes the server and puts the thread to sleep.
    pub fn send_sync_request(&mut self, client_session: ObjId, thread: ObjId) -> KResult {
        todo!("kernel-ipc")
    }
    /// Copies a command between two processes and moves handles and buffers with it.
    pub fn translate_command_buffer(&mut self, from: ObjId, to: ObjId, session: ObjId, reply: bool) -> KResult {
        todo!("kernel-ipc")
    }
    /// Goes on with the requests in `Kernel::wakes`: async work first, then `Module::woken`.
    pub fn deliver_wakes(&mut self) {
        todo!("kernel-ipc")
    }
    /// Blocks until no async work is left. Before a state is saved.
    pub fn finish_async(&mut self) {
        todo!("kernel-ipc")
    }
    /// Frees dead objects and tells modules of closed sessions. After service calls and at VBlank.
    pub fn collect(&mut self) {
        todo!("kernel-ipc")
    }
}

/// `true` if the whole range can take part in a mapping of a buffer in place, not by copy.
pub fn is_page_aligned(addr: PAddr, len: u32) -> bool {
    (addr.0 | len) & cal3ds_api::regions::PAGE_MASK == 0
}
