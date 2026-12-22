// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/kernel (svc, svc_wrapper, wait_trace). Copyright Citra / Azahar Emulator Project
// contributors.
//! Unit `kernel-svc`: SVC table and handlers, with wait trace diagnostics.
//!
//! Supervisor calls. The table is private to this unit; numbers without an entry are logged.
//!
//! [`Machine::svc`] is all that the environment of a core has to call: it also frees what the call let go of, delivers
//! wakeups and passes on changes of memory. What it needs from crates above:
//!
//! - `svcKernelSetState` leaves a [`ShutdownRequest`] in [`Machine::ext`], which the run loop takes.
//! - The plugin loader puts a [`MemoryChangedHandle`] there.
//! - `svcBreak` calls `Hooks::guest_error`, and `svcOutputDebugString` with length 0 `Hooks::debug_io`.
//! - `Kernel::code_changes` has the ranges of `svcInvalidateInstructionCacheRange` and the like, besides other changes.
//!
//! Arguments of a call are in registers. The rule for them is that of ARM functions, except that pointers to results
//! take the place of an argument without being passed, and that arguments which would go onto the stack fill the free
//! registers from r0 on. Results follow the result code in r1 and up. A handler that has no result to give leaves the
//! registers as they are, where the C++ writes what happened to be on its own stack.

mod info;
mod memory;
mod objects;
#[cfg(test)]
mod tests;
mod threads;
pub mod wait_trace;

use crate::Machine;
use crate::kernel::{KObject, Kernel, Kind};
use crate::objects::LimitType;
use crate::perf::PerfSpan;
use crate::process::{Process, ProcessStatus};
use cal3ds_api::{CpuState, Handle, KRef, KResult, ObjId, ResultCode, SvcExit, code_of};
use cal3ds_common::logging::trace_markers::trace_detail;
use cal3ds_mem::AddressSpace;

use info::*;
use memory::*;
use objects::*;
use threads::*;

/// In [`Machine::ext`]: the program asked for a reboot, for which the emulation ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShutdownRequest;

/// In [`Machine::ext`]: gives a handle, in the current process, to the event that is signalled when the memory of the
/// plugin's process changes. The plugin loader puts it there.
#[derive(Clone, Copy)]
pub struct MemoryChangedHandle(pub fn(&mut Machine) -> KResult<Handle>);

