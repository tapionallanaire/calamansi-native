// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/gdbstub/gdbstub.cpp and gdbstub.h. Copyright Citra / Azahar Emulator Project
// contributors, and Dolphin Emulator Project. Originally written by Sven Peter for anergistic.
//! Unit `applets-misc-gdbstub`: GDB remote stub and 3DS host I/O.
//!
//! GDB over TCP, and file access of a debugged homebrew on the host that debugs it.
//!
//! - `server` has the connection, on a thread of its own. The packets are handled here, before each slice.
//! - `watch` hears of accesses to memory, `hio` is the format of the file requests.
//!
//! A client picks a process: the title with `?`, or in the extended mode any with `vAttach`. Only the threads of that
//! process stop. The rest of the console and its time go on, so that the picture stays and services do not time out.
//!
//! A breakpoint is a `bkpt` in the memory of the process, which every core stops at. While a process is debugged, the
//! cores run instruction by instruction and ask [`GdbStub::has_breakpoint`] before each; that stops them right after an
//! access that is watched for.

mod features;
mod hio;
mod server;
#[cfg(test)]
mod tests;
mod watch;

use cal3ds_api::{ObjId, ThreadContext, VAddr};
use cal3ds_kernel::Machine;
use cal3ds_kernel::machine::ShutdownRequest;
use cal3ds_kernel::objects::{Thread, ThreadStatus, unschedule};
use cal3ds_kernel::process::{CodeSet, Process};
use cal3ds_mem::{AccessKind, AddressSpace};
use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write;
use std::io;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use crate::system::Backend;
use features::TARGET_XML;
use hio::{HioReply, HioRequest};
use server::{Client, Event, MAX_PAYLOAD, Server, nibble};
use watch::{Hit, Watches};

const SIGINT: i32 = 2;
const SIGTRAP: i32 = 5;
const SIGSEGV: i32 = 11;

const PC: usize = 15;
/// The registers in the order of the `g` packet. `cpsr` is 25 and not 16, because the registers of the FPA once were
/// between it and the PC. From 26 on: d0 to d15, `fpscr`, `fpexc`.
const REGISTERS: [std::ops::RangeInclusive<u32>; 2] = [0..=15, 25..=43];
/// Digits of a whole `g` packet.
const ALL_REGISTERS_LEN: usize = 8 * (16 + 1 + 2 * 16 + 1 + 1);

const _: () = assert!(TARGET_XML.len() < MAX_PAYLOAD);

pub struct GdbStub {
    server: Server,
    session: Option<Session>,
    watches: Arc<Watches>,
}

/// What a client has asked for since it came.
struct Session {
    client: Arc<Client>,
    /// It picks the process itself.
    is_extended: bool,
    /// Thread for the next `c` or `s` (`Hc`): 0 for any, -1 for all.
    continue_thread: i32,
    last_signal: i32,
    target: Option<Target>,
}

/// The process that is debugged.
struct Target {
    process: ObjId,
    id: u32,
    space: AddressSpace,
    /// Id of the thread that registers are asked of.
    thread: Option<u32>,
    is_running: bool,
    /// Ctrl-C came while it was stopped. It counts when it goes on.
    interrupted: bool,
    /// Why it stops, until the client is told before the next slice.
    stop: Option<Stop>,
    /// What was there before the `bkpt`, by address: 2 bytes or 4.
    breakpoints: BTreeMap<u32, Vec<u8>>,
    /// Requests that wait for the first one to be answered.
    host_io: VecDeque<VAddr>,
    /// The one that GDB works on.
    asked: Option<(VAddr, HioRequest)>,
    /// Threads that ran until then.
    ran: Vec<u32>,
}

