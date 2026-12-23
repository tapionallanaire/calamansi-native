// SPDX-License-Identifier: GPL-3.0-or-later
//! Threads, processes, resource limits, and the state of the system.

use super::Call;
use crate::errors::*;
use crate::machine::ShutdownRequest;
use crate::objects::{LOWEST_PRIORITY, LimitType, NewThread, ResourceLimit, Thread, ThreadStatus};
use crate::process::{CodeSet, Process};
use cal3ds_api::{ErrorLevel, ErrorModule, ErrorSummary, KResult, ResultCode, VAddr};

/// 0xD9001818
const PROCESS_NOT_FOUND: ResultCode =
    ResultCode::new(24, ErrorModule::OS, ErrorSummary::WrongArgument, ErrorLevel::Permanent);
/// 0xD9001819
const THREAD_NOT_FOUND: ResultCode =
    ResultCode::new(25, ErrorModule::OS, ErrorSummary::WrongArgument, ErrorLevel::Permanent);

impl Call<'_> {
    /// Best priority that threads of this process may have.
    fn best_priority(&self) -> u32 {
        let limit = self.this_process().resource_limit.as_ref();
        let limit = limit.and_then(|limit| self.m.kernel.get::<ResourceLimit>(limit.id()));
        limit.map_or(0, |limit| limit.max[LimitType::Priority as usize] as u32)
    }
    fn code_set(&self) -> Option<&CodeSet> {
        self.m.kernel.get(self.this_process().code_set.id())
    }
}

pub fn create_thread(c: &mut Call<'_>) -> KResult {
    const ANY_CORE: i32 = -1;
    const DEFAULT_CORE: i32 = -2;
    let [priority, entry, arg, stack_top, processor] = c.args([0, 1, 2, 3, 4]);
    if priority > LOWEST_PRIORITY {
        return Err(OUT_OF_RANGE);
    }
    let process = c.this_process();
    if priority < c.best_priority() && !process.no_thread_restrictions {
        return Err(NOT_AUTHORIZED);
    }
    let processor = match processor as i32 {
        // The one in the program's header.
        DEFAULT_CORE => i32::from(process.ideal_processor),
        ANY_CORE => {
            log::info!("Newly created thread is allowed to be run in any core, for now run in core 0.");
            0
        }
        core => core,
    };
    // TODO of the C++: a process outside of the base region may use core 2 only with bit 13 of the flags in its header,
    // and core 3 not at all (0xD9001BEA), unless it has `no_thread_restrictions`.
    if !(0..4).contains(&processor) {
        return Err(OUT_OF_RANGE);
    }
    let name = format!("{}-{entry:08X}", c.code_set().map_or("", |code| &code.name));
    log::trace!(
        "CreateThread entrypoint={entry:#010X} ({name}), arg={arg:#010X}, stacktop={stack_top:#010X}, \
         threadpriority={priority:#010X}, processorid={processor:#010X}"
    );
    c.create(LimitType::Thread, |c, _| {
        let (entry, stack_top) = (VAddr(entry), VAddr(stack_top));
        let new = NewThread { name, entry, priority, arg, processor, stack_top, owner: c.process, ready: true };
        let thread = c.m.kernel.create_thread(&mut c.m.timing, new)?;
        c.m.kernel.reschedule = true;
        Ok(thread)
    })
}
pub fn exit_thread(c: &mut Call<'_>) {
    log::trace!("ExitThread, pc={:#010X}", c.state.ctx.r[15]);
    c.m.kernel.exit_thread(&mut c.m.timing, c.thread);
    c.m.kernel.reschedule = true;
}
pub fn sleep_thread(c: &mut Call<'_>) {
    let ns = c.long([0, 1]);
    log::trace!("SleepThread nanoseconds={ns}");
    c.trace("SLEEP", |_| format!("t={ns}"));
    // To give way when no other thread can run would only cost a switch to the idle thread and back.
    if ns == 0 && !c.m.kernel.have_ready_threads(c.core) {
        return;
    }
    c.m.kernel.sleep_thread(&mut c.m.timing, c.thread, ThreadStatus::WaitSleep, Some(ns));
}

