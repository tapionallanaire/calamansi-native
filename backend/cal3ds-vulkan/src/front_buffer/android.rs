// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-present`: the functions of `libandroid.so` that the front buffer needs. Android 10 to 13 brought them, so
//! they are looked up while the program runs. Tests bring their own.

use std::ffi::{c_char, c_int, c_void};
use std::sync::OnceLock;

/// `AHardwareBuffer_Desc`
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct BufferDesc {
    pub width: u32,
    pub height: u32,
    pub layers: u32,
    pub format: u32,
    pub usage: u64,
    /// In pixels, as the platform says.
    pub stride: u32,
    pub reserved0: u32,
    pub reserved1: u64,
}
impl BufferDesc {
    pub fn new(width: u32, height: u32, usage: u64) -> Self {
        const R8G8B8A8_UNORM: u32 = 1;
        Self { width, height, layers: 1, format: R8G8B8A8_UNORM, usage, ..Default::default() }
    }
}
/// `ARect`
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// `AHardwareBuffer_UsageFlags`
pub(super) mod usage {
    pub const CPU_WRITE_OFTEN: u64 = 3 << 4;
    pub const GPU_SAMPLED_IMAGE: u64 = 1 << 8;
    pub const GPU_FRAMEBUFFER: u64 = 1 << 9;
    pub const COMPOSER_OVERLAY: u64 = 1 << 11;
    pub const FRONT_BUFFER: u64 = 1 << 32;

    /// Of a front buffer that the GPU writes, one that the CPU writes, and a layer that only tells the time.
    pub const BY_GPU: u64 = GPU_FRAMEBUFFER | GPU_SAMPLED_IMAGE | COMPOSER_OVERLAY | FRONT_BUFFER;
    pub const BY_CPU: u64 = PROBE | FRONT_BUFFER;
    pub const PROBE: u64 = CPU_WRITE_OFTEN | GPU_SAMPLED_IMAGE | COMPOSER_OVERLAY;
}

// `AHardwareBuffer`, `ASurfaceControl` and so on.
pub(super) type Buffer = *mut c_void;
pub(super) type Control = *mut c_void;
pub(super) type Transaction = *mut c_void;
pub(super) type Choreographer = *mut c_void;
pub(super) type Looper = *mut c_void;
pub(super) type OnVsync = unsafe extern "C" fn(*const c_void, *mut c_void);
pub(super) type OnRefreshRate = unsafe extern "C" fn(i64, *mut c_void);
pub(super) type OnComplete = unsafe extern "C" fn(*mut c_void, *mut c_void);