#[derive(Debug)]
struct Stop {
    /// The one that ran its one instruction. `None`: the one on the core.
    thread: Option<ObjId>,
    signal: i32,
    watch: Option<(&'static str, u32)>,
    /// Only because the instruction is done that `thread` was to run.
    is_step: bool,
    /// A fault in the same slice as the end of a step: of that instruction, or of another thread on another core.
    fault: Option<i32>,
    /// The access was that of the process, whoever is on the core now.
    is_ours: bool,
}

/// In [`Machine::ext`]: requests of `svcOutputDebugString`.
#[derive(Default)]
struct HostIoRequests(Vec<(ObjId, VAddr)>);

/// What to do with a command.
enum Answer {
    Reply(Cow<'static, str>),
    /// It goes on, and the reply is why it stops.
    Later,
    Detach,
    Kill,
}
impl<T: Into<Cow<'static, str>>> From<T> for Answer {
    fn from(text: T) -> Self {
        Self::Reply(text.into())
    }
}

/// Digits up to the end. The highest are lost if there are too many.
fn hex(digits: &[u8]) -> u32 {
    digits.iter().fold(0, |value, digit| value << 4 | u32::from(nibble(*digit)))
}
fn to_hex(bytes: impl IntoIterator<Item = u8>) -> String {
    bytes.into_iter().fold(String::new(), |mut text, byte| {
        _ = write!(text, "{byte:02x}");
        text
    })
}
/// `len` bytes. Digits that are missing count as 0.
fn from_hex(digits: &[u8], len: usize) -> Vec<u8> {
    let digit = |at| digits.get(at).map_or(0, |digit| nibble(*digit));
    (0..len).map(|at| digit(2 * at) << 4 | digit(2 * at + 1)).collect()
}
/// `<address>,<length>`
fn range(text: &[u8]) -> Option<(VAddr, u32)> {
    let comma = text.iter().position(|byte| *byte == b',')?;
    Some((VAddr(hex(&text[..comma])), hex(&text[comma + 1..])))
}

/// One word, or two for a register of the FPU.
fn register(context: &mut ThreadContext, id: u32) -> Option<&mut [u32]> {
    Some(match id {
        0..=15 => std::slice::from_mut(&mut context.r[id as usize]),
        25 => std::slice::from_mut(&mut context.cpsr),
        26..=41 => &mut context.fpr[2 * (id as usize - 26)..][..2],
        42 => std::slice::from_mut(&mut context.fpscr),
        43 => std::slice::from_mut(&mut context.fpexc),
        _ => return None,
    })
}
fn words_to_hex(words: &[u32]) -> String {
    to_hex(words.iter().flat_map(|word| word.to_le_bytes()))
}
fn words_from_hex(words: &mut [u32], digits: &[u8]) {
    let bytes = from_hex(digits, 4 * words.len());
    for (word, bytes) in words.iter_mut().zip(bytes.as_chunks().0) {
        *word = u32::from_le_bytes(*bytes);
    }
}

/// `Hooks::debug_io`. The program must not go on before it has its answer, so its core gives up the slice.
fn request_host_io(m: &mut Machine, request: VAddr) {
    let Some(process) = m.kernel.current_process() else { return };
    if m.ext.get::<HostIoRequests>().is_none() {
        m.ext.insert(HostIoRequests::default());
    }
    if let Some(requests) = m.ext.get_mut::<HostIoRequests>() {
        requests.0.push((process, request));
    }
    m.kernel.reschedule = true;
}

/// Changes which threads of a process may run: all, or those in `only`. The registers of threads that are taken off a core
/// are in their contexts afterwards.
fn hold(b: &mut Backend, process: ObjId, on: bool, only: &[u32]) {
    let kernel = &mut b.machine.kernel;
    let before = std::mem::take(&mut kernel.reschedule);
    kernel.set_unscheduled(process, unschedule::DEBUGGER, on, only);
    if !std::mem::take(&mut kernel.reschedule) {
        kernel.reschedule = before;
        return;
    }
    for (core, slot) in b.cores.iter_mut().enumerate() {
        kernel.reschedule(&mut b.machine.timing, core, &mut slot.state);
        b.monitor.clear(core);
    }
}

impl Target {
    fn new(b: &Backend, process: ObjId) -> Option<Self> {
        let found = b.machine.kernel.get::<Process>(process)?;
        Some(Self {
            process,
            id: found.id,
            space: found.vm.space.clone(),
            thread: None,
            is_running: false,
            interrupted: false,
            stop: None,
            breakpoints: BTreeMap::new(),
            host_io: VecDeque::new(),
            asked: None,
            ran: Vec::new(),
        })
    }
    /// `false` after a reset, or after a state was loaded.
    fn exists(&self, b: &Backend) -> bool {
        let process = b.machine.kernel.get::<Process>(self.process);
        process.is_some_and(|process| Arc::ptr_eq(&process.vm.space.table, &self.space.table))
    }

    /// GDB waits for the reason of a stop, or will once it has answered.
    fn expects_stop(&self) -> bool {
        self.is_running || self.asked.is_some()
    }
    /// Ids of the threads that have not ended, core by core.
    fn threads(&self, b: &Backend) -> Vec<u32> {
        let threads = b.machine.kernel.threads();
        threads.filter(|(_, thread)| thread.owner == self.process).map(|(_, thread)| thread.id).collect()
    }
    fn find(&self, b: &Backend, thread: u32) -> Option<ObjId> {
        let mut threads = b.machine.kernel.threads();
        threads.find(|(_, found)| found.owner == self.process && found.id == thread).map(|(id, _)| id)
    }
    /// Without a thread, or with one that does not exist, the one that was there before the call or the main thread, which
    /// has the lowest id. `false` if there is none.
    fn select(&mut self, b: &Backend, thread: i32) -> bool {
        if thread >= 1 {
            self.thread = Some(thread as u32).filter(|thread| self.find(b, *thread).is_some());
        }
        self.thread = self.thread.or_else(|| self.threads(b).into_iter().min());
        self.thread.is_some()
    }
    fn context(&self, b: &Backend) -> Option<ThreadContext> {
        let thread = self.find(b, self.thread?)?;
        Some(b.machine.kernel.get::<Thread>(thread)?.context)
    }
    fn set_context(&self, b: &mut Backend, thread: u32, change: impl FnOnce(&mut ThreadContext)) {
        let Some(id) = self.find(b, thread) else { return };
        let kernel = &mut b.machine.kernel;
        let Some(thread) = kernel.get_mut::<Thread>(id) else { return };
        change(&mut thread.context);
        let (core, context) = (thread.core, thread.context);
        // Another one gets its registers when it is its turn.
        if kernel.thread_on(core) == Some(id) {
            b.cores[core].state.ctx = context;
        }
    }

