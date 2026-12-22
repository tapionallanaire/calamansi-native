// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-present`: puts finished pictures on the display, on a thread of its own if the settings allow one.

use super::picture::{Passes, frame_image};
use super::pipe::{IMAGES_AHEAD, Job, Picture, Pipe, Queued, Shape, Stamp};
use super::surface::{Acquired, Scale, Shown, Swapchain, Trouble, has_own_queue, new_semaphore, with_idle_queues};
use crate::Device;
use crate::front_buffer::{self, FrontBuffer};
use crate::scheduler::{GpuSpanMeter, Ticks, fatal};
use ash::vk;
use cal3ds_api::Settings;
use cal3ds_common::hitch_tracker;
use cal3ds_common::host::{ThreadRole, set_thread_role};
use cal3ds_common::logging::checked::{Role, set_role};
use cal3ds_common::logging::trace_markers::trace;
use cal3ds_video::frame_output::monotonic_ns;
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What the owner of a window and its presenter both use.
pub(super) struct Shared {
    pub device: Arc<Device>,
    pub ticks: Arc<Ticks>,
    pub pipe: Pipe,
    pub settings: Mutex<Arc<Settings>>,
    /// Of the window, as the host said.
    pub size: Mutex<Option<vk::Extent2D>>,
    pub scale: Scale,
    pub shown: Mutex<Shown>,
    /// Copies into images of the swapchain.
    pub copies: GpuSpanMeter,
}

/// Frames are drawn into the images of the swapchain.
struct Direct {
    passes: Passes,
    pictures: Vec<Picture>,
    /// Signalled when the display is done with an image, and the submission that waits for each. One more than images: the
    /// one whose turn it is was then waited for long ago.
    semaphores: Vec<(vk::Semaphore, u64)>,
    next: usize,
}
/// Frames are drawn into images of our own and copied.
struct Copier {
    /// Or the copy must be of the same size.
    can_blit: bool,
    front: Option<FrontBuffer>,
}
#[expect(clippy::large_enum_variant, reason = "there is one for each window")]
enum Kind {
    Direct(Direct),
    Copy(Copier),
}

pub(super) struct Presenter {
    shared: Arc<Shared>,
    kind: Kind,
    swapchain: Swapchain,
    /// Why it has to be made anew before it is used again.
    trouble: Option<Trouble>,
    /// Without one it cannot wait for another window, which the same thread would have to bring.
    pub own_thread: bool,
}

/// How long the display is asked for an image until something else is looked at.
const LOOK_UP: Duration = Duration::from_millis(100);

impl Presenter {
    /// `passes`: draws go straight into the images of the swapchain. A window that cannot be drawn into yet gets its images
    /// later.
    pub fn new(shared: Arc<Shared>, swapchain: Swapchain, passes: Option<Passes>, front: Option<FrontBuffer>) -> Self {
        let kind = match passes {
            Some(passes) => Kind::Direct(Direct { passes, pictures: Vec::new(), semaphores: Vec::new(), next: 0 }),
            None => {
                let Device { instance, physical, .. } = &*shared.device;
                // SAFETY: a query.
                let can = unsafe { instance.get_physical_device_format_properties(*physical, swapchain.format()) };
                let can_blit = can.optimal_tiling_features.contains(vk::FormatFeatureFlags::BLIT_DST);
                Kind::Copy(Copier { can_blit, front })
            }
        };
        let mut presenter = Self { shared, kind, swapchain, trouble: None, own_thread: false };
        if let Err(trouble) = presenter.create() {
            presenter.trouble = Some(trouble);
            presenter.shared.pipe.state().lost = true;
        }
        presenter
    }

