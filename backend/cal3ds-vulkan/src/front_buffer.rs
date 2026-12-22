// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-present`: Swapchain, present window and thread, Android front buffer.
//!
//! Shows frames through an Android `ASurfaceControl` front buffer, ahead of the compositor's queue.
//!
//! The display reads one buffer over and over, and a frame is copied into it while it does not read. `FrontBufferPacing`
//! says when that is, and when to give up; the frame then goes through the swapchain. The GPU makes the copy for the main
//! display. For a second one it is the CPU, so that the wait for that display's own refresh does not hold up the only queue
//! that many GPUs have.
//!
//! The thread that presents owns it.

mod android;
mod layers;

use crate::Device;
use crate::present::{
    COLOUR, COLOUR_LAYER, Picture, Stamp, copy_image, drawn_barrier, filter, has_own_queue, note_present_queued, record,
};
use crate::scheduler::fatal;
use android::{Api, sleep_until};
use ash::vk;
use cal3ds_api::Settings;
use cal3ds_common::hitch_tracker::note_present_shown;
use cal3ds_common::logging::trace_markers::trace;
use cal3ds_video::frame_output::{FramePacer, monotonic_ns};
use cal3ds_video::policies::{Display, FrontBufferPacing, IdleWindow, SecondaryClock};
use layers::{Kind, Layers, VsyncThread};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Active and highest refresh rate, as the bits of an `f32`.
struct Rates([AtomicU32; 2]);
impl Rates {
    const fn new() -> Self {
        Self([AtomicU32::new(0), AtomicU32::new(0)])
    }
    fn get(&self) -> [f64; 2] {
        [0, 1].map(|at| f64::from(f32::from_bits(self.0[at].load(Relaxed))))
    }
    /// A second display that is gone has no rates. The main one is always there, and keeps what it had.
    fn set(&self, rates: [f32; 2], forgets: bool) {
        for (kept, rate) in self.0.iter().zip(rates) {
            if rate > 0.0 {
                kept.store(rate.to_bits(), Relaxed);
            } else if forgets {
                kept.store(0, Relaxed);
            }
        }
    }
}
static MAIN: Rates = Rates::new();
static SECONDARY: Rates = Rates::new();

/// Active and highest refresh rate of a display, from the Android activity. Any thread.
pub fn set_display_rates(active: f32, highest: f32, secondary: bool) {
    let rates = if secondary { &SECONDARY } else { &MAIN };
    rates.set([active, highest], secondary);
}

/// A period in nanoseconds, or 0.
fn period_of(hz: f64) -> i64 {
    if hz > 0.0 { (1e9 / hz + 0.5) as i64 } else { 0 }
}

/// A frame to show.
pub(crate) struct Input<'a> {
    /// `ANativeWindow`.
    pub window: NonNull<c_void>,
    pub picture: &'a Picture,
    pub stamp: &'a Stamp,
    /// Size of the images of the swapchain.
    pub destination: vk::Extent2D,
    pub pre_rotation: u32,
}

pub struct FrontBuffer {
    device: Arc<Device>,
    api: &'static Api,
    main: bool,
    pacing: FrontBufferPacing,
    /// Of the main display.
    vsync: Option<VsyncThread>,
    layers: Option<Layers>,
    /// The platform cannot do it after all.
    failed: bool,
    logged_clock: bool,
}
impl FrontBuffer {
    /// `None` where the platform or the display cannot. The window then draws into the images of the swapchain at once,
    /// without a copy: at 120 Hz, on a panel of no more than 60 Hz, or with a driver that lacks something.
    pub fn new(device: &Arc<Device>, settings: &Settings, main: bool) -> Option<Self> {
        if !settings.direct_front_buffer() {
            return None;
        }
        let this = Self::with(device, Api::system()?, main);
        this.idle_window(settings, None, (0, 0)).is_some().then_some(this)
    }
    fn with(device: &Arc<Device>, api: &'static Api, main: bool) -> Self {
        Self {
            device: device.clone(),
            api,
            main,
            pacing: FrontBufferPacing::default(),
            vsync: None,
            layers: None,
            failed: false,
            logged_clock: false,
        }
    }
    fn rates(&self) -> [f64; 2] {
        if self.main { MAIN.get() } else { SECONDARY.get() }
    }
    /// `measured`: the period of the display, where its clock is known. The activity's word stands in for it.
    fn idle_window(&self, settings: &Settings, measured: Option<i64>, source: (u32, u32)) -> Option<IdleWindow> {
        let [active, highest] = self.rates();
        self.pacing.idle_window(&Display {
            enabled: settings.direct_front_buffer(),
            is_main_window: self.main,
            is_low_refresh_rate: false,
            vsync: settings.use_vsync,
            frame_limit_percent: settings.frame_limit,
            period_ns: measured.unwrap_or_else(|| period_of(active)),
            refresh_hz: measured.map_or(active, |period| 1e9 / period as f64),
            max_refresh_hz: highest,
            platform_supported: !self.failed && if self.main { self.api.has_front } else { self.api.has_cpu_front },
            source,
        })
    }

