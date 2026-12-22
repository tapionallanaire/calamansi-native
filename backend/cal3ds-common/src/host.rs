// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-concurrency-host`: Threads, queues, LRU and slot containers, arm64 host helpers and the fork's shared memory views.
//!
//! `std` covers `Condvar`, channels and `JoinHandle`; this has what it does not.

use std::sync::{Arc, OnceLock};

pub mod a64_abi;
pub mod memory_view;
mod queue;
mod store;
mod sync;
mod worker;

pub use memory_view::{AddressSpaceView, SharedBacking};
pub use queue::{Queue, RingBuffer, ThreadQueueList};
pub use store::{LruCache, SlotId, SlotVector};
pub use sync::{Barrier, Event, StopHook, StopThread, StopToken, spawn_detached, wait_detached, wait_or_stop};
pub use worker::ThreadWorker;

/// Kind of core a thread should run on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadRole {
    Emulation,
    GpuDecoder,
    Audio,
    Present,
    Background,
}

/// Name and priority of the calling thread.
///
/// Only `Background` changes the priority. The C++ asks for more with `pthread_setschedparam`, but Linux has a
/// single level in `SCHED_OTHER`, so that does nothing. Cores are chosen by the app, which knows the device.
pub fn set_thread_role(name: &str, role: ThreadRole) {
    set_thread_name(name);
    if role == ThreadRole::Background {
        set_low_priority(true);
    }
}

/// Everything else comes before the calling thread, until this is called with `false`.
pub fn set_low_priority(low: bool) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    // SAFETY: no pointers. On Linux a thread id means that thread alone.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as _, if low { 10 } else { 0 });
    }
    #[cfg(windows)]
    // SAFETY: the handle is a constant that means the calling thread.
    unsafe {
        windows::SetThreadPriority(windows::GetCurrentThread(), if low { -1 } else { 0 });
    }
}

fn set_thread_name(name: &str) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // Linux refuses a name of more than 15 bytes.
        let name = std::ffi::CString::new(&name.as_bytes()[..name.len().min(15)]).unwrap_or_default();
        // SAFETY: a C string that lives through the call.
        let error = unsafe { libc::pthread_setname_np(libc::pthread_self(), name.as_ptr()) };
        if error != 0 {
            log::error!("could not name a thread {name:?}: {}", std::io::Error::from_raw_os_error(error));
        }
    }
    #[cfg(windows)]
    {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: the name ends with 0 and lives through the call.
        unsafe { windows::SetThreadDescription(windows::GetCurrentThread(), name.as_ptr()) };
    }
}

/// Extensions of the arm64 host beyond the vector and FMA instructions that every one has. All `false` elsewhere.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuFeatures {
    pub aes: bool,
    /// SHA-1 too.
    pub sha2: bool,
    pub crc32: bool,
    pub lse: bool,
    pub fp16: bool,
    pub dotprod: bool,
}
pub fn cpu_features() -> &'static CpuFeatures {
    static FEATURES: OnceLock<CpuFeatures> = OnceLock::new();
    FEATURES.get_or_init(|| {
        #[cfg(target_arch = "aarch64")]
        {
            use std::arch::is_aarch64_feature_detected as has;
            CpuFeatures {
                aes: has!("aes"),
                sha2: has!("sha2"),
                crc32: has!("crc"),
                lse: has!("lse"),
                fp16: has!("fp16"),
                dotprod: has!("dotprod"),
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        CpuFeatures::default()
    })
}

/// What the kernel calls the chip, for the log. "Unknown" if it does not say.
pub fn cpu_name() -> String {
    let info = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let name = info.lines().find_map(|line| Some(line.split_once("Hardware\t: ")?.1));
    name.unwrap_or("Unknown").into()
}

/// Bytes of memory of the host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct MemoryInfo {
    installed: u64,
    available: u64,
    swap: u64,
}

fn memory_info() -> MemoryInfo {
    #[cfg(not(windows))]
    return parse_meminfo(&std::fs::read_to_string("/proc/meminfo").unwrap_or_default());
    #[cfg(windows)]
    {
        let mut status =
            windows::MemoryStatus { length: size_of::<windows::MemoryStatus>() as u32, ..Default::default() };
        // SAFETY: the struct is the one the function wants, with its length set.
        unsafe { windows::GlobalMemoryStatusEx(&mut status) };
        MemoryInfo {
            installed: status.total_phys,
            available: status.avail_phys,
            swap: status.total_page_file.saturating_sub(status.total_phys),
        }
    }
}