    /// Until the window goes away. Gives itself back, for the owner to drop.
    pub fn run(mut self) -> Self {
        /// Whoever waits for a picture would wait for ever.
        struct AbortOnPanic;
        impl Drop for AbortOnPanic {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    std::process::abort();
                }
            }
        }
        let _abort = AbortOnPanic;
        set_thread_role("VulkanPresent", ThreadRole::Present);
        set_role(Role::Present);
        // While the display has none to spare it is asked again a little later, and not waited for: a frame that gets ready
        // meanwhile is to be shown at once. Held up here it would come to the display together with the one after it, which
        // then takes its place.
        const SHORTEST_PAUSE: Duration = Duration::from_millis(2);
        const LONGEST_PAUSE: Duration = Duration::from_millis(64);
        const PATIENCE: Duration = Duration::from_millis(20);
        let mut pause = Duration::ZERO;
        if self.trouble.is_some() {
            // Nobody hands over a frame before there are images.
            self.make_usable();
        }
        loop {
            match self.shared.pipe.next_job(pause) {
                Job::Stop => return self,
                Job::Window => {
                    self.remake(true);
                    pause = Duration::ZERO;
                }
                Job::Show(queued) => {
                    pause = Duration::ZERO;
                    self.show(&queued);
                }
                Job::Acquire(true) => {
                    self.acquire_ahead(PATIENCE);
                    pause = Duration::ZERO;
                }
                Job::Acquire(false) => {
                    pause = match self.acquire_ahead(Duration::ZERO) {
                        true => Duration::ZERO,
                        false => (pause * 2).clamp(SHORTEST_PAUSE, LONGEST_PAUSE),
                    };
                }
                Job::Nothing => pause = Duration::ZERO,
            }
        }
    }
    /// Shows a frame that was handed over, without a thread.
    pub fn show_next(&mut self) {
        if let Job::Show(queued) = self.shared.pipe.next_job(Duration::ZERO) {
            self.show(&queued);
        }
    }
    fn show(&mut self, queued: &Queued) {
        if matches!(self.kind, Kind::Direct(_)) {
            self.show_direct(queued);
        } else {
            self.show_copy(queued);
        }
    }

    // The swapchain.

    fn settings(&self) -> Arc<Settings> {
        self.shared.settings.lock().clone()
    }
    /// Makes the swapchain anew if it has to be. `false` if there is none to be had.
    pub fn make_usable(&mut self) -> bool {
        let lost = self.trouble == Some(Trouble::Lost) || self.shared.pipe.state().window_changed();
        let outdated = || {
            let size = *self.shared.size.lock();
            self.swapchain.is_outdated(size, &self.shared.scale, &self.settings())
        };
        if lost || self.trouble.is_some() || self.swapchain.images().is_empty() || outdated() {
            return self.remake(lost);
        }
        true
    }
    /// Gives up the images and what was drawn into them. With `lost` the surface too, which the owner of the window may be
    /// waiting for. `false` if the window goes away.
    pub fn release(&mut self, lost: bool) -> bool {
        if !self.shared.pipe.retire_images(lost) {
            return false;
        }
        self.destroy_images();
        if lost {
            if let Kind::Copy(Copier { front: Some(front), .. }) = &mut self.kind {
                front.surface_lost();
            }
            self.swapchain.set_surface(None);
            let mut state = self.shared.pipe.state();
            state.surface_gone = !state.window_changed();
            state.detach = false;
            drop(state);
            self.shared.pipe.notify();
        }
        true
    }
    /// Makes the swapchain anew, for the same surface or, if that is `lost`, for the next one, once there is one. `false`
    /// if there is none to be had, or the window goes away.
    fn remake(&mut self, mut lost: bool) -> bool {
        let shared = self.shared.clone();
        loop {
            let changed = shared.pipe.state().window_changed();
            if !self.release(lost || changed) || (!self.swapchain.has_surface() && !self.attach()) {
                return false;
            }
            match self.create() {
                Ok(()) => break,
                // The surface may have gone again meanwhile.
                Err(trouble) => {
                    self.trouble = Some(trouble);
                    lost = trouble == Trouble::Lost;
                }
            }
            if !lost {
                // As a window that is minimized. Until that is over nobody waits for a picture.
                shared.pipe.state().lost = true;
                shared.pipe.notify();
                if !self.own_thread {
                    return false;
                }
                shared.pipe.pause(LOOK_UP);
            }
        }
        shared.pipe.state().lost = false;
        true
    }
    /// Takes the next surface.
    fn attach(&mut self) -> bool {
        let shared = self.shared.clone();
        loop {
            let state = match self.own_thread {
                true => shared.pipe.wait_until(|state| state.window_changed()),
                false => Some(shared.pipe.state()),
            };
            let Some(mut state) = state else { return false };
            if std::mem::take(&mut state.detach) {
                // There is none already.
                drop(state);
                shared.pipe.notify();
                continue;
            }
            let Some(surface) = state.next.take() else { return false };
            state.surface_gone = false;
            drop(state);
            self.swapchain.set_surface(Some(surface));
            return true;
        }
    }
    fn create(&mut self) -> Result<(), Trouble> {
        let shared = &*self.shared;
        let size = *shared.size.lock();
        let shown = self.swapchain.create(size, &shared.scale, &self.settings())?;
        self.trouble = None;
        if let Kind::Direct(direct) = &mut self.kind {
            direct.make(&shared.device, &self.swapchain);
            shared.pipe.renew_images(Shape { extent: shown.extent, pre_rotation: shown.pre_rotation });
        }
        *shared.shown.lock() = shown;
        if shared.pipe.main {
            // A time for each image only works out when every image is shown, in order.
            shared.pipe.pacer.set_display(shown.refresh_period, shown.timed && shown.fifo);
            if let Kind::Copy(Copier { front: Some(front), .. }) = &mut self.kind {
                front.reset_policy();
            }
            hitch_tracker::set_display_timing(shown.timed, shown.refresh_period, shown.mode);
        }
        Ok(())
    }
    fn destroy_images(&mut self) {
        let device = &self.shared.device;
        with_idle_queues(device, || {
            if let Kind::Direct(direct) = &mut self.kind {
                direct.destroy(device);
            }
            self.swapchain.destroy();
        });
    }

    // Frames that were drawn into the image that is shown.

    /// Gets one more image to be drawn into, if one is free or comes free in that time.
    fn acquire_ahead(&mut self, patience: Duration) -> bool {
        if (self.trouble.is_some() || self.swapchain.images().is_empty()) && !self.make_usable() {
            return false;
        }
        let shared = self.shared.clone();
        let Kind::Direct(direct) = &mut self.kind else { return false };
        // What waits for an image meanwhile waits for the GPU first, and for the display from when the GPU is free for one
        // until the display gives one: see `Pipe::set_display_has_none`.
        let (semaphore, tick) = direct.semaphores[direct.next];
        if !shared.ticks.is_free(tick) {
            shared.pipe.set_display_has_none(false);
            if patience.is_zero() {
                return false;
            }
            shared.ticks.wait(tick);
        }
        shared.pipe.set_display_has_none(true);
        let acquired = self.swapchain.acquire(semaphore, patience);
        shared.pipe.set_display_has_none(acquired == Acquired::None);
        match acquired {
            Acquired::Image(image) => {
                let slot = direct.next;
                direct.next = (slot + 1) % direct.semaphores.len();
                let picture = &direct.pictures[image];
                shared.pipe.add_free(Picture { image_acquired: Some(semaphore), acquire_slot: slot, ..*picture });
                true
            }
            Acquired::None => false,
            Acquired::Trouble(trouble) => {
                self.trouble = Some(trouble);
                self.make_usable();
                false
            }
        }
    }
    fn show_direct(&mut self, queued: &Queued) {
        let Queued { picture, stamp } = queued;
        if let Kind::Direct(direct) = &mut self.kind {
            direct.semaphores[picture.acquire_slot].1 = stamp.tick;
        }
        if self.trouble.is_none() {
            let _trace = trace("Vulkan::Show");
            self.note_queued(stamp);
            let device = &self.shared.device;
            let queue = if has_own_queue(device) { &device.present_lock } else { &device.queue_lock };
            let shown = {
                let _queue = queue.lock();
                self.swapchain.present(picture.index, picture.render_ready, stamp.present_id, stamp.desired_ns)
            };
            self.trouble = shown.err();
            self.take_timings(stamp);
        }
        self.shared.pipe.shown(*picture);
        self.make_usable();
    }
    fn note_queued(&self, stamp: &Stamp) {
        note_present_queued(stamp);
        if self.shared.pipe.main {
            self.shared.pipe.pacer.note_queued(stamp.present_id, Instant::now());
        }
    }
    /// Asking the display can take a while: not something to hold up submissions for.
    fn take_timings(&self, stamp: &Stamp) {
        if stamp.present_id == 0 || self.trouble.is_some() {
            return;
        }
        for timing in self.swapchain.take_timings() {
            let (id, at, margin) = (timing.present_id, timing.actual_present_time, timing.present_margin);
            self.shared.pipe.pacer.note_displayed(id, at, Some(margin as i64));
            hitch_tracker::note_present_shown(id, at as i64, Duration::from_nanos(margin));
        }
    }

    // Frames that are copied.

    fn show_copy(&mut self, queued: &Queued) {
        let _trace = trace("Vulkan::CopyToSwapchain");
        let Queued { picture, stamp } = queued;
        let shown = self.make_usable() && (self.show_in_front(queued) || self.copy(picture, stamp));
        if !shown {
            self.discard(picture);
        }
        self.shared.pipe.shown(*picture);
    }
    fn show_in_front(&mut self, queued: &Queued) -> bool {
        let settings = self.settings();
        let Kind::Copy(Copier { front: Some(front), .. }) = &mut self.kind else { return false };
        let Some(window) = self.swapchain.window() else { return false };
        let input = front_buffer::Input {
            window,
            picture: &queued.picture,
            stamp: &queued.stamp,
            destination: self.swapchain.extent(),
            pre_rotation: self.swapchain.pre_rotation(),
        };
        front.present(&input, &settings, &self.shared.pipe.pacer)
    }
    /// Waits for the display to have an image free, which is not time the frame takes to be rendered.
    fn next_image(&mut self) -> Option<usize> {
        let shared = self.shared.clone();
        if shared.pipe.main {
            shared.pipe.pacer.begin_image_wait(Instant::now());
        }
        let image = loop {
            if !self.make_usable() {
                break None;
            }
            match self.swapchain.acquire(self.swapchain.acquired(), LOOK_UP) {
                Acquired::Image(image) => break Some(image),
                Acquired::None if shared.pipe.is_closing() => break None,
                Acquired::None => {}
                Acquired::Trouble(trouble) => self.trouble = Some(trouble),
            }
        };
        if shared.pipe.main {
            shared.pipe.pacer.end_image_wait(Instant::now());
        }
        image
    }
    /// `false` if there is no image to copy into.
    fn copy(&mut self, picture: &Picture, stamp: &Stamp) -> bool {
        let Some(image) = self.next_image() else { return false };
        let shared = self.shared.clone();
        let device = &*shared.device;
        let Kind::Copy(Copier { can_blit, .. }) = self.kind else { return false };
        let filter = can_blit.then(|| filter(&self.settings()));
        let target = (self.swapchain.images()[image], self.swapchain.extent());
        // SAFETY: the copy before is done, as whoever drew the picture waited for its fence.
        unsafe {
            record(device, picture.commands, || {
                shared.copies.begin(picture.commands);
                copy_commands(&device.raw, picture.commands, picture, target, filter, vk::ImageLayout::PRESENT_SRC_KHR);
                shared.copies.end(picture.commands, 0);
            });
        }
        let ready = self.swapchain.ready(image);
        let wait = [self.swapchain.acquired(), picture.render_ready];
        let stages = [vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT, vk::PipelineStageFlags::ALL_GRAPHICS];
        let (commands, signal) = ([picture.commands], [ready]);
        let info = vk::SubmitInfo::default()
            .wait_semaphores(&wait)
            .wait_dst_stage_mask(&stages)
            .command_buffers(&commands)
            .signal_semaphores(&signal);
        let mut queue = Some(device.queue_lock.lock());
        // SAFETY: the queue is ours while the lock is held, and nothing else uses the semaphores and the fence.
        if let Err(error) = unsafe { device.raw.queue_submit(device.graphics.1, &[info], picture.present_done) } {
            fatal("Device lost during present submit", error);
        }
        self.note_queued(stamp);
        // Another window may be presenting on that queue.
        let present = has_own_queue(device).then(|| {
            queue = None;
            device.present_lock.lock()
        });
        let shown = self.swapchain.present(image, ready, stamp.present_id, stamp.desired_ns);
        drop((present, queue));
        self.trouble = shown.err();
        self.swapchain.next_turn();
        self.take_timings(stamp);
        true
    }
    /// Takes a picture that is not shown out of the way: whoever draws the next one into it waits for its fence.
    fn discard(&self, picture: &Picture) {
        let device = &self.shared.device;
        let (wait, stages) = ([picture.render_ready], [vk::PipelineStageFlags::ALL_COMMANDS]);
        let info = vk::SubmitInfo::default().wait_semaphores(&wait).wait_dst_stage_mask(&stages);
        let _queue = device.queue_lock.lock();
        // SAFETY: as in `copy`.
        if let Err(error) = unsafe { device.raw.queue_submit(device.graphics.1, &[info], picture.present_done) } {
            fatal("The GPU takes no commands", error);
        }
    }
}
impl Drop for Presenter {
    fn drop(&mut self) {
        self.destroy_images();
    }
}

