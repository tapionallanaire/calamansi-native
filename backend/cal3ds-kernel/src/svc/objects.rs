// SPDX-License-Identifier: GPL-3.0-or-later
//! Handles, waiting, the objects made for it, and IPC.

use super::Call;
use crate::errors::*;
use crate::ipc::{ClientPort, ClientSession, ServerPort, ServerSession};
use crate::objects::{
    AddressArbiter, ArbitrationType, Event, LimitType, Mutex, Reset, Semaphore, Thread, ThreadStatus, Timer,
    WakeAction, WakeReason,
};
use crate::perf::PerfSpan;
use cal3ds_api::{KRef, KResult, ObjId, ResultCode, VAddr};

pub fn close_handle(c: &mut Call<'_>) -> KResult {
    let [handle] = c.args([0]);
    log::trace!("Closing handle {handle:#010X}");
    c.m.kernel.close_handle(c.process, handle)
}
pub fn duplicate_handle(c: &mut Call<'_>) -> KResult {
    let [handle] = c.args([1]);
    let copy = c.m.kernel.duplicate_handle(c.process, handle)?;
    c.set(1, copy);
    Ok(())
}

// Waiting

/// The objects of a list of handles.
fn read_waitables(c: &Call<'_>, handles: u32, count: u32) -> KResult<Vec<KRef>> {
    let space = c.space();
    if !space.is_mapped(VAddr(handles), 1) {
        return Err(INVALID_POINTER);
    }
    if (count as i32) < 0 {
        return Err(OUT_OF_RANGE);
    }
    let handle = |i: u32| space.read(VAddr(handles.wrapping_add(i.wrapping_mul(4))));
    (0..count).map(|i| c.m.kernel.resolve_waitable(c.process, handle(i))).collect()
}
fn sleep(c: &mut Call<'_>, objects: Vec<KRef>, status: ThreadStatus, on_wake: WakeAction, ns: i64) {
    c.m.kernel.wait_on(&mut c.m.timing, c.thread, objects, status, on_wake, ns);
}

/// What it returns when the thread sleeps stays there if the time runs out. Otherwise the wakeup replaces it.
pub fn wait_synchronization1(c: &mut Call<'_>) -> KResult {
    let ([handle], ns) = (c.args([0]), c.long([2, 3]));
    let object = c.m.kernel.resolve_waitable(c.process, handle)?;
    let id = object.id();
    let waits = c.m.kernel.should_wait(id, c.thread);
    c.trace("W1", |c| format!("{} t={ns} {}", c.describe(id), if waits { "waits" } else { "ready" }));
    if !waits {
        c.m.kernel.acquire(id, c.thread);
        return Ok(());
    }
    if ns != 0 {
        sleep(c, vec![object], ThreadStatus::WaitAny, WakeAction::WaitOne, ns);
    }
    Err(TIMEOUT)
}

/// Without handles and timeout the thread sleeps for ever, as on the console.
pub fn wait_synchronization_n(c: &mut Call<'_>) -> KResult {
    let ([handles, count, all], ns) = (c.args([1, 2, 3]), c.long([0, 4]));
    let all = all != 0;
    let objects = read_waitables(c, handles, count)?;
    let is_ready = |c: &Call<'_>, object: &KRef| !c.m.kernel.should_wait(object.id(), c.thread);
    c.trace("WN", |c| {
        let name =
            |object| format!("{}{}", c.describe(KRef::id(object)), if is_ready(c, object) { "(ready)" } else { "" });
        format!("{} all={all} t={ns}", objects.iter().map(name).collect::<Vec<_>>().join(","))
    });

    if all {
        if objects.iter().all(|object| is_ready(c, object)) {
            objects.iter().for_each(|object| c.m.kernel.acquire(object.id(), c.thread));
            // There is no index to return here, and r1 stays as it is.
            return Ok(());
        }
    } else if let Some(index) = objects.iter().position(|object| is_ready(c, object)) {
        c.m.kernel.acquire(objects[index].id(), c.thread);
        c.set(1, index as u32);
        return Ok(());
    }
    if ns != 0 {
        let status = if all { ThreadStatus::WaitAll } else { ThreadStatus::WaitAny };
        sleep(c, objects, status, WakeAction::WaitMany { all }, ns);
        // Until a wakeup writes an index, which it does not for all.
        c.set(1, u32::MAX);
    }
    Err(TIMEOUT)
}