#[cfg(any(not(windows), test))]
fn parse_meminfo(text: &str) -> MemoryInfo {
    let value = |key: &str| {
        let line = text.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))?;
        line.trim().strip_suffix(" kB")?.parse::<u64>().ok()?.checked_mul(1024)
    };
    MemoryInfo {
        installed: value("MemTotal").unwrap_or(0),
        available: value("MemAvailable").unwrap_or(0),
        swap: value("SwapTotal").unwrap_or(0),
    }
}

/// Installed and available host memory, in bytes.
pub fn host_memory() -> (u64, u64) {
    let info = memory_info();
    (info.installed, info.available)
}
/// Swap space of the host, in bytes.
pub fn host_swap() -> u64 {
    memory_info().swap
}
/// Size of the host's memory pages. The guest's are 4 KiB.
pub fn page_size() -> usize {
    #[cfg(unix)]
    // SAFETY: no pointers.
    return unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    #[cfg(windows)]
    {
        let mut info = windows::SystemInfo::default();
        // SAFETY: the struct has the size and layout the function writes.
        unsafe { windows::GetSystemInfo(&mut info) };
        info.page_size as usize
    }
}

/// Bytes in a line of the data cache and of the instruction cache.
#[cfg(target_arch = "aarch64")]
fn cache_lines() -> (usize, usize) {
    let cache_type: usize;
    // SAFETY: reads a register that is open to programs. On chips whose cores differ the kernel answers with the
    // smallest line, which a fixed number or a value of one core would get wrong.
    unsafe { std::arch::asm!("mrs {}, ctr_el0", out(reg) cache_type, options(nomem, nostack, preserves_flags)) };
    // Words, as a power of two.
    (4 << (cache_type >> 16 & 0xF), 4 << (cache_type & 0xF))
}

/// Flushes the data cache and drops the instruction cache for freshly written code.
///
/// # Safety
/// `start..start + len` must be mapped, unless `len` is 0.
pub unsafe fn sync_instruction_cache(start: *const u8, len: usize) {
    // An empty slice points at an address that is not mapped, and the line around it would be touched.
    if len == 0 {
        return;
    }
    // On x86 the hardware sees to it.
    #[cfg(all(target_arch = "aarch64", not(windows)))]
    {
        use std::arch::asm;
        let (data, code) = cache_lines();
        let (start, end) = (start as usize, start as usize + len);
        // SAFETY: the caller promises that the range is mapped.
        unsafe {
            for line in (start & !(data - 1)..end).step_by(data) {
                asm!("dc cvau, {}", in(reg) line, options(nostack, preserves_flags));
            }
            asm!("dsb ish", options(nostack, preserves_flags));
            for line in (start & !(code - 1)..end).step_by(code) {
                asm!("ic ivau, {}", in(reg) line, options(nostack, preserves_flags));
            }
            asm!("dsb ish", "isb", options(nostack, preserves_flags));
        }
    }
    #[cfg(windows)]
    // SAFETY: the handle is a constant that means this process.
    unsafe {
        windows::FlushInstructionCache(windows::GetCurrentProcess(), start.cast(), len);
    }
}

/// Writes what the data cache holds of a range out to memory.
///
/// For memory a device reads without seeing through the processor's cache: a GPU that was handed the guest's
/// pages on a chip whose bus does not keep the two coherent (an Adreno 610's does not).
///
/// `false` where it is not known how to do that, and nothing was done.
///
/// # Safety
/// `start..start + len` must be mapped, unless `len` is 0.
pub unsafe fn write_out_data_cache(start: *const u8, len: usize) -> bool {
    #[cfg(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android")))]
    {
        if len == 0 {
            return true; // As in `sync_instruction_cache`.
        }
        let size = cache_lines().0;
        // SAFETY: the caller promises that the range is mapped.
        unsafe {
            for line in (start as usize & !(size - 1)..start as usize + len).step_by(size) {
                std::arch::asm!("dc cvac, {}", in(reg) line, options(nostack, preserves_flags));
            }
            std::arch::asm!("dsb sy", options(nostack, preserves_flags));
        }
        true
    }
    #[cfg(not(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android"))))]
    false
}

/// First library of `names` that loads. None of the callers may need it: they work without.
pub fn open_library(names: &[&str]) -> Option<Arc<libloading::Library>> {
    names.iter().find_map(|name| {
        // SAFETY: the callers name libraries of the system or of drivers, whose constructors expect to be run so.
        match unsafe { libloading::Library::new(name) } {
            Ok(library) => Some(Arc::new(library)),
            Err(error) => {
                log::info!("{name} was not loaded: {error}");
                None
            }
        }
    })
}