macro_rules! functions {
    ($(#[$doc:meta])* $name:ident { $($field:ident: $symbol:literal fn($($argument:ty),*) $(-> $result:ty)?;)* }) => {
        $(#[$doc])*
        #[derive(Clone, Copy)]
        pub(super) struct $name {
            $(pub $field: unsafe extern "C" fn($($argument),*) $(-> $result)?,)*
        }
        impl $name {
            /// `None` if one is missing.
            fn load(library: &libloading::Library) -> Option<Self> {
                // SAFETY: the types are those of the NDK.
                unsafe { Some(Self { $($field: *library.get(concat!($symbol, "\0").as_bytes()).ok()?,)* }) }
            }
        }
    };
}
functions! {
    /// Buffers and layers.
    Core {
        allocate: "AHardwareBuffer_allocate" fn(*const BufferDesc, *mut Buffer) -> c_int;
        release: "AHardwareBuffer_release" fn(Buffer);
        window_width: "ANativeWindow_getWidth" fn(*mut c_void) -> i32;
        window_height: "ANativeWindow_getHeight" fn(*mut c_void) -> i32;
        create_control: "ASurfaceControl_createFromWindow" fn(*mut c_void, *const c_char) -> Control;
        release_control: "ASurfaceControl_release" fn(Control);
        begin: "ASurfaceTransaction_create" fn() -> Transaction;
        delete: "ASurfaceTransaction_delete" fn(Transaction);
        apply: "ASurfaceTransaction_apply" fn(Transaction);
        set_visibility: "ASurfaceTransaction_setVisibility" fn(Transaction, Control, i8);
        set_z: "ASurfaceTransaction_setZOrder" fn(Transaction, Control, i32);
        set_buffer: "ASurfaceTransaction_setBuffer" fn(Transaction, Control, Buffer, c_int);
        set_transparency: "ASurfaceTransaction_setBufferTransparency" fn(Transaction, Control, i8);
        set_geometry: "ASurfaceTransaction_setGeometry" fn(Transaction, Control, *const Rect, *const Rect, i32);
    }
}
functions! {
    /// The clock of the main display.
    Vsync {
        prepare_looper: "ALooper_prepare" fn(c_int) -> Looper;
        poll: "ALooper_pollOnce" fn(c_int, *mut c_int, *mut c_int, *mut *mut c_void) -> c_int;
        wake: "ALooper_wake" fn(Looper);
        choreographer: "AChoreographer_getInstance" fn() -> Choreographer;
        post: "AChoreographer_postVsyncCallback" fn(Choreographer, OnVsync, *mut c_void);
    }
}
functions! {
    /// When the display will show what is made in this frame.
    Timeline {
        preferred: "AChoreographerFrameCallbackData_getPreferredFrameTimelineIndex" fn(*const c_void) -> usize;
        presentation:
            "AChoreographerFrameCallbackData_getFrameTimelineExpectedPresentationTimeNanos"
            fn(*const c_void, usize) -> i64;
    }
}
functions! {
    RefreshRate {
        register: "AChoreographer_registerRefreshRateCallback" fn(Choreographer, OnRefreshRate, *mut c_void);
        unregister: "AChoreographer_unregisterRefreshRateCallback" fn(Choreographer, OnRefreshRate, *mut c_void);
    }
}
functions! {
    /// Buffers that the CPU writes, and the clock of a second display.
    Secondary {
        describe: "AHardwareBuffer_describe" fn(Buffer, *mut BufferDesc);
        lock: "AHardwareBuffer_lock" fn(Buffer, u64, i32, *const Rect, *mut *mut c_void) -> c_int;
        unlock: "AHardwareBuffer_unlock" fn(Buffer, *mut i32) -> c_int;
        set_on_complete: "ASurfaceTransaction_setOnComplete" fn(Transaction, *mut c_void, OnComplete);
        previous_release_fence:
            "ASurfaceTransactionStats_getPreviousReleaseFenceFd" fn(*mut c_void, Control) -> c_int;
    }
}
functions! {
    Reparent { set_parent: "ASurfaceTransaction_reparent" fn(Transaction, Control, Control); }
}
functions! {
    Damage { set: "ASurfaceTransaction_setDamageRegion" fn(Transaction, Control, *const Rect, u32); }
}
functions! {
    Supports { ask: "AHardwareBuffer_isSupported" fn(*const BufferDesc) -> c_int; }
}
functions! {
    FrameTime { get: "AChoreographerFrameCallbackData_getFrameTimeNanos" fn(*const c_void) -> i64; }
}

pub(super) struct Api {
    pub core: Core,
    pub reparent: Option<Reparent>,
    pub damage: Option<Damage>,
    pub vsync: Option<Vsync>,
    pub timeline: Option<Timeline>,
    pub frame_time: Option<FrameTime>,
    pub refresh_rate: Option<RefreshRate>,
    pub secondary: Option<Secondary>,
    /// The display can go on reading a buffer that the GPU or the CPU writes.
    pub has_front: bool,
    pub has_cpu_front: bool,
}
impl Api {
    pub fn system() -> Option<&'static Self> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| if cfg!(target_os = "android") { Self::load() } else { None }).as_ref()
    }
    fn load() -> Option<Self> {
        // SAFETY: a library of the system, which every app has loaded.
        let library = unsafe { libloading::Library::new("libandroid.so") }.ok()?;
        // It stays: threads of the system may still be in a callback.
        let library: &'static libloading::Library = Box::leak(Box::new(library));
        let (timeline, frame_time) = (Timeline::load(library), FrameTime::load(library));
        let vsync = Vsync::load(library).filter(|_| timeline.is_some() || frame_time.is_some());
        let secondary = Secondary::load(library);
        let supports = Supports::load(library);
        let supported = |usage| {
            // SAFETY: a description of a small buffer.
            supports.is_some_and(|supports| unsafe { (supports.ask)(&BufferDesc::new(256, 256, usage)) != 0 })
        };
        Some(Self {
            core: Core::load(library)?,
            reparent: Reparent::load(library),
            damage: Damage::load(library),
            has_front: vsync.is_some() && supported(usage::BY_GPU),
            has_cpu_front: secondary.is_some() && supported(usage::BY_CPU),
            vsync,
            timeline,
            frame_time,
            refresh_rate: RefreshRate::load(library),
            secondary,
        })
    }
    /// Applies several changes to layers at once.
    pub fn change(&self, changes: impl FnOnce(&Core, Transaction)) {
        // SAFETY: a transaction of its own, that nobody else sees.
        unsafe {
            let transaction = (self.core.begin)();
            changes(&self.core, transaction);
            (self.core.apply)(transaction);
            (self.core.delete)(transaction);
        }
    }
}

/// Until this time of the monotonic clock.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn sleep_until(ns: i64) {
    use std::ffi::c_long;
    #[repr(C)]
    struct TimeSpec {
        seconds: c_long,
        nanoseconds: c_long,
    }
    unsafe extern "C" {
        fn clock_nanosleep(clock: c_int, flags: c_int, until: *const TimeSpec, left: *mut TimeSpec) -> c_int;
    }
    const CLOCK_MONOTONIC: c_int = 1;
    const TIMER_ABSTIME: c_int = 1;
    const EINTR: c_int = 4;
    let until = TimeSpec { seconds: (ns / 1_000_000_000) as c_long, nanoseconds: (ns % 1_000_000_000) as c_long };
    // SAFETY: the structure is that of 64-bit Linux, and outlives the call.
    while unsafe { clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &until, std::ptr::null_mut()) } == EINTR {}
}
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(super) fn sleep_until(ns: i64) {
    let left = ns - super::now();
    std::thread::sleep(std::time::Duration::from_nanos(left.max(0) as u64));
}