    /// `false` if this frame must go through the swapchain, which shows again then. Otherwise the picture is done with.
    pub(crate) fn present(&mut self, input: &Input, settings: &Settings, pacer: &FramePacer) -> bool {
        self.take_fences();
        let measured = if self.main {
            self.vsync.as_ref().and_then(|vsync| vsync.period())
        } else {
            Some(self.pacing.secondary_clock()).filter(|clock| clock.locked).map(|clock| clock.period_ns)
        };
        let source = input.picture.extent;
        let window = self.idle_window(settings, measured, (source.width, source.height));
        // The CPU cannot scale.
        let extent = if self.main { input.destination } else { source };
        let Some(window) = window.filter(|_| extent.width != 0 && extent.height != 0) else {
            self.hide();
            return false;
        };
        if !self.prepare(input, extent) {
            return false;
        }
        let _trace = trace("Vulkan::FrontBufferPresent");
        if self.main {
            let period = measured.unwrap_or_else(|| period_of(self.rates()[0]));
            self.show_by_gpu(input, settings, &window, period, pacer);
        } else {
            self.show_by_cpu(input, &window);
        }
        true
    }
    /// The layers for this window and size, visible.
    fn prepare(&mut self, input: &Input, extent: vk::Extent2D) -> bool {
        if let Some(layers) = &mut self.layers
            && layers.fits(input.window, extent, input.pre_rotation)
        {
            layers.show();
            return true;
        }
        self.surface_lost();
        let made = Layers::new(&self.device, self.api, self.main, input.window, extent, input.pre_rotation);
        match made {
            Ok(layers) => self.layers = Some(layers),
            Err(error) => {
                let which = if self.main { "Direct" } else { "Secondary direct" };
                log::warn!(target: "Render.Vulkan", "{which} front-buffer disabled: {error}");
                self.failed = true;
                return false;
            }
        }
        if self.main && self.vsync.is_none() {
            self.vsync = VsyncThread::start(self.api);
        }
        true
    }

    /// Lets the swapchain below be seen. The buffers stay.
    pub fn hide(&mut self) {
        if let Some(layers) = &mut self.layers {
            layers.hide();
        }
    }
    /// The window goes away.
    pub(crate) fn surface_lost(&mut self) {
        self.layers = None;
        self.reset_policy();
    }
    /// Tries again, after a change of the display.
    pub(crate) fn reset_policy(&mut self) {
        self.pacing = FrontBufferPacing::default();
        self.logged_clock = false;
    }