/// File name of a library on this host, such as `libvulkan.so.1`. A `minor` without `major` is left out.
pub fn library_name(name: &str, major: Option<u32>, minor: Option<u32>) -> String {
    let versions = major.into_iter().chain(major.and(minor));
    if cfg!(windows) {
        let versions: String = versions.map(|v| format!("-{v}")).collect();
        return format!("{name}{versions}.dll");
    }
    let prefix = if name.starts_with("lib") { "" } else { "lib" };
    let versions: String = versions.map(|v| format!(".{v}")).collect();
    if cfg!(target_vendor = "apple") {
        format!("{prefix}{name}{versions}.dylib")
    } else {
        format!("{prefix}{name}.so{versions}")
    }
}

/// The few functions of `kernel32` used here.
#[cfg(windows)]
mod windows {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Default)]
    pub struct MemoryStatus {
        pub length: u32,
        pub memory_load: u32,
        pub total_phys: u64,
        pub avail_phys: u64,
        pub total_page_file: u64,
        pub avail_page_file: u64,
        pub total_virtual: u64,
        pub avail_virtual: u64,
        pub avail_extended_virtual: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct SystemInfo {
        pub architecture: u32,
        pub page_size: u32,
        pub addresses: [usize; 2],
        pub processor_mask: usize,
        pub processors: u32,
        pub processor_type: u32,
        pub allocation_granularity: u32,
        pub processor_level: u16,
        pub processor_revision: u16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn GetCurrentThread() -> *mut c_void;
        pub fn GetCurrentProcess() -> *mut c_void;
        pub fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32;
        pub fn SetThreadDescription(thread: *mut c_void, description: *const u16) -> i32;
        pub fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
        pub fn GetSystemInfo(info: *mut SystemInfo);
        pub fn FlushInstructionCache(process: *mut c_void, start: *const c_void, len: usize) -> i32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_names() {
        let names = [
            library_name("vulkan", None, None),
            library_name("vulkan", Some(1), None),
            library_name("libfdk-aac", Some(2), Some(0)),
            library_name("x", None, Some(3)),
        ];
        if cfg!(windows) {
            assert_eq!(names, ["vulkan.dll", "vulkan-1.dll", "libfdk-aac-2-0.dll", "x.dll"]);
        } else if cfg!(not(target_vendor = "apple")) {
            assert_eq!(names, ["libvulkan.so", "libvulkan.so.1", "libfdk-aac.so.2.0", "libx.so"]);
        }
        assert!(open_library(&["no-such-library-cal3ds", "nor-this-one"]).is_none());
    }

    #[test]
    #[cfg(windows)]
    fn a_library_opens_after_one_that_does_not() {
        assert!(open_library(&["no-such-library-cal3ds", "kernel32.dll"]).is_some());
    }

    #[test]
    fn meminfo() {
        let text = "MemTotal:       11460296 kB\nMemFree:          318764 kB\nMemAvailable:    5241300 kB\n\
                    SwapCached:            4 kB\nSwapTotal:       8388604 kB\n";
        let expected = MemoryInfo { installed: 11460296 << 10, available: 5241300 << 10, swap: 8388604 << 10 };
        assert_eq!(parse_meminfo(text), expected);
        assert_eq!(parse_meminfo(""), MemoryInfo::default());
    }

    #[test]
    fn the_host_describes_itself() {
        let (installed, available) = host_memory();
        assert!(installed > 256 << 20 && available > 0 && available <= installed);
        assert!(page_size().is_power_of_two() && page_size() >= 4096);
        assert!(!cpu_name().is_empty());
        if cfg!(not(target_arch = "aarch64")) {
            assert_eq!(*cpu_features(), CpuFeatures::default());
        }
        host_swap();
    }

    #[test]
    fn thread_name_is_cut() {
        std::thread::spawn(|| {
            set_thread_role("0123456789abcdefgh", ThreadRole::Background);
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                assert_eq!(std::fs::read_to_string("/proc/thread-self/comm").unwrap(), "0123456789abcde\n");
                // SAFETY: no pointers.
                assert_eq!(unsafe { libc::getpriority(libc::PRIO_PROCESS, libc::gettid() as _) }, 10);
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn caches_can_be_told() {
        let data = [1u8; 1000];
        for (start, len) in [(0, 0), (0, 1000), (3, 1), (63, 130)] {
            // SAFETY: inside `data`.
            unsafe {
                sync_instruction_cache(data[start..].as_ptr(), len);
                let done = write_out_data_cache(data[start..].as_ptr(), len);
                assert_eq!(done, cfg!(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android"))));
            }
        }
        assert_eq!(data, [1; 1000]);
        // Of an empty slice, whose address is 4.
        let empty: *const u8 = std::ptr::NonNull::<u32>::dangling().as_ptr().cast();
        // SAFETY: the length is 0.
        unsafe {
            sync_instruction_cache(empty, 0);
            write_out_data_cache(empty, 0);
        }
    }
}