/// With what mutexes add to it.
pub fn get_thread_priority(c: &mut Call<'_>) -> KResult {
    let [handle] = c.args([1]);
    let thread = c.find::<Thread>(handle)?.id();
    let priority = c.m.kernel.get::<Thread>(thread).ok_or(INVALID_HANDLE)?.priority;
    c.set(1, priority);
    Ok(())
}
pub fn set_thread_priority(c: &mut Call<'_>) -> KResult {
    let [handle, priority] = c.args([0, 1]);
    if priority > LOWEST_PRIORITY {
        return Err(OUT_OF_RANGE);
    }
    let thread = c.find::<Thread>(handle)?.id();
    // The kernel asks the limit of the process that calls, not that of the thread's.
    if priority < c.best_priority() {
        return Err(NOT_AUTHORIZED);
    }
    c.m.kernel.set_priority(thread, priority);
    Ok(())
}
pub fn get_thread_id(c: &mut Call<'_>) -> KResult {
    let [handle] = c.args([1]);
    log::trace!("GetThreadId thread={handle:#010X}");
    let thread = c.find::<Thread>(handle)?.id();
    let id = c.m.kernel.get::<Thread>(thread).ok_or(INVALID_HANDLE)?.id;
    c.set(1, id);
    Ok(())
}
pub fn get_thread_info(c: &mut Call<'_>) -> KResult {
    /// Of Luma3DS.
    const TLS_ADDRESS: u32 = 0x1_0000;
    let [handle, what] = c.args([1, 2]);
    log::trace!("GetThreadInfo thread={handle:#010X} type={what}");
    let thread = c.find::<Thread>(handle)?.id();
    if what != TLS_ADDRESS {
        log::error!("unknown GetThreadInfo type={what}");
        return Err(INVALID_ENUM_VALUE);
    }
    let tls = c.m.kernel.get::<Thread>(thread).ok_or(INVALID_HANDLE)?.tls;
    c.set_long(tls.0.into());
    Ok(())
}
pub fn open_thread(c: &mut Call<'_>) -> KResult {
    let [process, thread_id] = c.args([1, 2]);
    if process == 0 {
        log::error!("Unimplemented svcOpenThread process_handle=0");
        return Err(THREAD_NOT_FOUND);
    }
    let process = c.find_process(process)?;
    let kernel = &c.m.kernel;
    let mut threads = kernel.threads().filter(|(_, thread)| thread.owner == process && thread.id == thread_id);
    let thread = threads.next().and_then(|(thread, _)| kernel.strong(thread)).ok_or(THREAD_NOT_FOUND)?;
    drop(threads);
    c.open(1, thread)
}

pub fn exit_process(c: &mut Call<'_>) {
    c.m.exit_process(c.process);
}
pub fn terminate_process(c: &mut Call<'_>) -> KResult {
    let [handle] = c.args([0]);
    let process = c.find_process(handle)?;
    c.m.exit_process(process);
    Ok(())
}
pub fn open_process(c: &mut Call<'_>) -> KResult {
    let [id] = c.args([1]);
    let process = c.m.kernel.process_by_id(id).and_then(|process| c.m.kernel.strong(process));
    c.open(1, process.ok_or(PROCESS_NOT_FOUND)?)
}
pub fn get_process_id(c: &mut Call<'_>) -> KResult {
    let [handle] = c.args([1]);
    log::trace!("GetProcessId process={handle:#010X}");
    let process = c.find_process(handle)?;
    let id = c.m.kernel.get::<Process>(process).ok_or(INVALID_HANDLE)?.id;
    c.set(1, id);
    Ok(())
}
pub fn get_process_id_of_thread(c: &mut Call<'_>) -> KResult {
    let [handle] = c.args([1]);
    log::trace!("GetProcessIdOfThread thread={handle:#010X}");
    let thread = c.find::<Thread>(handle)?.id();
    let owner = c.m.kernel.get::<Thread>(thread).and_then(|thread| c.m.kernel.get::<Process>(thread.owner));
    // The C++ ends the program if the process is gone.
    let id = owner.ok_or(INVALID_HANDLE)?.id;
    c.set(1, id);
    Ok(())
}
/// Ids of processes, as many as the program has room for.
pub fn get_process_list(c: &mut Call<'_>) -> KResult {
    let [list, room] = c.args([1, 2]);
    let space = c.space();
    if !space.is_mapped(VAddr(list), 1) {
        return Err(INVALID_POINTER);
    }
    let room = usize::try_from(room as i32).unwrap_or(0);
    let mut written = 0;
    for process in c.m.kernel.memory.processes.iter().take(room) {
        if let Some(process) = c.m.kernel.get::<Process>(process.id()) {
            space.write(VAddr(list.wrapping_add(4 * written)), process.id);
            written += 1;
        }
    }
    c.set(1, written);
    Ok(())
}

// Resource limits