    /// The GPU copies.
    fn show_by_gpu(
        &mut self,
        input: &Input,
        settings: &Settings,
        window: &IdleWindow,
        period_ns: i64,
        pacer: &FramePacer,
    ) {
        let Self { device, pacing, vsync, layers: Some(layers), .. } = self else { return };
        let Kind::Gpu(front) = &mut layers.kind else { return };
        let Input { picture, stamp, .. } = *input;
        if stamp.present_id != 0 {
            note_present_queued(stamp);
        }

        // First until the frame is finished, so that the look at the clock is about when it really was, and the front buffer
        // is never touched while it is drawn.
        let raw = &device.raw;
        let (wait, stages) = ([picture.render_ready], [vk::PipelineStageFlags::TRANSFER]);
        let drawn = vk::SubmitInfo::default().wait_semaphores(&wait).wait_dst_stage_mask(&stages);
        // SAFETY: the fence is ours and was waited for, and nothing else waits for the semaphore.
        unsafe {
            let reset = raw.reset_fences(&[front.render_done]);
            submit(device, false, &drawn, reset, front.render_done);
        }

        // Then until the display does not read.
        let vsync_ns = vsync.as_ref().map_or(0, |vsync| vsync.at());
        let before = now();
        let schedule = pacing.schedule(before, vsync_ns, period_ns, window, 0);
        let slept = sleep_from(before, schedule.sleep_until_ns);

        let of_front = vk::ImageMemoryBarrier::default().image(front.image).subresource_range(COLOUR);
        let ours = |barrier: vk::ImageMemoryBarrier<'static>| {
            barrier.src_queue_family_index(vk::QUEUE_FAMILY_IGNORED).dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        };
        let is_first = std::mem::take(&mut front.is_new);
        let before_copy = ours(of_front)
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .old_layout(if is_first { vk::ImageLayout::UNDEFINED } else { vk::ImageLayout::GENERAL })
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        // To the display, which is not one of our queues.
        let after_copy = of_front
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(device.graphics.0)
            .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT);
        let same_size = picture.extent == layers.extent;
        let (drawing, transfer) = (vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT, vk::PipelineStageFlags::TRANSFER);
        // SAFETY: the copy before is done. The images are in these layouts.
        unsafe {
            record(device, picture.commands, || {
                let barriers = [before_copy, drawn_barrier(picture)];
                let by_region = vk::DependencyFlags::BY_REGION;
                raw.cmd_pipeline_barrier(picture.commands, drawing, transfer, by_region, &[], &[], &barriers);
                let filter = (!same_size).then(|| filter(settings));
                copy_image(raw, picture.commands, picture, (front.image, layers.extent), filter);
                let end = vk::PipelineStageFlags::BOTTOM_OF_PIPE;
                raw.cmd_pipeline_barrier(picture.commands, transfer, end, Default::default(), &[], &[], &[after_copy]);
            });
            let commands = [picture.commands];
            let copy = vk::SubmitInfo::default().command_buffers(&commands);
            submit(device, has_own_queue(device), &copy, Ok(()), picture.present_done);
        }
        let done = now();
        layers.keep_scanning();

        let feedback = pacing.note_copied(done, schedule.target_vsync_ns, slept);
        if schedule.target_vsync_ns > 0 && stamp.present_id != 0 {
            let shown = schedule.target_vsync_ns;
            pacer.note_displayed(stamp.present_id, shown as u64, Some(feedback.pacer_margin_ns));
            note_present_shown(stamp.present_id, shown, Duration::from_nanos(feedback.margin_ns as u64));
        }
        if feedback.fall_back {
            log::warn!(
                target: "Render.Vulkan",
                "Direct front-buffer scanout disengaged after {} consecutive VSync wraps; falling back to timed-FIFO \
                 swapchain",
                FrontBufferPacing::MAX_WRAPS
            );
            layers.hide();
        }
    }

    /// The GPU copies into memory of the host, and the CPU from there into the buffer that the display reads, so that the
    /// wait for the display holds up no queue. Once the picture is submitted the frame counts as shown: what goes wrong then
    /// takes effect with the next one.
    fn show_by_cpu(&mut self, input: &Input, window: &IdleWindow) {
        let picture = input.picture;
        {
            let Some(Layers { kind: Kind::Cpu(front), extent, .. }) = &self.layers else { return };
            let device = &*self.device;
            let staging = front.staging.handle();
            let region = vk::BufferImageCopy::default().image_subresource(COLOUR_LAYER).image_extent((*extent).into());
            let to_host = vk::BufferMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::HOST_READ)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .buffer(staging)
                .size(vk::WHOLE_SIZE);
            let (drawing, transfer) =
                (vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT, vk::PipelineStageFlags::TRANSFER);
            let (wait, stages, commands) = ([picture.render_ready], [transfer], [picture.commands]);
            // SAFETY: the copy before is done, and the buffer has room for every pixel.
            unsafe {
                record(device, picture.commands, || {
                    let (raw, commands) = (&device.raw, picture.commands);
                    let (by_region, none) = (vk::DependencyFlags::BY_REGION, vk::DependencyFlags::empty());
                    raw.cmd_pipeline_barrier(
                        commands,
                        drawing,
                        transfer,
                        by_region,
                        &[],
                        &[],
                        &[drawn_barrier(picture)],
                    );
                    let from = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
                    raw.cmd_copy_image_to_buffer(commands, picture.image, from, staging, &[region]);
                    let host = vk::PipelineStageFlags::HOST;
                    raw.cmd_pipeline_barrier(commands, transfer, host, none, &[], &[to_host], &[]);
                });
                let copy = vk::SubmitInfo::default()
                    .wait_semaphores(&wait)
                    .wait_dst_stage_mask(&stages)
                    .command_buffers(&commands);
                submit(device, false, &copy, Ok(()), picture.present_done);
            }
        }

        self.take_fences();
        let Some(layers) = &mut self.layers else { return };
        let clock = self.pacing.secondary_clock();
        let mut target_ns = 0;
        let mut slept = 0;
        if clock.locked {
            let before = now();
            let SecondaryClock { anchor_ns, period_ns, .. } = clock;
            let schedule = self.pacing.schedule(before, anchor_ns, period_ns, window, window.porch_ns);
            slept = sleep_from(before, schedule.sleep_until_ns);
            target_ns = schedule.target_vsync_ns;
        }
        if !layers.write_by_cpu() {
            log::warn!(
                target: "Render.Vulkan",
                "Secondary direct front-buffer disengaged: AHardwareBuffer_lock failed; falling back to swapchain FIFO"
            );
            self.failed = true;
            layers.hide();
            return;
        }
        let done = now();
        layers.keep_scanning();

        if clock.locked && self.pacing.note_copied(done, target_ns, slept).fall_back {
            log::warn!(
                target: "Render.Vulkan",
                "Secondary direct front-buffer disengaged after {} consecutive VSync wraps; falling back to swapchain FIFO",
                FrontBufferPacing::MAX_WRAPS
            );
            layers.hide();
            return;
        }
        let probe = self.pacing.step_secondary();
        if probe.timed_out {
            log::warn!(
                target: "Render.Vulkan",
                "Secondary direct front-buffer disengaged: hardware CRTC release-fence clock did not lock within {} frames; \
                 falling back to swapchain FIFO",
                FrontBufferPacing::CLOCK_TIMEOUT_FRAMES
            );
            layers.hide();
        } else if probe.send {
            layers.send_probe();
        }
    }
    /// What the second display reported since the last time.
    fn take_fences(&mut self) {
        let Some(Layers { kind: Kind::Cpu(front), .. }) = &self.layers else { return };
        let nominal = period_of(self.rates()[0]);
        for fence_ns in front.take_fences() {
            let clock = self.pacing.note_release_fence(fence_ns, nominal);
            if clock.locked && !std::mem::replace(&mut self.logged_clock, true) {
                let period = clock.period_ns as f64;
                log::info!(
                    target: "Render.Vulkan",
                    "Secondary direct front-buffer CRTC clock locked (period {:.3} ms / {:.2} Hz)",
                    period / 1e6, 1e9 / period
                );
            }
        }
    }
}

