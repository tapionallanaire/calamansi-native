// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-present`: the layers above a window whose buffer the display reads all the time, and the clocks that tell
//! when it does not.

use super::android::{Api, Buffer, BufferDesc, Control, Looper, Rect, take_fence, usage};
use crate::Device;
use crate::device::{self, find_memory_type};
use crate::present::with_idle_queues;
use ash::{android, vk};
use cal3ds_common::host::{ThreadRole, set_thread_role};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::ffi::{CStr, c_int, c_void};
use std::ptr::{NonNull, null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::thread::JoinHandle;

const HIDE: i8 = 0;
const SHOW: i8 = 1;
const TRANSLUCENT: i8 = 1;
const OPAQUE: i8 = 2;
/// There is nothing to wait for before a buffer is read.
const NO_FENCE: c_int = -1;

/// An `ASurfaceControl`, which is taken off the window when it is dropped.
struct Layer {
    api: &'static Api,
    control: Control,
}
impl Layer {
    fn new(api: &'static Api, window: NonNull<c_void>, name: &CStr) -> Option<Self> {
        // SAFETY: a live window.
        let control = unsafe { (api.core.create_control)(window.as_ptr(), name.as_ptr()) };
        (!control.is_null()).then_some(Self { api, control })
    }
}
impl Drop for Layer {
    fn drop(&mut self) {
        if let Some(reparent) = self.api.reparent {
            // SAFETY: a live layer. Without a parent it is not shown.
            self.api.change(|_, transaction| unsafe { (reparent.set_parent)(transaction, self.control, null_mut()) });
        }
        // SAFETY: made here.
        unsafe { (self.api.core.release_control)(self.control) };
    }
}

/// An `AHardwareBuffer`.
struct HardwareBuffer {
    api: &'static Api,
    handle: Buffer,
}
impl HardwareBuffer {
    fn new(api: &'static Api, desc: &BufferDesc) -> Option<Self> {
        let mut handle = null_mut();
        // SAFETY: a valid description.
        let error = unsafe { (api.core.allocate)(desc, &mut handle) };
        (error == 0 && !handle.is_null()).then_some(Self { api, handle })
    }
    /// In bytes.
    fn pitch(&self) -> Option<usize> {
        let mut desc = BufferDesc::default();
        // SAFETY: a live buffer.
        unsafe { (self.api.secondary?.describe)(self.handle, &mut desc) };
        Some(if desc.stride > 0 { desc.stride } else { desc.width } as usize * 4)
    }
    /// Lets the CPU write, from the first byte on. `false` if the platform does not allow it.
    fn write(&self, write: impl FnOnce(*mut u8)) -> bool {
        let Some(api) = self.api.secondary else { return false };
        let mut pixels = null_mut();
        // SAFETY: a live buffer that was made for this.
        unsafe {
            let error = (api.lock)(self.handle, usage::CPU_WRITE_OFTEN, NO_FENCE, null(), &mut pixels);
            if error != 0 || pixels.is_null() {
                return false;
            }
            write(pixels.cast());
            (api.unlock)(self.handle, null_mut());
        }
        true
    }
}
impl Drop for HardwareBuffer {
    fn drop(&mut self) {
        // SAFETY: made here. The compositor has a reference of its own for as long as it reads.
        unsafe { (self.api.core.release)(self.handle) };
    }
}

/// The buffer as an image of the GPU.
pub(super) struct GpuFront {
    device: Arc<Device>,
    pub image: vk::Image,
    memory: vk::DeviceMemory,
    /// Signalled when the picture that is to be copied is finished.
    pub render_done: vk::Fence,
    /// Nothing was copied into it yet.
    pub is_new: bool,
}
impl GpuFront {
    fn new(device: &Arc<Device>, buffer: &HardwareBuffer, extent: vk::Extent2D) -> Result<Self, String> {
        let failed = |what: &'static str| move |error: vk::Result| format!("{what}: {error}");
        let name = c"vkGetAndroidHardwareBufferPropertiesANDROID";
        // SAFETY: a query. The function is only there if the extension is in use.
        if unsafe { device.instance.get_device_proc_addr(device.raw.handle(), name.as_ptr()) }.is_none() {
            return Err("VK_ANDROID_external_memory_android_hardware_buffer unavailable".into());
        }
        let api = android::external_memory_android_hardware_buffer::Device::new(&device.instance, &device.raw);
        let mut properties = vk::AndroidHardwareBufferPropertiesANDROID::default();
        // SAFETY: a live buffer.
        unsafe { api.get_android_hardware_buffer_properties(buffer.handle.cast(), &mut properties) }
            .map_err(failed("vkGetAndroidHardwareBufferProperties failed"))?;

        // From here on `drop` cleans up.
        let mut this = Self {
            device: device.clone(),
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            render_done: vk::Fence::null(),
            is_new: true,
        };
        let mut external = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::ANDROID_HARDWARE_BUFFER_ANDROID);
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::R8G8B8A8_UNORM)
            .extent(extent.into())
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::COLOR_ATTACHMENT)
            .push_next(&mut external);
        // Of the GPU's own memory if the buffer can be in it.
        let find = |wanted| {
            let none = vk::MemoryPropertyFlags::empty();
            find_memory_type(&device.memory, wanted, properties.memory_type_bits, none)
        };
        let kind = find(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            .or_else(|| find(vk::MemoryPropertyFlags::empty()))
            .ok_or("no kind of memory for the buffer")?;
        // SAFETY: the image is bound to the memory of the buffer it is made like, which it keeps alive.
        unsafe {
            this.image = device.raw.create_image(&info, None).map_err(failed("vkCreateImage failed"))?;
            let mut import = vk::ImportAndroidHardwareBufferInfoANDROID::default().buffer(buffer.handle.cast());
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(this.image);
            let info = vk::MemoryAllocateInfo::default()
                .allocation_size(properties.allocation_size)
                .memory_type_index(kind)
                .push_next(&mut import)
                .push_next(&mut dedicated);
            this.memory =
                device.raw.allocate_memory(&info, None).map_err(failed("vkAllocateMemory(ImportAHB) failed"))?;
            device.raw.bind_image_memory(this.image, this.memory, 0).map_err(failed("vkBindImageMemory failed"))?;
            this.render_done = device.raw.create_fence(&Default::default(), None).map_err(failed("no fence"))?;
        }
        Ok(this)
    }
}
impl Drop for GpuFront {
    fn drop(&mut self) {
        // SAFETY: nothing uses them any more. What was not made is null, which is ignored.
        with_idle_queues(&self.device, || unsafe {
            self.device.raw.destroy_fence(self.render_done, None);
            self.device.raw.destroy_image(self.image, None);
            self.device.raw.free_memory(self.memory, None);
        });
    }
}