    fn clear_steps(&self, b: &mut Backend) {
        let kernel = &mut b.machine.kernel;
        for thread in kernel.threads_of(self.process) {
            if let Some(thread) = kernel.get_mut::<Thread>(thread) {
                thread.single_step = false;
            }
        }
    }
    fn write_code(&self, b: &mut Backend, addr: VAddr, bytes: &[u8]) {
        self.space.write_block(addr, bytes);
        // The cores drop what they made of it before they run again.
        b.machine.kernel.code_changes.push((addr, bytes.len() as u32));
    }
    /// The process is as if nobody had been there, and goes on.
    fn release(mut self, b: &mut Backend, watches: &Watches) {
        if self.exists(b) {
            for (addr, code) in std::mem::take(&mut self.breakpoints) {
                self.write_code(b, VAddr(addr), &code);
            }
            watches.detach(&self.space);
            self.clear_steps(b);
            hold(b, self.process, false, &[]);
        } else {
            // Its memory is that of another program now.
            watches.detach(&self.space);
        }
        // The run loop has a handler for accesses too.
        b.watch.forget_processes();
    }

    fn add_breakpoint(&mut self, b: &mut Backend, addr: VAddr, len: u32) -> bool {
        let (len, trap): (usize, &[u8]) = match len {
            // A Thumb instruction of four bytes.
            2 | 3 => (2, &[0x00, 0xBE]),
            4 => (4, &[0x70, 0x00, 0x20, 0xE1]),
            _ => return false,
        };
        // GDB may say it twice, and then what is there is ours.
        if !self.breakpoints.contains_key(&addr.0) {
            let mut code = vec![0; len];
            self.space.read_block(addr, &mut code);
            self.write_code(b, addr, trap);
            self.breakpoints.insert(addr.0, code);
        }
        true
    }

    fn stop_text(&self, b: &Backend, signal: i32, watch: Option<(&str, u32)>) -> String {
        let mut text = format!("T{signal:02x}");
        if let (Some(id), Some(context)) = (self.thread, self.context(b)) {
            for register in [PC, 13, 14] {
                _ = write!(text, "{register:02x}:{};", words_to_hex(&[context.r[register]]));
            }
            _ = write!(text, "thread:{id:x};");
        }
        if let Some((kind, addr)) = watch {
            _ = write!(text, "{kind}:{addr:x};");
        }
        text
    }
}

impl GdbStub {
    pub fn listen(port: u16) -> io::Result<Self> {
        Ok(Self { server: Server::listen(port)?, session: None, watches: Arc::default() })
    }
    fn target(&self) -> Option<&Target> {
        self.session.as_ref()?.target.as_ref()
    }
    fn target_mut(&mut self) -> Option<&mut Target> {
        self.session.as_mut()?.target.as_mut()
    }

    /// Whether a client debugs a process. A client alone, which has not picked one, does not slow the console down.
    pub fn is_connected(&self) -> bool {
        self.target().is_some()
    }
    /// Whether a core has to stop before the instruction. Breakpoints are instructions, so this is for the one after an
    /// access that is watched for, whatever its address.
    pub fn has_breakpoint(&self, _addr: VAddr) -> bool {
        self.watches.has_hit()
    }
    /// The core that has its turn stopped with this signal. The client hears of it before the next slice.
    pub fn stop(&mut self, signal: i32) {
        let hit = self.watches.take_hit();
        let Some(target) = self.target_mut() else { return };
        if hit.is_some() && !target.expects_stop() {
            // The console did it for the process, which is stopped already. GDB does not wait for anything.
            return;
        }
        match &mut target.stop {
            Some(step) if step.is_step && hit.is_none() && signal != SIGTRAP => step.fault = Some(signal),
            Some(_) => log::error!("GDB stub: more than one stop in a slice; signal {signal} may be lost"),
            None => {
                let (signal, watch, is_ours) = hit.map_or((signal, None, false), |hit| (hit.signal, hit.watch, true));
                target.stop = Some(Stop { thread: None, signal, watch, is_step: false, fault: None, is_ours });
            }
        }
    }
    pub fn process_exited(&mut self, process: u32) {
        let Some(session) = &mut self.session else { return };
        if let Some(target) = session.target.take_if(|target| target.id == process) {
            self.watches.detach(&target.space);
            if target.is_running {
                session.client.reply("W00");
            }
        }
    }
    pub fn thread_exited(&mut self, thread: u32) {
        if let Some(target) = self.target_mut() {
            target.thread.take_if(|current| *current == thread);
        }
    }
    /// The thread ran the one instruction that `Thread::single_step` asked for.
    pub fn step_done(&mut self, thread: ObjId) {
        let hit = self.watches.take_hit();
        let Some(target) = self.target_mut() else { return };
        let is_step = hit.is_none();
        let (signal, watch) = hit.map_or((SIGTRAP, None), |hit| (hit.signal, hit.watch));
        let stop = Stop { thread: Some(thread), signal, watch, is_step, fault: None, is_ours: true };
        // The stop at a breakpoint of another thread counts instead.
        target.stop.get_or_insert(stop);
    }
    /// A file request of the guest. `poll_gdb` puts a hook of its own in place of the one that leads here, because the
    /// program must stop at once.
    pub fn set_host_io(&mut self, process: ObjId, request: VAddr) {
        match self.target_mut().filter(|target| target.process == process) {
            Some(target) => target.host_io.push_back(request),
            None => log::warn!("GDB stub: a program asks for a file of the PC, but no GDB is attached to it"),
        }
    }