pub fn create_address_arbiter(c: &mut Call<'_>) -> KResult {
    c.create(LimitType::AddressArbiter, |c, limit| {
        let arbiter = c.m.kernel.create_arbiter("");
        if let Some(object) = c.m.kernel.get_mut::<AddressArbiter>(arbiter.id()) {
            object.limit = limit;
        }
        Ok(arbiter)
    })
}
pub fn arbitrate_address(c: &mut Call<'_>) -> KResult {
    let ([handle, address, kind, value], ns) = (c.args([0, 1, 2, 3]), c.long([4, 5]));
    log::trace!("ArbitrateAddress {handle:#010X}, address={address:#010X}, type={kind:#010X}, value={value:#010X}");
    let arbiter = c.find::<AddressArbiter>(handle)?.id();
    let address = VAddr(address);
    c.trace("ARB", |c| {
        let space = c.space();
        let now: i32 = if space.is_mapped(address, 1) { space.read(address) } else { 0 };
        format!("type={kind} addr={:08X} value={} now={now} t={ns}", address.0, value as i32)
    });
    let result = ArbitrationType::try_from(kind).and_then(|kind| {
        c.m.kernel.arbitrate(&mut c.m.timing, arbiter, c.thread, kind, address, value as i32, ns as u64)
    });
    // TODO of the C++: find out when exactly the console looks for another thread here.
    c.m.kernel.reschedule = true;
    result
}

// Events, mutexes, semaphores, timers. Their names say who made them.

fn reset_of(raw: u32) -> Reset {
    match raw {
        0 => Reset::OneShot,
        1 => Reset::Sticky,
        2 => Reset::Pulse,
        _ => {
            // Nothing takes the signal back then.
            log::error!("unknown reset type {raw}");
            Reset::Sticky
        }
    }
}
fn name_of(c: &Call<'_>, kind: &str) -> String {
    format!("{kind}-{:08x}", c.state.ctx.r[14])
}

pub fn create_mutex(c: &mut Call<'_>) -> KResult {
    let [locked] = c.args([1]);
    c.create(LimitType::Mutex, |c, limit| {
        let name = name_of(c, "mutex");
        let mutex = c.m.kernel.create_mutex((locked != 0).then_some(c.thread), &name);
        if let Some(object) = c.m.kernel.get_mut::<Mutex>(mutex.id()) {
            object.limit = limit;
        }
        Ok(mutex)
    })
}
pub fn release_mutex(c: &mut Call<'_>) -> KResult {
    let [handle] = c.args([0]);
    log::trace!("ReleaseMutex {handle:#010X}");
    let mutex = c.find::<Mutex>(handle)?.id();
    c.m.kernel.release_mutex(&mut c.m.timing, mutex, c.thread)
}

pub fn create_semaphore(c: &mut Call<'_>) -> KResult {
    let [initial, max] = c.args([1, 2]);
    c.create(LimitType::Semaphore, |c, limit| {
        let name = name_of(c, "semaphore");
        let semaphore = c.m.kernel.create_semaphore(initial as i32, max as i32, &name)?;
        if let Some(object) = c.m.kernel.get_mut::<Semaphore>(semaphore.id()) {
            object.limit = limit;
        }
        Ok(semaphore)
    })
}
pub fn release_semaphore(c: &mut Call<'_>) -> KResult {
    let [handle, count] = c.args([1, 2]);
    log::trace!("ReleaseSemaphore {handle:#010X}, count={}", count as i32);
    let semaphore = c.find::<Semaphore>(handle)?.id();
    c.trace("REL", |c| format!("{} +{}", c.describe_untyped(semaphore), count as i32));
    let before = c.m.kernel.release_semaphore(&mut c.m.timing, semaphore, count as i32)?;
    c.set(1, before as u32);
    Ok(())
}