impl Direct {
    fn make(&mut self, device: &Device, swapchain: &Swapchain) {
        let (format, extent) = (swapchain.format(), swapchain.extent());
        self.pictures = (swapchain.images().iter().enumerate())
            .map(|(index, &image)| {
                let (view, framebuffer) = frame_image(device, image, format, extent, self.passes.cleared)
                    .unwrap_or_else(|error| fatal("An image of the swapchain cannot be drawn into", error));
                let render_ready = new_semaphore(device, &format!("Swapchain Semaphore: render_ready {index}"));
                Picture { index, image, view, framebuffer, extent, render_ready, ..Default::default() }
            })
            .collect();
        self.semaphores = (0..=self.pictures.len())
            .map(|slot| (new_semaphore(device, &format!("Swapchain Semaphore: acquired ahead {slot}")), 0))
            .collect();
        self.next = 0;
        debug_assert!(self.semaphores.len() as u32 > IMAGES_AHEAD.min(self.pictures.len() as u32));
    }
    /// With the queues idle.
    fn destroy(&mut self, device: &Device) {
        // SAFETY: the queues are done with them, and whoever drew into them is too (`Pipe::retire_images`).
        unsafe {
            for picture in self.pictures.drain(..) {
                device.raw.destroy_framebuffer(picture.framebuffer, None);
                device.raw.destroy_image_view(picture.view, None);
                device.raw.destroy_semaphore(picture.render_ready, None);
            }
            self.semaphores.drain(..).for_each(|(semaphore, _)| device.raw.destroy_semaphore(semaphore, None));
        }
    }
}

