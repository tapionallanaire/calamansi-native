// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/run_ahead_ram.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-memory`: the one handler of memory faults in the process.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, Once};

/// A fault inside guest memory views. One handler per process serves JIT fastmem and Run-Ahead write
/// tracking, because two libraries that both install a SIGSEGV handler lose faults to each other.
pub trait FaultClient: Send + Sync {
    /// Runs in the signal handler: no allocation, no lock. `true` if the access may be tried again.
    /// `context` is the host's `ucontext_t` or `CONTEXT`, which the JIT patches to skip the access.
    fn fault(&self, addr: *const u8, write: bool, context: *mut c_void) -> bool;
}

/// Nodes are never freed, only emptied, so the handler can walk the list without a lock.
struct Node {
    client: AtomicPtr<Arc<dyn FaultClient>>,
    next: AtomicPtr<Node>,
}

static FIRST: AtomicPtr<Node> = AtomicPtr::new(null_mut());
/// Handlers that are looking at clients right now.
static LOOKING: AtomicUsize = AtomicUsize::new(0);
static INSTALL: Once = Once::new();

/// Installs the handler on the first call. Clients are asked in the order they came.
///
/// A client stays until [`remove_fault_client`], also when everything else has dropped it.
pub fn add_fault_client(client: Arc<dyn FaultClient>) {
    let node = new_node(client);
    let mut link = &FIRST;
    // The end of the list, so that the order is the order of the calls.
    while let Err(next) = link.compare_exchange(null_mut(), node, Ordering::SeqCst, Ordering::SeqCst) {
        // SAFETY: nodes are never freed.
        link = unsafe { &(*next).next };
    }
    INSTALL.call_once(host::install);
}

/// As [`add_fault_client`], but this one is asked before all that are there. Run-Ahead opens a page that it has shut
/// itself; the recompiler would take that for an access it has to make in another way from then on.
pub fn add_fault_client_first(client: Arc<dyn FaultClient>) {
    let node = new_node(client);
    let mut first = FIRST.load(Ordering::SeqCst);
    loop {
        // SAFETY: nodes are never freed.
        unsafe { (*node).next.store(first, Ordering::SeqCst) };
        match FIRST.compare_exchange(first, node, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break,
            Err(now) => first = now,
        }
    }
    INSTALL.call_once(host::install);
}
fn new_node(client: Arc<dyn FaultClient>) -> *mut Node {
    let client = AtomicPtr::new(Box::into_raw(Box::new(client)));
    Box::into_raw(Box::new(Node { client, next: AtomicPtr::new(null_mut()) }))
}

/// Returns once no handler uses the client any more. Never call it from a handler.
pub fn remove_fault_client(client: &Arc<dyn FaultClient>) {
    let mut at = FIRST.load(Ordering::SeqCst);
    // SAFETY: nodes are never freed; a client is freed only below, after the handlers have left.
    while let Some(node) = unsafe { at.as_ref() } {
        let held = node.client.load(Ordering::SeqCst);
        if !held.is_null()
            && unsafe { Arc::ptr_eq(&*held, client) }
            && node.client.compare_exchange(held, null_mut(), Ordering::SeqCst, Ordering::SeqCst).is_ok()
        {
            while LOOKING.load(Ordering::SeqCst) != 0 {
                std::thread::yield_now();
            }
            drop(unsafe { Box::from_raw(held) });
        }
        at = node.next.load(Ordering::SeqCst);
    }
}

fn ask_clients(addr: *const u8, write: bool, context: *mut c_void) -> bool {
    LOOKING.fetch_add(1, Ordering::SeqCst);
    let mut handled = false;
    let mut at = FIRST.load(Ordering::SeqCst);
    // SAFETY: as in `remove_fault_client`, which waits for LOOKING before it frees a client.
    while let Some(node) = unsafe { at.as_ref() }
        && !handled
    {
        handled = unsafe { node.client.load(Ordering::SeqCst).as_ref() }
            .is_some_and(|client| client.fault(addr, write, context));
        at = node.next.load(Ordering::SeqCst);
    }
    LOOKING.fetch_sub(1, Ordering::SeqCst);
    handled
}

#[cfg(unix)]
mod host {
    use super::*;
    use libc::{SA_ONSTACK, SA_SIGINFO, SIG_DFL, SIG_IGN, SIGSEGV, siginfo_t};
    use std::mem::zeroed;
    use std::sync::OnceLock;

    static PREVIOUS: OnceLock<libc::sigaction> = OnceLock::new();