pub fn create_event(c: &mut Call<'_>) -> KResult {
    let [reset] = c.args([1]);
    c.create(LimitType::Event, |c, limit| {
        let name = name_of(c, "event");
        let event = c.m.kernel.create_event(reset_of(reset), &name);
        if let Some(object) = c.m.kernel.get_mut::<Event>(event.id()) {
            object.limit = limit;
        }
        Ok(event)
    })
}
pub fn signal_event(c: &mut Call<'_>) -> KResult {
    let [handle] = c.args([0]);
    log::trace!("SignalEvent {handle:#010X}");
    let event = c.find::<Event>(handle)?.id();
    c.trace("SIG", |c| c.describe_untyped(event));
    c.m.signal(event);
    Ok(())
}
pub fn clear_event(c: &mut Call<'_>) -> KResult {
    let [handle] = c.args([0]);
    log::trace!("ClearEvent {handle:#010X}");
    let event = c.find::<Event>(handle)?.id();
    c.m.kernel.clear(event);
    Ok(())
}

pub fn create_timer(c: &mut Call<'_>) -> KResult {
    let [reset] = c.args([1]);
    c.create(LimitType::Timer, |c, limit| {
        let name = name_of(c, "timer");
        let timer = c.m.kernel.create_timer(reset_of(reset), &name);
        if let Some(object) = c.m.kernel.get_mut::<Timer>(timer.id()) {
            object.limit = limit;
        }
        Ok(timer)
    })
}
pub fn set_timer(c: &mut Call<'_>) -> KResult {
    let ([handle], initial, interval) = (c.args([0]), c.long([2, 3]), c.long([1, 4]));
    log::trace!("SetTimer {handle:#010X}, initial={initial}, interval={interval}");
    if initial < 0 || interval < 0 {
        return Err(OUT_OF_RANGE_KERNEL);
    }
    let timer = c.find::<Timer>(handle)?.id();
    c.m.kernel.set_timer(&mut c.m.timing, timer, initial, interval);
    Ok(())
}
pub fn cancel_timer(c: &mut Call<'_>) -> KResult {
    let [handle] = c.args([0]);
    log::trace!("CancelTimer {handle:#010X}");
    let timer = c.find::<Timer>(handle)?.id();
    c.m.kernel.cancel_timer(&mut c.m.timing, timer);
    Ok(())
}
pub fn clear_timer(c: &mut Call<'_>) -> KResult {
    let [handle] = c.args([0]);
    log::trace!("ClearTimer {handle:#010X}");
    let timer = c.find::<Timer>(handle)?.id();
    c.m.kernel.clear(timer);
    Ok(())
}

// IPC

/// Longest name of a port.
const MAX_PORT_NAME: usize = 11;

pub fn connect_to_port(c: &mut Call<'_>) -> KResult {
    let name = VAddr(c.args([1])[0]);
    let space = c.space();
    if !space.is_mapped(name, 1) {
        return Err(NOT_FOUND);
    }
    // One more than allowed shows that a name is too long.
    let name = space.read_c_string(name, MAX_PORT_NAME as u32 + 1);
    if name.len() > MAX_PORT_NAME {
        return Err(PORT_NAME_TOO_LONG);
    }
    let name = String::from_utf8_lossy(&name);
    log::trace!("ConnectToPort {name}");
    let port = c.m.kernel.services.named_ports.get(&*name).ok_or(NOT_FOUND)?.id();
    let session = c.m.connect(port)?;
    c.open(1, session)
}

pub fn send_sync_request(c: &mut Call<'_>) -> KResult {
    let [handle] = c.args([0]);
    let session = c.find::<ClientSession>(handle)?;
    c.trace("IPC", |c| {
        let name = c.m.kernel.get::<ClientSession>(session.id()).map_or("", |session| &session.name);
        let command = c.m.kernel.get::<Thread>(c.thread).map_or(VAddr(0), Thread::command_buffer);
        format!("{name} cmd={:08X}", c.space().read::<u32>(command))
    });
    c.m.kernel.reschedule = true;

    let server = c.m.kernel.get::<ClientSession>(session.id()).and_then(|session| session.server);
    let is_hle = server.and_then(|server| c.m.kernel.get::<ServerSession>(server)).is_some_and(|s| s.hle.is_some());
    if is_hle {
        c.m.perf.begin(PerfSpan::Ipc);
    }
    let result = c.m.send_sync_request(session.id(), c.thread);
    if is_hle {
        c.m.perf.end(PerfSpan::Ipc);
    }
    result
}