    /// Handles what came since the last call. `false` if the client ends the emulation.
    fn poll(&mut self, b: &mut Backend) -> bool {
        b.machine.hooks.debug_io = Some(request_host_io);
        for (process, request) in b.machine.ext.take::<HostIoRequests>().unwrap_or_default().0 {
            self.set_host_io(process, request);
        }
        if self.target().is_some_and(|target| !target.exists(b)) {
            log::warn!("GDB stub: the console started again, so the client has to connect again");
            self.detach(b);
        }
        // First, because the stop at the end of a step has to wait for the answer.
        self.next_host_io(b);
        self.report_stop(b);
        // Before the events are taken, or one could be missed.
        self.server.work.reset();
        while let Ok(event) = self.server.events.try_recv() {
            if let Event::Connected(client) = event {
                self.detach(b);
                self.session = Some(Session::new(client));
                self.wake_limiter(b);
                continue;
            }
            if self.session.is_none() {
                // Of a client that was sent away.
                continue;
            }
            match event {
                Event::Interrupt => self.interrupt(b),
                Event::Disconnected => self.detach(b),
                Event::Command(command) => {
                    log::trace!("GDB stub: {}", String::from_utf8_lossy(&command));
                    match self.handle(b, &command) {
                        Answer::Reply(text) => self.reply(&text),
                        Answer::Later => {}
                        Answer::Detach => {
                            self.reply("OK");
                            self.detach(b);
                        }
                        Answer::Kill => {
                            log::info!("GDB stub: killed by GDB");
                            return false;
                        }
                    }
                }
                Event::Connected(_) => unreachable!("taken above"),
            }
        }
        true
    }
    /// A packet ends the wait for the next frame, or each would take a frame. The frame that comes too early is made up
    /// for by the next ones.
    fn wake_limiter(&self, b: &mut Backend) {
        let work = Arc::downgrade(&self.server.work);
        b.limiter.set_wait_callback(Some(Box::new(move |deadline| match work.upgrade() {
            Some(work) => _ = work.wait_until(deadline),
            None => thread::sleep(deadline.saturating_duration_since(Instant::now())),
        })));
    }

    fn reply(&self, text: &str) {
        if let Some(session) = &self.session {
            log::trace!("GDB stub: -> {text}");
            session.client.reply(text);
        }
    }
    /// Lets the client go, and the process run.
    fn detach(&mut self, b: &mut Backend) {
        if let Some(session) = self.session.take() {
            session.client.close();
            if let Some(target) = session.target {
                target.release(b, &self.watches);
            }
        }
    }