/// Memory of the host that the GPU copies a picture into. It is cached, so that the CPU reads it fast.
pub(super) struct Staging {
    device: Arc<Device>,
    buffer: device::Buffer,
}
impl Staging {
    fn new(device: &Arc<Device>, size: u64) -> Result<Self, String> {
        let info = vk::BufferCreateInfo::default().size(size).usage(vk::BufferUsageFlags::TRANSFER_DST);
        let buffer = device.create_buffer(&info, true);
        let buffer = buffer.map_err(|error| format!("staging buffer allocation failed: {error}"))?;
        Ok(Self { device: device.clone(), buffer })
    }
    pub fn handle(&self) -> vk::Buffer {
        self.buffer.handle
    }
    fn pixels(&self) -> &[u8] {
        self.buffer.memory.as_ref().and_then(|memory| memory.mapped_slice()).unwrap_or_default()
    }
}
impl Drop for Staging {
    fn drop(&mut self) {
        let buffer = std::mem::take(&mut self.buffer);
        with_idle_queues(&self.device, || self.device.destroy_buffer(buffer));
    }
}

/// Times from the threads of the compositor, which may still come when the layer is gone.
struct Mailbox {
    /// The most recent ones. `None` once nobody asks any more.
    times: Mutex<Option<VecDeque<i64>>>,
}
impl Mailbox {
    const ROOM: usize = 8;
    fn put(&self, at_ns: i64) {
        if let Some(times) = &mut *self.times.lock() {
            if times.len() == Self::ROOM {
                times.pop_front();
            }
            times.push_back(at_ns);
        }
    }
}
/// What a probe takes along.
struct ProbeContext {
    api: &'static Api,
    mailbox: Arc<Mailbox>,
    layer: Control,
}
/// The compositor is done with a transaction: when did the display stop reading the buffer that was there before?
unsafe extern "C" fn on_probe_complete(context: *mut c_void, stats: *mut c_void) {
    // SAFETY: from `send_probe`, and called once.
    let ProbeContext { api, mailbox, layer } = *unsafe { Box::from_raw(context.cast::<ProbeContext>()) };
    let Some(secondary) = api.secondary else { return };
    let fence = {
        // The layer lives while the mailbox is open and locked.
        let times = mailbox.times.lock();
        if times.is_none() {
            return;
        }
        // SAFETY: the statistics are valid during this call.
        unsafe { (secondary.previous_release_fence)(stats, layer) }
    };
    if fence >= 0 {
        let at = take_fence(fence);
        if at > 0 {
            mailbox.put(at);
        }
    }
}