/// Sends the reply to one request and waits for the next.
pub fn reply_and_receive(c: &mut Call<'_>) -> KResult {
    /// Id of a command that is no reply.
    const NO_REPLY: u32 = 0xFFFF;
    /// The kernel means to replace it by the real error, and returns it if there are neither handles nor a reply.
    const NOTHING_TO_DO: ResultCode = ResultCode(0xE7E3_FFFF);
    let [handles, count, reply_target] = c.args([1, 2, 3]);
    let objects = read_waitables(c, handles, count)?;

    let command = c.m.kernel.get::<Thread>(c.thread).ok_or(INVALID_HANDLE)?.command_buffer();
    let replies = reply_target != 0 && c.space().read::<u32>(command) >> 16 != NO_REPLY;
    if replies {
        let session = c.find::<ServerSession>(reply_target)?.id();
        reply(c, session).inspect_err(|_| c.set(1, u32::MAX))?;
    }
    if objects.is_empty() {
        c.set(1, 0);
        return if replies { Ok(()) } else { Err(NOTHING_TO_DO) };
    }

    if let Some(index) = objects.iter().position(|object| !c.m.kernel.should_wait(object.id(), c.thread)) {
        let object = objects[index].id();
        c.m.kernel.acquire(object, c.thread);
        c.set(1, index as u32);
        return match c.m.kernel.get::<ServerSession>(object) {
            Some(_) => c.m.receive_request(object, c.thread),
            None => Ok(()),
        };
    }
    // The wakeup writes the index, and the result once the request is translated.
    sleep(c, objects, ThreadStatus::WaitAny, WakeAction::ReplyAndReceive, -1);
    c.set(1, u32::MAX);
    Ok(())
}

/// Gives the client of `session` its reply and lets it go on.
fn reply(c: &mut Call<'_>, session: ObjId) -> KResult {
    let server = c.m.kernel.get_mut::<ServerSession>(session).ok_or(INVALID_HANDLE)?;
    // It counts as handled in any case.
    let client = server.handling.take();
    // TODO of the C++: whether it is this error if there is no request, too.
    let client = client.filter(|_| server.client.is_some()).ok_or(SESSION_CLOSED)?;
    // One that ended since does not wait for a reply.
    if c.m.kernel.get::<Thread>(client).is_none_or(|client| client.status != ThreadStatus::WaitIpc) {
        return Err(SESSION_CLOSED);
    }
    if let Err(code) = c.m.translate_command_buffer(c.thread, client, session, true) {
        // The console panics, and the C++ ends the program. Here the client hears of it.
        log::error!("The reply of a server could not be translated: {code:?}");
        if let Some(client) = c.m.kernel.get_mut::<Thread>(client) {
            client.context.r[0] = code.0;
        }
    }
    // This does not run the scheduler yet.
    c.m.kernel.resume_thread(&mut c.m.timing, client, WakeReason::Signal);
    Ok(())
}

pub fn create_port(c: &mut Call<'_>) -> KResult {
    let [name, max_sessions] = c.args([2, 3]);
    log::trace!("CreatePort max_sessions={max_sessions}");
    if name != 0 {
        // TODO of the C++, which ends the program.
        log::error!("Named ports are currently unimplemented");
        return Err(NOT_IMPLEMENTED);
    }
    let (server, client) = c.m.kernel.create_port(max_sessions, "UnknownPort", None);
    c.open(2, client)?;
    // The console does not take back the client's handle either if this fails.
    c.open(1, server)
}
pub fn create_session_to_port(c: &mut Call<'_>) -> KResult {
    let [port] = c.args([1]);
    let port = c.find::<ClientPort>(port)?.id();
    let session = c.m.connect(port)?;
    c.open(1, session)
}
pub fn create_session(c: &mut Call<'_>) -> KResult {
    let (server, client) = c.m.kernel.create_session("Unknown", None, None);
    c.open(1, server)?;
    c.open(2, client)
}
pub fn accept_session(c: &mut Call<'_>) -> KResult {
    let [port] = c.args([1]);
    let port = c.find::<ServerPort>(port)?.id();
    let session = c.m.kernel.accept(port)?;
    c.open(1, session)
}