    /// Tells the client why the process stopped in the last slice.
    fn report_stop(&mut self, b: &mut Backend) {
        // One that the kernel made after the last instruction of the slice, for the thread.
        let hit = self.watches.take_hit();
        let Some(target) = self.target_mut() else { return };
        if let Some(Hit { signal, watch }) = hit.filter(|_| target.expects_stop()) {
            let hit = Stop { thread: None, signal, watch, is_step: false, fault: None, is_ours: true };
            target.stop.get_or_insert(hit);
        }
        if target.asked.is_some() {
            // GDB does not expect it before it has answered.
            return;
        }
        let Some(mut stop) = target.stop.take() else { return };
        let kernel = &b.machine.kernel;
        let find = |thread| kernel.get::<Thread>(thread).filter(|thread| thread.owner == target.process);
        // The core that failed was the last one to run. If it did for another process, the step still counts.
        if let Some(signal) = stop.fault
            && let Some(failed) = kernel.current_thread().filter(|thread| find(*thread).is_some())
        {
            (stop.thread, stop.signal) = (Some(failed), signal);
        }
        let thread = stop.thread.or_else(|| kernel.current_thread()).and_then(find);
        match thread {
            Some(thread) if thread.status != ThreadStatus::Dead => target.thread = Some(thread.id),
            None if !stop.is_ours => {
                log::error!("GDB stub: signal {} in a process that nobody debugs", stop.signal);
                // It will come again at once. Time has to pass, or the console would stand still.
                let timing = &mut b.machine.timing;
                timing.add_instructions(timing.instructions_left());
                return;
            }
            // ponytail: an access in the last instruction of a slice is told of another thread. The core or the thread as
            // an argument of the handler would end that.
            None if target.thread.is_some() => {}
            // It ended with this instruction. If it was the last one, the end of the process is told instead.
            _ => {
                target.thread = None;
                if !target.select(b, 0) {
                    return;
                }
            }
        }
        self.halt(b, stop.signal, stop.watch);
    }
    fn halt(&mut self, b: &mut Backend, signal: i32, watch: Option<(&str, u32)>) {
        let Some(session) = &mut self.session else { return };
        let Some(target) = &mut session.target else {
            log::warn!("GDB stub: nothing to stop");
            return;
        };
        target.clear_steps(b);
        hold(b, target.process, true, &[]);
        target.is_running = false;
        session.last_signal = signal;
        session.client.reply(&target.stop_text(b, signal, watch));
    }
    fn interrupt(&mut self, b: &mut Backend) {
        match self.target_mut() {
            Some(target) if !target.is_running => target.interrupted = true,
            _ => self.halt(b, SIGINT, None),
        }
    }

    /// Asks GDB for the file that the program wants. In place of the reason of a stop: GDB answers, and the program goes on
    /// by itself. (The C++ also reports a stop, which GDB takes for the end of the command, so it never reads the request;
    /// and it leaves the program stopped after the answer.)
    fn next_host_io(&mut self, b: &mut Backend) {
        let Some(session) = &mut self.session else { return };
        let Some(target) = &mut session.target else { return };
        while target.asked.is_none()
            && let Some(addr) = target.host_io.pop_front()
        {
            if !target.space.is_mapped(addr, 1) {
                log::warn!("GDB stub: a file request at {:#010X}, where nothing is", addr.0);
                continue;
            }
            let mut request: HioRequest = bytemuck::Zeroable::zeroed();
            target.space.read_block(addr, bytemuck::bytes_of_mut(&mut request));
            if !request.is_valid() {
                log::warn!("GDB stub: a file request without its mark");
                continue;
            }
            let Some(packet) = request.packet() else {
                target.space.write_block(addr, bytemuck::bytes_of(&request.answered(HioReply::FAILED)));
                continue;
            };
            target.asked = Some((addr, request));
            if target.is_running {
                let threads = b.machine.kernel.threads().map(|(_, thread)| thread);
                let threads = threads.filter(|thread| thread.owner == target.process);
                let threads = threads.filter(|thread| thread.unscheduled & unschedule::DEBUGGER == 0);
                target.ran = threads.map(|thread| thread.id).collect();
                hold(b, target.process, true, &[]);
                target.is_running = false;
            }
            session.client.reply(&packet);
        }
    }
    fn finish_host_io(&mut self, b: &mut Backend, reply: &[u8]) {
        let Some(target) = self.target_mut() else { return };
        let Some((addr, request)) = target.asked.take() else {
            log::warn!("GDB stub: an answer to no file request");
            return;
        };
        let reply = hio::parse_reply(reply).unwrap_or_else(|| {
            log::warn!("GDB stub: a bad answer to a file request: {}", String::from_utf8_lossy(reply));
            HioReply::FAILED
        });
        target.space.write_block(addr, bytemuck::bytes_of(&request.answered(reply)));
        target.interrupted |= reply.ctrl_c;
        let ran = target.ran.clone();
        self.next_host_io(b);
        let Some(target) = self.target() else { return };
        if target.asked.is_some() {
            return;
        }
        if target.stop.is_some() {
            // The request was the instruction to step over, or another thread stopped meanwhile.
            self.report_stop(b);
        } else if !self.consume_interrupt(b) {
            self.run(b, &ran);
        }
    }

    fn run(&mut self, b: &mut Backend, only: &[u32]) {
        if let Some(target) = self.target_mut() {
            hold(b, target.process, false, only);
            target.is_running = true;
        }
    }
    /// Stops the process again before it went on, if Ctrl-C came meanwhile.
    fn consume_interrupt(&mut self, b: &mut Backend) -> bool {
        let interrupted = self.target_mut().is_some_and(|target| std::mem::take(&mut target.interrupted));
        if interrupted {
            self.halt(b, SIGINT, None);
        }
        interrupted
    }