pub(crate) fn note_present_queued(stamp: &Stamp) {
    let desired = (stamp.desired_ns != 0).then_some(stamp.desired_ns as i64);
    hitch_tracker::note_present_queued(stamp.present_id, stamp.game_frame, monotonic_ns(stamp.submitted), desired);
}
pub(crate) fn filter(settings: &Settings) -> vk::Filter {
    if settings.filter_mode { vk::Filter::LINEAR } else { vk::Filter::NEAREST }
}

/// Fills a command buffer that is submitted once.
///
/// # Safety
/// The GPU is done with it.
pub(crate) unsafe fn record(device: &Device, commands: vk::CommandBuffer, body: impl FnOnce()) {
    let once = vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
    // SAFETY: promised by the caller. Beginning it again empties it.
    let recorded = unsafe {
        device.raw.begin_command_buffer(commands, &once).and_then(|()| {
            body();
            device.raw.end_command_buffer(commands)
        })
    };
    if let Err(error) = recorded {
        fatal("The commands that show a frame cannot be recorded", error);
    }
}

pub(crate) const COLOUR: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 1,
};
pub(crate) const COLOUR_LAYER: vk::ImageSubresourceLayers = vk::ImageSubresourceLayers {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    mip_level: 0,
    base_array_layer: 0,
    layer_count: 1,
};