/// The buffer for the CPU, and a layer of 4x4 clear pixels that tells the time of the display.
pub(super) struct CpuFront {
    pub staging: Staging,
    /// Bytes from row to row of the front buffer.
    pitch: usize,
    mailbox: Arc<Mailbox>,
    probe: Layer,
    /// They take turns, so that each is released.
    probe_buffers: [HardwareBuffer; 2],
    probe_turn: usize,
}
impl CpuFront {
    fn new(
        device: &Arc<Device>,
        api: &'static Api,
        window: NonNull<c_void>,
        extent: vk::Extent2D,
        buffer: &HardwareBuffer,
    ) -> Result<Self, String> {
        let no_probe = "CRTC clock probe setup failed";
        let clear_buffer = || {
            let desc = BufferDesc::new(4, 4, usage::PROBE);
            let buffer = HardwareBuffer::new(api, &desc)?;
            let size = buffer.pitch()? * desc.height as usize;
            // SAFETY: that many bytes are its.
            buffer.write(|pixels| unsafe { pixels.write_bytes(0, size) }).then_some(buffer)
        };
        Ok(Self {
            staging: Staging::new(device, u64::from(extent.width) * u64::from(extent.height) * 4)?,
            pitch: buffer.pitch().ok_or(no_probe)?,
            mailbox: Arc::new(Mailbox { times: Mutex::new(Some(VecDeque::new())) }),
            probe: Layer::new(api, window, c"CalamansiSecondaryClockProbe").ok_or(no_probe)?,
            probe_buffers: [clear_buffer().ok_or(no_probe)?, clear_buffer().ok_or(no_probe)?],
            probe_turn: 0,
        })
    }
    pub fn take_fences(&self) -> VecDeque<i64> {
        self.mailbox.times.lock().as_mut().map(std::mem::take).unwrap_or_default()
    }
}

pub(super) enum Kind {
    Gpu(GpuFront),
    Cpu(CpuFront),
}

/// The layers of one window at one size. The fields go in this order.
pub(super) struct Layers {
    api: &'static Api,
    pub kind: Kind,
    layer: Layer,
    buffer: HardwareBuffer,
    window: NonNull<c_void>,
    pub extent: vk::Extent2D,
    pre_rotation: u32,
    visible: bool,
}
// SAFETY: layers and buffers may be used from any thread, by one at a time.
unsafe impl Send for Layers {}

/// How a buffer has to be turned to be upright, for one whose contents were turned by so many quarters
/// (`ANATIVEWINDOW_TRANSFORM_ROTATE_*`).
pub(super) fn transform(pre_rotation: u32) -> i32 {
    match pre_rotation {
        1 => 7,
        2 => 3,
        3 => 4,
        _ => 0,
    }
}