    fn handle(&mut self, b: &mut Backend, command: &[u8]) -> Answer {
        let Some(session) = &mut self.session else { return Answer::Later };
        let args = &command[1..];
        match command[0] {
            b'!' => {
                session.is_extended = true;
                return "OK".into();
            }
            b'?' => return self.stop_reason(b),
            b'D' => return Answer::Detach,
            b'k' => return Answer::Kill,
            b'H' => return session.select_thread(b, args),
            b'q' => return session.query(b, args),
            b'v' => return self.handle_long(b, args),
            b'c' | b'C' => return self.resume(b, command, false),
            b's' | b'S' => return self.resume(b, command, true),
            b'F' => {
                self.finish_host_io(b, args);
                return Answer::Later;
            }
            b'g' | b'G' | b'p' | b'P' | b'm' | b'M' | b'z' | b'Z' | b'T' => {}
            _ => return "".into(),
        }
        let Some(target) = &mut session.target else { return "E01".into() };
        match command[0] {
            b'g' => read_registers(target, b),
            b'G' => write_registers(target, b, args),
            b'p' => read_register(target, b, args),
            b'P' => write_register(target, b, args),
            b'm' => read_memory(target, args),
            b'M' => write_memory(target, b, args),
            b'T' => {
                // 0 is any thread.
                let thread = hex(args).max(1);
                if target.find(b, thread).is_some() { "OK".into() } else { "E01".into() }
            }
            kind => change_breakpoint(target, b, &self.watches, kind == b'Z', args),
        }
    }

    fn attach(&mut self, b: &mut Backend, process: ObjId) -> Answer {
        let Some(session) = &mut self.session else { return Answer::Later };
        if let Some(old) = session.target.take_if(|target| target.process != process) {
            old.release(b, &self.watches);
        }
        if session.target.is_none() {
            session.target = Target::new(b, process);
            if let Some(target) = &session.target {
                self.watches.attach(&target.space);
            }
        }
        let Some(target) = &mut session.target else { return "W00".into() };
        hold(b, process, true, &[]);
        target.is_running = false;
        session.last_signal = 0;
        if target.select(b, 0) { target.stop_text(b, 0, None).into() } else { "W00".into() }
    }
    fn stop_reason(&mut self, b: &mut Backend) -> Answer {
        match &self.session {
            Some(Session { is_extended: true, target: Some(target), last_signal, .. }) => {
                target.stop_text(b, *last_signal, None).into()
            }
            // No process is picked yet, so GDB asks for the list and attaches to one.
            Some(Session { is_extended: true, .. }) => "W00".into(),
            _ => match b.machine.kernel.process_by_id(b.title_process) {
                Some(process) => self.attach(b, process),
                None => "W00".into(),
            },
        }
    }

    /// `c[addr]`, `C sig[;addr]` and the same with `s`.
    fn resume(&mut self, b: &mut Backend, command: &[u8], step: bool) -> Answer {
        let none = || if step { "E01".into() } else { Answer::Later };
        let Some(session) = &mut self.session else { return none() };
        let Some(target) = &mut session.target else { return none() };
        // Nothing in the manual says that this resets the thread. Luma3DS does, and IDA Pro expects it.
        let wanted = std::mem::replace(&mut session.continue_thread, -1);
        if step && wanted <= 0 && target.thread.is_none() {
            target.select(b, 0);
        }
        let named = if wanted > 0 { Some(wanted as u32) } else { target.thread };
        let thread = named.filter(|thread| target.find(b, *thread).is_some());

        let addr = match command[0] {
            b'C' | b'S' => command.splitn(2, |byte| *byte == b';').nth(1).unwrap_or_default(),
            _ => &command[1..],
        };
        if let Some(thread) = thread
            && !addr.is_empty()
        {
            target.set_context(b, thread, |context| context.r[PC] = hex(addr));
        }
        let mut threads = target.threads(b);
        if step {
            let Some(thread) = thread else { return "E01".into() };
            if wanted != -1 {
                threads.clear();
            }
            threads.retain(|other| *other != thread);
            self.resume_threads(b, &[thread], &threads);
            return Answer::Later;
        }
        match wanted {
            0 => threads.truncate(1),
            -1 => threads.clear(), // All, and those that come later.
            wanted => threads = vec![wanted as u32],
        }
        if !self.consume_interrupt(b) {
            self.run(b, &threads);
        }
        Answer::Later
    }
    fn resume_threads(&mut self, b: &mut Backend, step: &[u32], go_on: &[u32]) {
        if self.consume_interrupt(b) {
            return;
        }
        let Some(target) = self.target() else { return };
        for thread in step.iter().filter_map(|thread| target.find(b, *thread)).collect::<Vec<_>>() {
            if let Some(thread) = b.machine.kernel.get_mut::<Thread>(thread) {
                thread.single_step = true;
            }
        }
        self.run(b, &[go_on, step].concat());
    }