fn now() -> i64 {
    monotonic_ns(Instant::now())
}
/// Gives how long that was meant to be.
fn sleep_from(before: i64, until: i64) -> i64 {
    if until > before {
        sleep_until(until);
    }
    (until - before).max(0)
}
/// Submits and waits. `ready`: whether the fence could be reset.
///
/// # Safety
/// As for `vkQueueSubmit`; the lock of the queue is taken here.
unsafe fn submit(
    device: &Device,
    present_queue: bool,
    info: &vk::SubmitInfo<'_>,
    ready: Result<(), vk::Result>,
    fence: vk::Fence,
) {
    let (lock, queue) = match present_queue {
        true => (&device.present_lock, device.present.1),
        false => (&device.queue_lock, device.graphics.1),
    };
    // SAFETY: promised by the caller.
    let done = ready.and_then(|()| unsafe {
        {
            let _queue = lock.lock();
            device.raw.queue_submit(queue, std::slice::from_ref(info), fence)?;
        }
        device.raw.wait_for_fences(&[fence], true, u64::MAX)
    });
    if let Err(error) = done {
        fatal("A frame cannot be shown in the front buffer", error);
    }
}

// The platform that they make up tells the time by descriptors that are none.
#[cfg(all(test, not(any(target_os = "linux", target_os = "android"))))]
mod tests;