impl Layers {
    pub fn new(
        device: &Arc<Device>,
        api: &'static Api,
        main: bool,
        window: NonNull<c_void>,
        extent: vk::Extent2D,
        pre_rotation: u32,
    ) -> Result<Self, String> {
        let vk::Extent2D { width, height } = extent;
        let desc = BufferDesc::new(width, height, if main { usage::BY_GPU } else { usage::BY_CPU });
        let buffer = HardwareBuffer::new(api, &desc).ok_or("AHardwareBuffer_allocate failed")?;
        let kind = match main {
            true => Kind::Gpu(GpuFront::new(device, &buffer, extent)?),
            false => Kind::Cpu(CpuFront::new(device, api, window, extent, &buffer)?),
        };
        let name = if main { c"CalamansiFrontBuffer" } else { c"CalamansiSecondaryFrontBuffer" };
        let layer = Layer::new(api, window, name).ok_or("ASurfaceControl_createFromWindow failed")?;

        let place = |width: u32, height: u32| Rect { right: width as i32, bottom: height as i32, ..Default::default() };
        // SAFETY: a live window.
        let of_window = unsafe {
            let window = window.as_ptr();
            let (width, height) = ((api.core.window_width)(window), (api.core.window_height)(window));
            [width, height]
        };
        let source = place(width, height);
        let target = Rect {
            right: if of_window[0] > 0 { of_window[0] } else { source.right },
            bottom: if of_window[1] > 0 { of_window[1] } else { source.bottom },
            ..Default::default()
        };
        let transform = transform(pre_rotation);
        // SAFETY: live layers and buffers.
        api.change(|core, to| unsafe {
            (core.set_visibility)(to, layer.control, SHOW);
            (core.set_z)(to, layer.control, 1);
            (core.set_transparency)(to, layer.control, OPAQUE);
            (core.set_geometry)(to, layer.control, &source, &target, transform);
            (core.set_buffer)(to, layer.control, buffer.handle, NO_FENCE);
            if let Kind::Cpu(CpuFront { probe, probe_buffers, .. }) = &kind {
                let small = place(4, 4);
                (core.set_visibility)(to, probe.control, SHOW);
                (core.set_z)(to, probe.control, 2);
                (core.set_transparency)(to, probe.control, TRANSLUCENT);
                (core.set_geometry)(to, probe.control, &small, &small, 0);
                (core.set_buffer)(to, probe.control, probe_buffers[0].handle, NO_FENCE);
            }
        });
        log::info!(
            target: "Render.Vulkan",
            "{} front-buffer scanout active ({width}x{height}, window {}x{}, turned by {} degrees, transform {transform})",
            if main { "Direct" } else { "Secondary direct" }, of_window[0], of_window[1], pre_rotation * 90
        );
        Ok(Self { api, kind, layer, buffer, window, extent, pre_rotation, visible: true })
    }
    pub fn fits(&self, window: NonNull<c_void>, extent: vk::Extent2D, pre_rotation: u32) -> bool {
        self.window == window && self.extent == extent && self.pre_rotation == pre_rotation
    }
    pub fn hide(&mut self) {
        if std::mem::take(&mut self.visible) {
            // SAFETY: live layers.
            self.api.change(|core, to| unsafe {
                (core.set_visibility)(to, self.layer.control, HIDE);
                if let Kind::Cpu(front) = &self.kind {
                    (core.set_visibility)(to, front.probe.control, HIDE);
                }
            });
        }
    }
    pub fn show(&mut self) {
        if !std::mem::replace(&mut self.visible, true) {
            // SAFETY: live layers and buffers.
            self.api.change(|core, to| unsafe {
                (core.set_visibility)(to, self.layer.control, SHOW);
                (core.set_buffer)(to, self.layer.control, self.buffer.handle, NO_FENCE);
                if let Kind::Cpu(front) = &self.kind {
                    (core.set_visibility)(to, front.probe.control, SHOW);
                    let buffer = &front.probe_buffers[front.probe_turn];
                    (core.set_buffer)(to, front.probe.control, buffer.handle, NO_FENCE);
                }
            });
        }
    }
    /// Gives the display the same buffer again, as changed all over: one that is sent its pictures by command (as with
    /// Qualcomm's SDM) goes on reading at 60 Hz then and does not go idle.
    pub fn keep_scanning(&self) {
        let all = Rect { right: self.extent.width as i32, bottom: self.extent.height as i32, ..Default::default() };
        // SAFETY: a live layer and buffer.
        self.api.change(|core, to| unsafe {
            (core.set_buffer)(to, self.layer.control, self.buffer.handle, NO_FENCE);
            if let Some(damage) = self.api.damage {
                (damage.set)(to, self.layer.control, &all, 1);
            }
        });
    }
    /// From the memory of the host to the display. `false` if the platform does not let us.
    pub fn write_by_cpu(&self) -> bool {
        let Kind::Cpu(front) = &self.kind else { return false };
        let row = self.extent.width as usize * 4;
        let rows = front.staging.pixels().chunks_exact(row).take(self.extent.height as usize);
        self.buffer.write(|to| {
            for (y, pixels) in rows.enumerate() {
                // SAFETY: the buffer has this many rows of at least that length.
                unsafe { to.add(y * front.pitch).copy_from_nonoverlapping(pixels.as_ptr(), row) };
            }
        })
    }
    /// Changes the small layer, for the compositor to say when the display was done with what it had before.
    pub fn send_probe(&mut self) {
        let (Kind::Cpu(front), Some(secondary)) = (&mut self.kind, self.api.secondary) else { return };
        front.probe_turn ^= 1;
        let buffer = &front.probe_buffers[front.probe_turn];
        let layer = front.probe.control;
        let context = Box::new(ProbeContext { api: self.api, mailbox: front.mailbox.clone(), layer });
        // SAFETY: a live layer and buffer. The callback takes the context.
        self.api.change(|core, to| unsafe {
            (core.set_buffer)(to, layer, buffer.handle, NO_FENCE);
            (secondary.set_on_complete)(to, Box::into_raw(context).cast(), on_probe_complete);
        });
    }
}
impl Drop for Layers {
    fn drop(&mut self) {
        // First, so that no late callback asks about a layer that is being taken away.
        if let Kind::Cpu(front) = &self.kind {
            *front.mailbox.times.lock() = None;
        }
        self.hide();
    }
}