/// `struct sync_file_info` and `struct sync_fence_info` of the kernel.
#[repr(C)]
struct SyncFile {
    name: [u8; 32],
    status: i32,
    flags: u32,
    fence_count: u32,
    padding: u32,
    fences: u64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct SyncFence {
    object: [u8; 32],
    driver: [u8; 32],
    status: i32,
    flags: u32,
    at_ns: u64,
}
/// `_IOWR('>', 4, struct sync_file_info)`
const SYNC_IOC_FILE_INFO: u32 = 3 << 30 | (size_of::<SyncFile>() as u32) << 16 | (b'>' as u32) << 8 | 4;

/// Waits for a fence, but not for long, and closes it. When it was signalled, or 0.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn take_fence(fence: c_int) -> i64 {
    #[repr(C)]
    struct Poll {
        file: c_int,
        events: i16,
        happened: i16,
    }
    #[cfg(target_os = "android")]
    type Request = c_int;
    #[cfg(not(target_os = "android"))]
    type Request = std::ffi::c_ulong;
    unsafe extern "C" {
        fn poll(files: *mut Poll, count: std::ffi::c_ulong, milliseconds: c_int) -> c_int;
        fn ioctl(file: c_int, request: Request, ...) -> c_int;
    }
    const POLLIN: i16 = 1;
    // SAFETY: the caller gives the descriptor up. The structures are those of the kernel, and outlive the calls.
    unsafe {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let fence = OwnedFd::from_raw_fd(fence);
        let mut wanted = Poll { file: fence.as_raw_fd(), events: POLLIN, happened: 0 };
        poll(&mut wanted, 1, 50);
        let mut fences: [SyncFence; 4] = std::mem::zeroed();
        let mut file: SyncFile = std::mem::zeroed();
        file.fence_count = fences.len() as u32;
        file.fences = fences.as_mut_ptr() as u64;
        if ioctl(fence.as_raw_fd(), SYNC_IOC_FILE_INFO as Request, &mut file as *mut SyncFile) != 0 {
            return 0;
        }
        let count = fences.len().min(file.fence_count as usize);
        fences[..count].iter().map(|fence| fence.at_ns as i64).max().unwrap_or(0)
    }
}
/// For tests: the descriptor is the time in microseconds.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(super) fn take_fence(fence: c_int) -> i64 {
    i64::from(fence) * 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structures_of_the_system() {
        assert_eq!((size_of::<BufferDesc>(), std::mem::offset_of!(BufferDesc, stride)), (40, 24));
        assert_eq!((size_of::<SyncFile>(), size_of::<SyncFence>()), (56, 80));
        assert_eq!(SYNC_IOC_FILE_INFO, 0xC038_3E04);
        assert_eq!((usage::CPU_WRITE_OFTEN, usage::PROBE, usage::BY_GPU), (48, 48 | 256 | 2048, 1 << 32 | 0xB00));
    }
    #[test]
    fn sleeps_until_then() {
        let until = super::super::now() + 3_000_000;
        sleep_until(until);
        assert!(super::super::now() >= until - 20_000);
        sleep_until(super::super::now() - 1_000_000);
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_descriptor_that_is_no_fence() {
        use std::os::fd::IntoRawFd;
        assert_eq!(take_fence(std::fs::File::open("/dev/null").unwrap().into_raw_fd()), 0);
    }
}