    /// The commands with a name, without the `v`.
    fn handle_long(&mut self, b: &mut Backend, command: &[u8]) -> Answer {
        if command.is_empty() {
            return "E01".into();
        }
        if command == b"Cont?" {
            return "vCont;c;C;s;S".into();
        }
        if let Some(process) = command.strip_prefix(b"Attach;") {
            if !self.session.as_ref().is_some_and(|session| session.is_extended) {
                return "E01".into();
            }
            return match b.machine.kernel.process_by_id(hex(process)) {
                Some(process) => self.attach(b, process),
                None => "E02".into(),
            };
        }
        let Some(actions) = command.strip_prefix(b"Cont;") else { return "".into() };
        let Some(target) = self.target() else { return "E01".into() };
        let Some((step, go_on)) = parse_actions(actions, &target.threads(b)) else { return "E01".into() };
        self.resume_threads(b, &step, &go_on);
        Answer::Later
    }
}

/// `<action>[:<thread>];...`: the threads to step and those to continue. The first action that fits a thread counts.
/// `None` if there is anything wrong, and then no thread goes on.
fn parse_actions(actions: &[u8], threads: &[u32]) -> Option<(Vec<u32>, Vec<u32>)> {
    let (mut step, mut go_on) = (Vec::new(), Vec::new());
    for action in actions.strip_suffix(b";").unwrap_or(actions).split(|byte| *byte == b';') {
        let mut parts = action.split(|byte| *byte == b':');
        let is_step = match parts.next()?.first()? {
            b'c' | b'C' => false,
            b's' | b'S' => true,
            _ => return None,
        };
        let named: Vec<&[u8]> = parts.collect();
        let named = match named.first() {
            None | Some(&(b"" | b"-1")) => threads.to_vec(),
            Some(_) => named.into_iter().map(hex).collect(),
        };
        for thread in named {
            if !threads.contains(&thread) {
                return None;
            }
            if !step.contains(&thread) && !go_on.contains(&thread) {
                if is_step { &mut step } else { &mut go_on }.push(thread);
            }
        }
    }
    (!step.is_empty() || !go_on.is_empty()).then_some((step, go_on))
}

impl Session {
    fn new(client: Arc<Client>) -> Self {
        Self { client, is_extended: false, continue_thread: -1, last_signal: 0, target: None }
    }
    /// `Hc` is for the next `c` or `s`, all others for what comes after.
    fn select_thread(&mut self, b: &Backend, args: &[u8]) -> Answer {
        let Some((operation, thread)) = args.split_first() else { return "E01".into() };
        let thread = if thread.starts_with(b"-") { -1 } else { hex(thread) as i32 };
        let known = if *operation == b'c' {
            let known =
                thread <= 0 || self.target.as_ref().is_some_and(|target| target.find(b, thread as u32).is_some());
            if known {
                self.continue_thread = thread;
            }
            known
        } else {
            self.target.as_mut().is_some_and(|target| target.select(b, thread))
        };
        if known { "OK".into() } else { "E01".into() }
    }