/// The clock of the main display.
struct VsyncClock {
    api: &'static Api,
    /// When the display begins to read, and how often it does. 0 until it is known.
    at_ns: AtomicI64,
    period_ns: AtomicI64,
    stop: AtomicBool,
    /// While the thread waits on it.
    looper: Mutex<Option<LooperPointer>>,
}
struct LooperPointer(Looper);
// SAFETY: a looper may be woken from any thread.
unsafe impl Send for LooperPointer {}

unsafe extern "C" fn on_refresh_rate(period_ns: i64, clock: *mut c_void) {
    // SAFETY: the clock of the thread this runs on.
    let clock = unsafe { &*clock.cast::<VsyncClock>() };
    if period_ns > 1_000_000 && period_ns < 100_000_000 {
        clock.period_ns.store(period_ns, Ordering::Relaxed);
    }
}
unsafe extern "C" fn on_vsync(frame: *const c_void, context: *mut c_void) {
    // SAFETY: as above.
    let clock = unsafe { &*context.cast::<VsyncClock>() };
    let (false, Some(vsync)) = (clock.stop.load(Ordering::Acquire), clock.api.vsync) else { return };
    // SAFETY: the data of the frame is valid during this call, and this is the thread of the choreographer.
    unsafe {
        let mut at =
            clock.api.timeline.map_or(0, |timeline| (timeline.presentation)(frame, (timeline.preferred)(frame)));
        if at == 0 {
            at = clock.api.frame_time.map_or(0, |time| (time.get)(frame));
        }
        if at > 0 {
            clock.at_ns.store(at, Ordering::Release);
        }
        let choreographer = (vsync.choreographer)();
        if !choreographer.is_null() {
            (vsync.post)(choreographer, on_vsync, context);
        }
    }
}

/// Listens to the choreographer, which needs a thread that does nothing else.
pub(super) struct VsyncThread {
    clock: Arc<VsyncClock>,
    thread: Option<JoinHandle<()>>,
}
impl VsyncThread {
    pub fn start(api: &'static Api) -> Option<Self> {
        let vsync = api.vsync?;
        let clock = Arc::new(VsyncClock {
            api,
            at_ns: AtomicI64::new(0),
            period_ns: AtomicI64::new(0),
            stop: AtomicBool::new(false),
            looper: Mutex::new(None),
        });
        let shared = clock.clone();
        let listen = move || {
            set_thread_role("FrontBufferVsync", ThreadRole::Present);
            let context = Arc::as_ptr(&shared).cast_mut().cast::<c_void>();
            // `ALOOPER_PREPARE_ALLOW_NON_CALLBACKS`
            const ANY: c_int = 1;
            // SAFETY: all on this thread, whose callbacks only run while it polls, when the clock is alive.
            unsafe {
                *shared.looper.lock() = Some(LooperPointer((vsync.prepare_looper)(ANY)));
                let choreographer = (vsync.choreographer)();
                let rates = api.refresh_rate.filter(|_| !choreographer.is_null());
                if let Some(rates) = rates {
                    (rates.register)(choreographer, on_refresh_rate, context);
                }
                if !choreographer.is_null() {
                    (vsync.post)(choreographer, on_vsync, context);
                }
                while !shared.stop.load(Ordering::Acquire) {
                    (vsync.poll)(100, null_mut(), null_mut(), null_mut());
                }
                // It goes with the thread, so nobody may wake it from here on.
                *shared.looper.lock() = None;
                if let Some(rates) = rates {
                    (rates.unregister)(choreographer, on_refresh_rate, context);
                }
            }
        };
        let thread = std::thread::Builder::new().name("FrontBufferVsync".into()).spawn(listen);
        let thread =
            thread.inspect_err(|error| log::error!(target: "Render.Vulkan", "No VSync thread: {error}")).ok()?;
        Some(Self { clock, thread: Some(thread) })
    }
    /// 0 if it is not known yet.
    pub fn at(&self) -> i64 {
        self.clock.at_ns.load(Ordering::Acquire)
    }
    pub fn period(&self) -> Option<i64> {
        Some(self.clock.period_ns.load(Ordering::Relaxed)).filter(|&period| period > 0)
    }
}
impl Drop for VsyncThread {
    fn drop(&mut self) {
        self.clock.stop.store(true, Ordering::Release);
        if let (Some(looper), Some(vsync)) = (&*self.clock.looper.lock(), self.clock.api.vsync) {
            // SAFETY: the thread keeps it while it is in the lock.
            unsafe { (vsync.wake)(looper.0) };
        }
        let _ = self.thread.take().map(JoinHandle::join);
    }
}