/// Makes what was drawn into the picture there to be copied from.
pub(crate) fn drawn_barrier(picture: &Picture) -> vk::ImageMemoryBarrier<'static> {
    vk::ImageMemoryBarrier::default()
        .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
        .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
        .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
        .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(picture.image)
        .subresource_range(COLOUR)
}
/// `None` copies pixel by pixel, as far as both images reach.
pub(crate) fn copy_image(
    raw: &ash::Device,
    commands: vk::CommandBuffer,
    picture: &Picture,
    (target, extent): (vk::Image, vk::Extent2D),
    filter: Option<vk::Filter>,
) {
    const FROM: vk::ImageLayout = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
    const TO: vk::ImageLayout = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
    // SAFETY: the command buffer is being recorded, and the images are in these layouts.
    unsafe {
        if let Some(filter) = filter {
            let corners = |size: vk::Extent2D| {
                [vk::Offset3D::default(), vk::Offset3D { x: size.width as i32, y: size.height as i32, z: 1 }]
            };
            let region = vk::ImageBlit::default()
                .src_subresource(COLOUR_LAYER)
                .src_offsets(corners(picture.extent))
                .dst_subresource(COLOUR_LAYER)
                .dst_offsets(corners(extent));
            raw.cmd_blit_image(commands, picture.image, FROM, target, TO, &[region], filter);
        } else {
            let region = vk::ImageCopy::default().src_subresource(COLOUR_LAYER).dst_subresource(COLOUR_LAYER).extent(
                vk::Extent3D {
                    width: picture.extent.width.min(extent.width),
                    height: picture.extent.height.min(extent.height),
                    depth: 1,
                },
            );
            raw.cmd_copy_image(commands, picture.image, FROM, target, TO, &[region]);
        }
    }
}
/// Copies a picture into an image that held nothing of interest, and leaves that in `layout`.
pub(super) fn copy_commands(
    raw: &ash::Device,
    commands: vk::CommandBuffer,
    picture: &Picture,
    target: (vk::Image, vk::Extent2D),
    filter: Option<vk::Filter>,
    layout: vk::ImageLayout,
) {
    let of_target = vk::ImageMemoryBarrier::default()
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(target.0)
        .subresource_range(COLOUR);
    let before = of_target
        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
        .old_layout(vk::ImageLayout::UNDEFINED)
        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL);
    let after = of_target
        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
        .dst_access_mask(vk::AccessFlags::MEMORY_READ)
        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        .new_layout(layout);
    let (by_region, all) = (vk::DependencyFlags::BY_REGION, vk::PipelineStageFlags::ALL_COMMANDS);
    let (drawn, transfer) = (vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT, vk::PipelineStageFlags::TRANSFER);
    // SAFETY: the command buffer is being recorded.
    unsafe {
        let barriers = [before, drawn_barrier(picture)];
        raw.cmd_pipeline_barrier(commands, drawn, transfer, by_region, &[], &[], &barriers);
        copy_image(raw, commands, picture, target, filter);
        raw.cmd_pipeline_barrier(commands, all, all, by_region, &[], &[], &[after]);
    }
}