    fn query(&self, b: &Backend, query: &[u8]) -> Answer {
        let starts = |name: &str| query.starts_with(name.as_bytes());
        if query == b"TStatus" {
            return "T0".into();
        } else if starts("Attached") {
            return "1".into();
        } else if starts("Supported") {
            return format!(
                "PacketSize={MAX_PAYLOAD:x};qXfer:features:read+;qXfer:osdata:read+;qXfer:threads:read+;vContSupported+"
            )
            .into();
        } else if starts("Xfer:features:read:target.xml:") {
            // `l`: that was all of it.
            return format!("l{TARGET_XML}").into();
        } else if starts("Xfer:osdata:read:processes") {
            let mut text = String::from("l<osdata type=\"processes\">");
            let kernel = &b.machine.kernel;
            for process in &kernel.memory.processes {
                let Some(process) = kernel.get::<Process>(process.id()) else { continue };
                let name = kernel.get::<CodeSet>(process.code_set.id()).map_or("", |code| &code.name);
                _ = write!(
                    text,
                    "<item><column name=\"pid\">{}</column><column name=\"command\">{name}</column></item>",
                    process.id
                );
            }
            return (text + "</osdata>").into();
        } else if starts("sThreadInfo") {
            return "l".into();
        }
        let is_list = starts("fThreadInfo");
        if !is_list && !starts("Xfer:threads:read") {
            return "".into();
        }
        let Some(target) = &self.target else { return "E01".into() };
        let threads = target.threads(b);
        if is_list {
            if threads.is_empty() {
                return "l".into();
            }
            let threads: Vec<String> = threads.iter().map(|thread| format!("{thread:x}")).collect();
            return format!("m{}", threads.join(",")).into();
        }
        let mut text = String::from("l<?xml version=\"1.0\"?><threads>");
        for thread in threads {
            _ = write!(text, "<thread id=\"{thread:x}\" name=\"Thread {thread:x}\"></thread>");
        }
        (text + "</threads>").into()
    }
}

fn read_registers(target: &Target, b: &Backend) -> Answer {
    let Some(mut context) = target.context(b) else { return "E01".into() };
    let ids = REGISTERS.into_iter().flatten();
    ids.filter_map(|id| register(&mut context, id).map(|words| words_to_hex(words))).collect::<String>().into()
}
fn write_registers(target: &Target, b: &mut Backend, mut digits: &[u8]) -> Answer {
    let Some(thread) = target.thread.filter(|_| digits.len() == ALL_REGISTERS_LEN) else { return "E01".into() };
    target.set_context(b, thread, |context| {
        for id in REGISTERS.into_iter().flatten() {
            let Some(words) = register(context, id) else { continue };
            let (here, rest) = digits.split_at(8 * words.len());
            words_from_hex(words, here);
            digits = rest;
        }
    });
    "OK".into()
}
fn read_register(target: &Target, b: &Backend, id: &[u8]) -> Answer {
    let context = target.context(b);
    let words = context.and_then(|mut context| register(&mut context, hex(id)).map(|words| words_to_hex(words)));
    words.map_or("E01".into(), Answer::from)
}
/// `<id>=<value>`
fn write_register(target: &Target, b: &mut Backend, args: &[u8]) -> Answer {
    let equals = args.iter().position(|byte| *byte == b'=');
    let (Some(thread), Some(equals)) = (target.thread, equals) else { return "E01".into() };
    let (id, value) = (hex(&args[..equals]), &args[equals + 1..]);
    if register(&mut ThreadContext::default(), id).is_none() {
        return "E01".into();
    }
    target.set_context(b, thread, |context| {
        if let Some(words) = register(context, id) {
            words_from_hex(words, value);
        }
    });
    "OK".into()
}

/// Only the first address has to be there. What is not reads as zeroes.
fn read_memory(target: &Target, args: &[u8]) -> Answer {
    let Some((addr, len)) = range(args).filter(|(_, len)| *len as usize <= MAX_PAYLOAD / 2) else {
        return "E01".into();
    };
    if !target.space.is_mapped(addr, 1) {
        return "E0E".into();
    }
    let mut bytes = vec![0; len as usize];
    target.space.read_block(addr, &mut bytes);
    to_hex(bytes).into()
}
/// `<address>,<length>:<bytes>`
fn write_memory(target: &Target, b: &mut Backend, args: &[u8]) -> Answer {
    let colon = args.iter().position(|byte| *byte == b':').unwrap_or(args.len());
    let digits = args.get(colon + 1..).unwrap_or_default();
    let Some((addr, len)) = range(&args[..colon]).filter(|(_, len)| digits.len() / 2 >= *len as usize) else {
        return "E01".into();
    };
    if !target.space.is_mapped(addr, 1) {
        return "E0E".into();
    }
    target.write_code(b, addr, &from_hex(digits, len as usize));
    "OK".into()
}

/// `<type>,<address>,<length>`
fn change_breakpoint(target: &mut Target, b: &mut Backend, watches: &Watches, on: bool, args: &[u8]) -> Answer {
    let kinds: &[AccessKind] = match args.first() {
        Some(b'0' | b'1') => &[],
        Some(b'2') => &[AccessKind::Write],
        Some(b'3') => &[AccessKind::Read],
        Some(b'4') => &[AccessKind::Read, AccessKind::Write],
        _ => return "".into(),
    };
    let Some((addr, len)) = args.get(2..).and_then(range) else { return "E01".into() };
    for kind in kinds {
        if on {
            watches.add(&target.space, *kind, addr.0, len, kinds.len() == 2);
        } else {
            watches.remove(&target.space, *kind, addr.0);
        }
    }
    if kinds.is_empty() {
        if on {
            if !target.add_breakpoint(b, addr, len) {
                return "E02".into();
            }
        } else if let Some(code) = target.breakpoints.remove(&addr.0) {
            target.write_code(b, addr, &code);
        }
    }
    "OK".into()
}

impl Backend {
    /// Handles what GDB sent. Always `true`: only the threads of one process stop, and the console goes on without
    /// them.
    pub(crate) fn poll_gdb(&mut self) -> bool {
        let Some(mut gdb) = self.gdb.take() else { return true };
        let goes_on = gdb.poll(self);
        self.gdb = Some(gdb);
        if !goes_on {
            self.close_gdb();
            self.machine.ext.insert(ShutdownRequest);
        }
        true
    }
    /// Ends the server. What GDB did to the process is taken back, and it goes on.
    pub(crate) fn close_gdb(&mut self) {
        if let Some(mut gdb) = self.gdb.take() {
            gdb.detach(self);
            // Nobody takes the requests from now on.
            self.machine.hooks.debug_io = None;
            self.machine.ext.take::<HostIoRequests>();
        }
    }
}