#[derive(Clone, Copy)]
enum Handler {
    /// Its result goes into r0, and an error into the log.
    Coded(fn(&mut Call<'_>) -> KResult),
    /// Without a result code.
    Plain(fn(&mut Call<'_>)),
}
use Handler::{Coded, Plain};

struct Row {
    name: &'static str,
    /// Of the processor.
    cycles: u64,
    /// `None` is logged as unimplemented, and takes no time.
    run: Option<Handler>,
}
const fn row(name: &'static str, cycles: u64, run: Option<Handler>) -> Row {
    Row { name, cycles, run }
}

/// A call while it runs: who made it, and the registers.
struct Call<'a> {
    m: &'a mut Machine,
    state: &'a mut CpuState,
    core: usize,
    process: ObjId,
    thread: ObjId,
}

impl Call<'_> {
    fn args<const N: usize>(&self, registers: [usize; N]) -> [u32; N] {
        registers.map(|register| self.state.ctx.r[register])
    }
    /// A 64-bit argument from the registers of its lower and upper half.
    fn long(&self, registers: [usize; 2]) -> i64 {
        let [low, high] = self.args(registers);
        (u64::from(high) << 32 | u64::from(low)) as i64
    }
    fn set(&mut self, register: usize, value: u32) {
        self.state.ctx.r[register] = value;
    }
    /// The 64-bit result that several calls have, in r1 and r2.
    fn set_long(&mut self, value: i64) {
        self.set(1, value as u32);
        self.set(2, (value >> 32) as u32);
    }

    fn find<T: Kind>(&self, handle: Handle) -> KResult<KRef> {
        self.m.kernel.resolve_as::<T>(self.process, handle)
    }
    fn find_process(&self, handle: Handle) -> KResult<ObjId> {
        self.find::<Process>(handle).map(|process| process.id())
    }
    /// Gives the process a handle and returns that in `register`.
    fn open(&mut self, register: usize, object: KRef) -> KResult {
        let handle = self.m.kernel.open_handle(self.process, object)?;
        self.set(register, handle);
        Ok(())
    }
    fn this_process(&self) -> &Process {
        self.m.kernel.get(self.process).expect("a process that runs exists")
    }
    fn space(&self) -> AddressSpace {
        self.this_process().vm.space.clone()
    }

    /// Counts what `make` creates in the limit of the process, which `make` gets for the object to keep. The console
    /// refuses the call if the limit has no room, but [`Kernel::reserve`] never does.
    fn create(&mut self, what: LimitType, make: impl FnOnce(&mut Self, Option<KRef>) -> KResult<KRef>) -> KResult {
        let limit = self.this_process().resource_limit.clone();
        if let Some(limit) = &limit {
            self.m.kernel.reserve(limit.id(), what, 1);
        }
        let object = make(self, limit.clone()).inspect_err(|_| {
            // The C++ leaves it counted.
            if let Some(limit) = &limit {
                self.m.kernel.release(limit.id(), what, 1);
            }
        })?;
        self.open(1, object)
    }

    /// An entry in the wait trace, if one is under way.
    fn trace(&mut self, kind: &str, details: impl FnOnce(&Self) -> String) {
        if wait_trace::is_active(self.m) {
            let details = details(self);
            wait_trace::record(self.m, self.state, kind, &details);
        }
    }
    /// Type, name and id of an object, for the trace.
    fn describe(&self, object: ObjId) -> String {
        describe(&self.m.kernel, object)
    }
    /// The same without the type, for calls that only take one.
    fn describe_untyped(&self, object: ObjId) -> String {
        let text = self.describe(object);
        text.split_once(':').map_or(text.clone(), |(_, rest)| rest.into())
    }
}

fn describe(kernel: &Kernel, id: ObjId) -> String {
    let (kind, name) = match kernel.object(id) {
        Some(KObject::Event(object)) => ("Event", &object.name),
        Some(KObject::Mutex(object)) => ("Mutex", &object.name),
        Some(KObject::Semaphore(object)) => ("Semaphore", &object.name),
        Some(KObject::Timer(object)) => ("Timer", &object.name),
        Some(KObject::Thread(object)) => ("Thread", &object.name),
        Some(KObject::ServerPort(object)) => ("ServerPort", &object.name),
        Some(KObject::ServerSession(object)) => ("ServerSession", &object.name),
        _ => return format!("Object@{:X}", id.index),
    };
    format!("{kind}:{name}@{:X}", id.index)
}

impl Machine {
    /// Runs SVC `number` for the thread on `core`. Arguments and results are in `state`.
    ///
    /// Before this returns, the sessions that the call closed are told to their modules, threads that woke have their
    /// replies, and [`Machine::pass_on_memory_changes`] was called.
    pub fn svc(&mut self, core: usize, state: &mut CpuState, number: u32) -> SvcExit {
        self.perf.begin(PerfSpan::Svc);
        let exit = self.run_svc(core, state, number);
        self.perf.end(PerfSpan::Svc);
        exit
    }

    fn run_svc(&mut self, core: usize, state: &mut CpuState, number: u32) -> SvcExit {
        debug_assert_eq!(core, self.kernel.running_core());
        // It takes no time, so the timing of the game stays as it was.
        if number == wait_trace::POINT_NUMBER && wait_trace::hit_point(self, state) {
            return SvcExit::Continue;
        }
        let Some(row) = TABLE.get(number as usize) else {
            log::error!("unknown svc={number:#04X}");
            return SvcExit::Continue;
        };
        log::trace!("calling {}", row.name);
        let Some(run) = row.run else {
            log::error!("unimplemented SVC function {number:02X} {}(..)", row.name);
            return SvcExit::Continue;
        };
        let (Some(process), Some(thread)) = (self.kernel.process_on(core), self.kernel.thread_on(core)) else {
            log::error!("{} without a thread on core {core}", row.name);
            return SvcExit::Stop;
        };
        debug_assert!(
            self.kernel.get::<Process>(process).is_some_and(|process| process.status == ProcessStatus::Running),
            "a thread of a process that ended runs"
        );
        let layout = |m: &Self| m.kernel.get::<Process>(process).map(|process| process.vm.changes());
        let before = layout(self);

        {
            let _trace = trace_detail(row.name);
            self.timing.add_instructions(row.cycles);
            wait_trace::enter(self, state);
            let mut call = Call { m: self, state, core, process, thread };
            match run {
                Coded(run) => {
                    let result = run(&mut call);
                    let code = code_of(&result);
                    if code.is_error() {
                        log_error(number, code);
                    }
                    call.set(0, code.0);
                }
                Plain(run) => run(&mut call),
            }
            wait_trace::leave(self);
        }

        // The calls that close handles or end threads. The C++ frees an object with its last reference, and whoever
        // waits for a session hears at once that the other end is gone. The rest can wait for VBlank.
        if matches!(number, 0x03 | 0x09 | 0x23 | 0x32 | 0x4F | 0x76) {
            self.collect();
        }
        self.deliver_wakes();
        self.pass_on_memory_changes();
        if self.kernel.reschedule || !self.kernel.code_changes.is_empty() || layout(self) != before {
            SvcExit::Stop
        } else {
            SvcExit::Continue
        }
    }
}

fn log_error(number: u32, code: ResultCode) {
    log::error!(
        "svc={number:#04X} raw={:#010X} level={} summary={} module={} description={}",
        code.0,
        code.0 >> 27,
        code.0 >> 21 & 0x3F,
        code.module(),
        code.description()
    );
}

/// Name in logs and the call trace.
pub fn name(number: u32) -> &'static str {
    TABLE.get(number as usize).map_or("Unknown", |row| row.name)
}

/// Handlers, and the cycles that the calls take.
///
/// The cycles are averages from a console, taken with a profiler of our own.
// TODO of the C++:
// 1. The profiler did not cope well with switches between threads, so the values are not very exact, and some had to be
//    corrected by hand.
// 2. The values come from several games, which do not use every call. 1000 stands for those that could not be measured.
#[rustfmt::skip]
const TABLE: [Row; 180] = [
    row("Unknown", 0, None), // 00
    row("ControlMemory", 1000, Some(Coded(control_memory))), // 01
    row("QueryMemory", 1000, Some(Coded(query_memory))), // 02
    row("ExitProcess", 1000, Some(Plain(exit_process))), // 03
    row("GetProcessAffinityMask", 1000, None), // 04
    row("SetProcessAffinityMask", 1000, None), // 05
    row("GetProcessIdealProcessor", 1000, None), // 06
    row("SetProcessIdealProcessor", 1000, None), // 07
    row("CreateThread", 5214, Some(Coded(create_thread))), // 08
    row("ExitThread", 1000, Some(Plain(exit_thread))), // 09
    row("SleepThread", 946, Some(Plain(sleep_thread))), // 0A
    row("GetThreadPriority", 616, Some(Coded(get_thread_priority))), // 0B
    row("SetThreadPriority", 1812, Some(Coded(set_thread_priority))), // 0C
    row("GetThreadAffinityMask", 1000, None), // 0D
    row("SetThreadAffinityMask", 1000, None), // 0E
    row("GetThreadIdealProcessor", 1000, None), // 0F
    row("SetThreadIdealProcessor", 1000, None), // 10
    row("GetCurrentProcessorNumber", 1000, None), // 11
    row("Run", 1000, None), // 12
    row("CreateMutex", 1000, Some(Coded(create_mutex))), // 13
    row("ReleaseMutex", 1324, Some(Coded(release_mutex))), // 14
    row("CreateSemaphore", 1000, Some(Coded(create_semaphore))), // 15
    row("ReleaseSemaphore", 2713, Some(Coded(release_semaphore))), // 16
    row("CreateEvent", 4329, Some(Coded(create_event))), // 17
    row("SignalEvent", 3285, Some(Coded(signal_event))), // 18
    row("ClearEvent", 1389, Some(Coded(clear_event))), // 19
    row("CreateTimer", 1000, Some(Coded(create_timer))), // 1A
    row("SetTimer", 5163, Some(Coded(set_timer))), // 1B
    row("CancelTimer", 1000, Some(Coded(cancel_timer))), // 1C
    row("ClearTimer", 1000, Some(Coded(clear_timer))), // 1D
    row("CreateMemoryBlock", 1000, Some(Coded(create_memory_block))), // 1E
    row("MapMemoryBlock", 1000, Some(Coded(map_memory_block))), // 1F
    row("UnmapMemoryBlock", 1000, Some(Coded(unmap_memory_block))), // 20
    row("CreateAddressArbiter", 1000, Some(Coded(create_address_arbiter))), // 21
    row("ArbitrateAddress", 5664, Some(Coded(arbitrate_address))), // 22
    row("CloseHandle", 2937, Some(Coded(close_handle))), // 23
    row("WaitSynchronization1", 4005, Some(Coded(wait_synchronization1))), // 24
    row("WaitSynchronizationN", 6918, Some(Coded(wait_synchronization_n))), // 25
    row("SignalAndWait", 1000, None), // 26
    row("DuplicateHandle", 1000, Some(Coded(duplicate_handle))), // 27
    row("GetSystemTick", 340, Some(Plain(get_system_tick))), // 28
    row("GetHandleInfo", 1000, Some(Coded(get_handle_info))), // 29
    row("GetSystemInfo", 1000, Some(Coded(get_system_info))), // 2A
    row("GetProcessInfo", 1510, Some(Coded(get_process_info))), // 2B
    row("GetThreadInfo", 1000, Some(Coded(get_thread_info))), // 2C
    row("ConnectToPort", 1000, Some(Coded(connect_to_port))), // 2D
    row("SendSyncRequest1", 1000, None), // 2E
    row("SendSyncRequest2", 1000, None), // 2F
    row("SendSyncRequest3", 1000, None), // 30
    row("SendSyncRequest4", 1000, None), // 31
    row("SendSyncRequest", 5825, Some(Coded(send_sync_request))), // 32
    row("OpenProcess", 1000, Some(Coded(open_process))), // 33
    row("OpenThread", 1000, Some(Coded(open_thread))), // 34
    row("GetProcessId", 1000, Some(Coded(get_process_id))), // 35
    row("GetProcessIdOfThread", 1000, Some(Coded(get_process_id_of_thread))), // 36
    row("GetThreadId", 677, Some(Coded(get_thread_id))), // 37
    row("GetResourceLimit", 1000, Some(Coded(get_resource_limit))), // 38
    row("GetResourceLimitLimitValues", 1000, Some(Coded(get_limit_values))), // 39
    row("GetResourceLimitCurrentValues", 1000, Some(Coded(get_current_values))), // 3A
    row("GetThreadContext", 1000, None), // 3B
    row("Break", 1000, Some(Plain(break_execution))), // 3C
    row("OutputDebugString", 1000, Some(Plain(output_debug_string))), // 3D
    row("ControlPerformanceCounter", 1000, None), // 3E
    row("Unknown", 1000, None), // 3F
    row("Unknown", 1000, None), // 40
    row("Unknown", 1000, None), // 41
    row("Unknown", 1000, None), // 42
    row("Unknown", 1000, None), // 43
    row("Unknown", 1000, None), // 44
    row("Unknown", 1000, None), // 45
    row("Unknown", 1000, None), // 46
    row("CreatePort", 1000, Some(Coded(create_port))), // 47
    row("CreateSessionToPort", 5122, Some(Coded(create_session_to_port))), // 48
    row("CreateSession", 3492, Some(Coded(create_session))), // 49
    row("AcceptSession", 1842, Some(Coded(accept_session))), // 4A
    row("ReplyAndReceive1", 1000, None), // 4B
    row("ReplyAndReceive2", 1000, None), // 4C
    row("ReplyAndReceive3", 1000, None), // 4D
    row("ReplyAndReceive4", 1000, None), // 4E
    row("ReplyAndReceive", 8762, Some(Coded(reply_and_receive))), // 4F
    row("BindInterrupt", 1000, None), // 50
    row("UnbindInterrupt", 1000, None), // 51
    row("InvalidateProcessDataCache", 9609, Some(Coded(data_cache))), // 52
    row("StoreProcessDataCache", 7174, Some(Coded(data_cache))), // 53
    row("FlushProcessDataCache", 9084, Some(Coded(data_cache))), // 54
    row("StartInterProcessDma", 9146, None), // 55
    row("StopDma", 1163, None), // 56
    row("GetDmaState", 2222, None), // 57
    row("RestartDma", 8096, None), // 58
    row("SetGpuProt", 356, None), // 59
    row("SetWifiEnabled", 1000, None), // 5A
    row("Unknown", 1000, None), // 5B
    row("Unknown", 1000, None), // 5C
    row("Unknown", 1000, None), // 5D
    row("Unknown", 1000, None), // 5E
    row("Unknown", 1000, None), // 5F
    row("DebugActiveProcess", 1000, None), // 60
    row("BreakDebugProcess", 1000, None), // 61
    row("TerminateDebugProcess", 1000, None), // 62
    row("GetProcessDebugEvent", 1000, None), // 63
    row("ContinueDebugEvent", 1000, None), // 64
    row("GetProcessList", 1000, Some(Coded(get_process_list))), // 65
    row("GetThreadList", 1000, None), // 66
    row("GetDebugThreadContext", 1000, None), // 67
    row("SetDebugThreadContext", 1000, None), // 68
    row("QueryDebugProcessMemory", 1000, None), // 69
    row("ReadProcessMemory", 1000, None), // 6A
    row("WriteProcessMemory", 1000, None), // 6B
    row("SetHardwareBreakPoint", 1000, None), // 6C
    row("GetDebugThreadParam", 1000, None), // 6D
    row("Unknown", 1000, None), // 6E
    row("Unknown", 1000, None), // 6F
    row("ControlProcessMemory", 1000, None), // 70
    row("MapProcessMemory", 1000, None), // 71
    row("UnmapProcessMemory", 1000, None), // 72
    row("CreateCodeSet", 1000, None), // 73
    row("RandomStub", 1000, None), // 74
    row("CreateProcess", 1000, None), // 75
    row("TerminateProcess", 1000, Some(Coded(terminate_process))), // 76
    row("SetProcessResourceLimits", 1000, None), // 77
    row("CreateResourceLimit", 1000, None), // 78
    row("SetResourceLimitLimitValues", 1000, Some(Coded(set_limit_values))), // 79
    row("AddCodeSegment", 1000, None), // 7A
    row("Backdoor", 1000, None), // 7B
    row("KernelSetState", 1000, Some(Coded(kernel_set_state))), // 7C
    row("QueryProcessMemory", 1000, Some(Coded(query_process_memory))), // 7D
    row("Unused", 1000, None), // 7E
    row("Unused", 1000, None), // 7F
    row("CustomBackdoor", 1000, None), // 80
    row("Unused", 1000, None), // 81
    row("Unused", 1000, None), // 82
    row("Unused", 1000, None), // 83
    row("Unused", 1000, None), // 84
    row("Unused", 1000, None), // 85
    row("Unused", 1000, None), // 86
    row("Unused", 1000, None), // 87
    row("Unused", 1000, None), // 88
    row("Unused", 1000, None), // 89
    row("Unused", 1000, None), // 8A
    row("Unused", 1000, None), // 8B
    row("Unused", 1000, None), // 8C
    row("Unused", 1000, None), // 8D
    row("Unused", 1000, None), // 8E
    row("Unused", 1000, None), // 8F
    row("ConvertVaToPa", 1000, Some(Plain(convert_va_to_pa))), // 90
    row("FlushDataCacheRange", 1000, None), // 91
    row("FlushEntireDataCache", 1000, None), // 92
    row("InvalidateInstructionCacheRange", 1000, Some(Coded(invalidate_instruction_cache_range))), // 93
    row("InvalidateEntireInstructionCache", 1000, Some(Coded(invalidate_entire_instruction_cache))), // 94
    row("Unused", 1000, None), // 95
    row("Unused", 1000, None), // 96
    row("Unused", 1000, None), // 97
    row("Unused", 1000, None), // 98
    row("Unused", 1000, None), // 99
    row("Unused", 1000, None), // 9A
    row("Unused", 1000, None), // 9B
    row("Unused", 1000, None), // 9C
    row("Unused", 1000, None), // 9D
    row("Unused", 1000, None), // 9E
    row("Unused", 1000, None), // 9F
    row("MapProcessMemoryEx", 1000, Some(Coded(map_process_memory_ex))), // A0
    row("UnmapProcessMemoryEx", 1000, Some(Coded(unmap_process_memory_ex))), // A1
    row("ControlMemoryEx", 1000, None), // A2
    row("ControlMemoryUnsafe", 1000, None), // A3
    row("Unused", 1000, None), // A4
    row("Unused", 1000, None), // A5
    row("Unused", 1000, None), // A6
    row("Unused", 1000, None), // A7
    row("Unused", 1000, None), // A8
    row("Unused", 1000, None), // A9
    row("Unused", 1000, None), // AA
    row("Unused", 1000, None), // AB
    row("Unused", 1000, None), // AC
    row("Unused", 1000, None), // AD
    row("Unused", 1000, None), // AE
    row("Unused", 1000, None), // AF
    row("ControlService", 1000, None), // B0
    row("CopyHandle", 1000, None), // B1
    row("TranslateHandle", 1000, None), // B2
    row("ControlProcess", 1000, Some(Coded(control_process))), // B3
];