pub fn get_resource_limit(c: &mut Call<'_>) -> KResult {
    let [handle] = c.args([1]);
    log::trace!("GetResourceLimit process={handle:#010X}");
    let process = c.find_process(handle)?;
    let limit = c.m.kernel.get::<Process>(process).and_then(|process| process.resource_limit.clone());
    c.open(1, limit.ok_or(INVALID_HANDLE)?)
}
pub fn get_current_values(c: &mut Call<'_>) -> KResult {
    // The C++ reads past its table for a type that does not exist.
    read_values(c, |limit, what| Ok(what.map_or(0, |what| limit.current[what as usize])))
}
pub fn get_limit_values(c: &mut Call<'_>) -> KResult {
    read_values(c, |limit, what| Ok(limit.max[what.ok_or(INVALID_ENUM_VALUE)? as usize]))
}
fn read_values(c: &mut Call<'_>, value: impl Fn(&ResourceLimit, Option<LimitType>) -> KResult<i32>) -> KResult {
    let [values, handle, names, count] = c.args([0, 1, 2, 3]);
    log::trace!("resource_limit={handle:08X}, names={names:08X}, name_count={count}");
    let limit = c.find::<ResourceLimit>(handle)?.id();
    let limit = c.m.kernel.get::<ResourceLimit>(limit).ok_or(INVALID_HANDLE)?;
    let space = c.space();
    for i in 0..count {
        let what = LimitType::from_raw(space.read(VAddr(names.wrapping_add(i.wrapping_mul(4)))));
        let value = i64::from(value(limit, what)?);
        space.write(VAddr(values.wrapping_add(i.wrapping_mul(8))), value);
    }
    Ok(())
}
pub fn set_limit_values(c: &mut Call<'_>) -> KResult {
    let [handle, names, values, count] = c.args([0, 1, 2, 3]);
    log::trace!("SetResourceLimitLimitValues resource_limit={handle:08X}, names={names:08X}, name_count={count}");
    let limit = c.find::<ResourceLimit>(handle)?.id();
    let space = c.space();
    for i in 0..count {
        let what = LimitType::from_raw(space.read(VAddr(names.wrapping_add(i.wrapping_mul(4)))));
        let what = what.ok_or(INVALID_ENUM_VALUE)?;
        let value: i64 = space.read(VAddr(values.wrapping_add(i.wrapping_mul(8))));
        let high = (value >> 32) as i32;
        if high < 0 {
            return Err(OUT_OF_RANGE_KERNEL);
        }
        // What the configuration page says goes along in the upper half.
        if what == LimitType::Commit && high != 0 {
            c.m.kernel.set_reported_app_memory(high as u32);
        }
        if let Some(limit) = c.m.kernel.get_mut::<ResourceLimit>(limit) {
            limit.max[what as usize] = value as i32;
        }
    }
    Ok(())
}

// The system

/// Many other values are known, but not what they are for.
pub fn kernel_set_state(c: &mut Call<'_>) -> KResult {
    /// There is nothing to start again, so this ends the emulation.
    const REBOOT: u32 = 7;
    /// Only of this emulator and its ancestors: the speed in percent. 0 is without a limit, 0xFFFF that of the user.
    const EMULATION_SPEED: u32 = 0x2_0000;
    let [state, arg1, arg2] = c.args([0, 1, 2]);
    match state {
        REBOOT => {
            c.m.ext.insert(ShutdownRequest);
            // So that the run loop sees it soon.
            c.m.kernel.reschedule = true;
        }
        EMULATION_SPEED => {
            let speed = arg1 as u16;
            c.m.frame_limit_override = (speed != 0xFFFF).then_some(f64::from(speed));
        }
        _ => log::error!("Unknown KernelSetState state={state} varg1={arg1} varg2={arg2}"),
    }
    Ok(())
}
/// Ends the emulation with an error report, which `Backend` makes: it knows the processor.
pub fn break_execution(c: &mut Call<'_>) {
    let reason = match c.args([0])[0] as u8 {
        0 => "PANIC",
        1 => "ASSERT",
        2 => "USER",
        _ => "UNKNOWN",
    };
    let text = format!("Emulated program broke execution! Reason: {reason}");
    log::error!(target: "Debug_Emulated", "{text}");
    for hook in c.m.hooks.guest_error.clone() {
        hook(c.m, None, &text);
    }
    c.m.kernel.reschedule = true;
}
/// Text for a debugger, or with length 0 a request for a file on its side. Nothing on a console that is sold in shops.
pub fn output_debug_string(c: &mut Call<'_>) {
    /// More than a log line can use, and less than a length can ask for.
    const MAX_LOGGED: u32 = 0x1_0000;
    let [address, len] = c.args([0, 1]);
    let space = c.space();
    if !space.is_mapped(VAddr(address), 1) {
        log::warn!("OutputDebugString called with invalid address {address:X}");
    } else if len == 0 {
        if let Some(hook) = c.m.hooks.debug_io {
            hook(c.m, VAddr(address));
        }
    } else if (len as i32) < 0 {
        log::warn!("OutputDebugString called with invalid length {}", len as i32);
    } else {
        let mut text = vec![0; len.min(MAX_LOGGED) as usize];
        space.read_block(VAddr(address), &mut text);
        log::debug!(target: "Debug_Emulated", "{}", String::from_utf8_lossy(&text));
    }
}