    pub fn install() {
        // SAFETY: plain calls with valid pointers. The old action is stored before ours can run.
        unsafe {
            let mut old: libc::sigaction = zeroed();
            libc::sigaction(SIGSEGV, std::ptr::null(), &mut old);
            let _ = PREVIOUS.set(old);
            let mut action: libc::sigaction = zeroed();
            action.sa_sigaction = handler as *const () as usize;
            action.sa_flags = SA_SIGINFO | SA_ONSTACK;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(SIGSEGV, &action, null_mut()) != 0 {
                log::error!("no handler for memory faults: {}", std::io::Error::last_os_error());
            }
        }
    }

    unsafe extern "C" fn handler(signal: i32, info: *mut siginfo_t, context: *mut c_void) {
        // SAFETY: the host calls this with valid pointers.
        unsafe {
            // A client may make calls that change errno, and the interrupted code may be about to read it.
            let errno = errno();
            let saved = *errno;
            let handled = !info.is_null() && ask_clients((*info).si_addr().cast(), is_write(context), context);
            *errno = saved;
            if handled {
                return;
            }
            // Not ours: the handler that was there before, or the crash it is.
            if let Some(old) = PREVIOUS.get() {
                match old.sa_sigaction {
                    SIG_DFL | SIG_IGN => {}
                    old_handler if old.sa_flags & SA_SIGINFO != 0 => {
                        let call: unsafe extern "C" fn(i32, *mut siginfo_t, *mut c_void) =
                            std::mem::transmute(old_handler);
                        return call(signal, info, context);
                    }
                    old_handler => {
                        let call: unsafe extern "C" fn(i32) = std::mem::transmute(old_handler);
                        return call(signal);
                    }
                }
            }
            let mut default: libc::sigaction = zeroed();
            default.sa_sigaction = SIG_DFL;
            libc::sigaction(signal, &default, null_mut());
            libc::raise(signal);
        }
    }

    unsafe fn errno() -> *mut i32 {
        #[cfg(target_os = "android")]
        return unsafe { libc::__errno() };
        #[cfg(target_os = "linux")]
        return unsafe { libc::__errno_location() };
        #[cfg(not(any(target_os = "android", target_os = "linux")))]
        return unsafe { libc::__error() };
    }

    /// Whether the access that faulted was a store. `true` where the host does not say, because a client
    /// that waits for writes must not miss one.
    unsafe fn is_write(context: *mut c_void) -> bool {
        let Some(context) = (unsafe { context.cast::<libc::ucontext_t>().as_ref() }) else { return true };
        #[cfg(all(target_arch = "aarch64", any(target_os = "android", target_os = "linux")))]
        {
            // Records behind the registers of `mcontext_t`: magic, size, content. Zeroes end them.
            const RECORDS: usize = 288;
            const RECORDS_SIZE: usize = 4096;
            const ESR_MAGIC: u32 = 0x4553_5201;
            let records = unsafe { (&raw const context.uc_mcontext).cast::<u8>().add(RECORDS) };
            let mut at = 0;
            while at + 16 <= RECORDS_SIZE {
                let (magic, size) =
                    unsafe { (records.add(at).cast::<u32>().read(), records.add(at + 4).cast::<u32>().read()) };
                if magic == ESR_MAGIC {
                    // Bit 6 of the syndrome of a data abort: write, not read.
                    return unsafe { records.add(at + 8).cast::<u64>().read() } & (1 << 6) != 0;
                }
                if magic == 0 || size == 0 {
                    break;
                }
                at += size as usize;
            }
            true
        }
        #[cfg(all(target_arch = "x86_64", any(target_os = "android", target_os = "linux")))]
        {
            // Bit 1 of the page fault's error code.
            context.uc_mcontext.gregs[libc::REG_ERR as usize] & 2 != 0
        }
        #[cfg(not(all(
            any(target_arch = "aarch64", target_arch = "x86_64"),
            any(target_os = "android", target_os = "linux")
        )))]
        {
            let _ = context;
            true
        }
    }
}

#[cfg(windows)]
mod host {
    use super::*;
    use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
    use windows_sys::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_POINTERS};

    pub fn install() {
        // SAFETY: the handler lives as long as the process.
        if unsafe { AddVectoredExceptionHandler(1, Some(handler)) }.is_null() {
            log::error!("no handler for memory faults: {}", std::io::Error::last_os_error());
        }
    }

    unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
        const CONTINUE_EXECUTION: i32 = -1;
        const CONTINUE_SEARCH: i32 = 0;
        // SAFETY: the host calls this with valid pointers.
        let (record, context) = unsafe { (&*(*info).ExceptionRecord, (*info).ContextRecord) };
        if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION || record.NumberParameters < 2 {
            return CONTINUE_SEARCH;
        }
        let (write, addr) = (record.ExceptionInformation[0] == 1, record.ExceptionInformation[1]);
        if ask_clients(addr as *const u8, write, context.cast()) { CONTINUE_EXECUTION } else { CONTINUE_SEARCH }
    }
}
