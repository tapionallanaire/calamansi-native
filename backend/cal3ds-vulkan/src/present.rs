// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-present`: Swapchain, present window and thread, Android front buffer.
//!
//! Swapchain and the thread that presents.
//!
//! Two ways lead to the display. On Android frames are drawn into the images of the swapchain, so that nothing is copied
//! and the decoder never waits for the display: a frame may begin before its image is there. Elsewhere, and where the
//! front buffer is used, they are drawn into images of our own, which are then copied.
//!
//! Where the time of a frame goes is decided here too: each image of the main window gets a time to be shown at
//! (`FramePacer`), and the display's reports of when it was come back the same way.

mod picture;
mod pipe;
mod presenter;
mod surface;

pub use picture::Offscreen;
pub(crate) use pipe::Stamp;
pub use pipe::{Picture, Target};
pub(crate) use presenter::{COLOUR, COLOUR_LAYER, copy_image, drawn_barrier, filter, note_present_queued, record};
pub(crate) use surface::{has_own_queue, with_idle_queues};

use crate::Gfx;
use crate::front_buffer::FrontBuffer;
use crate::scheduler::{GpuSpanMeter, SpanSum};
use ash::vk;
use cal3ds_api::Settings;
use cal3ds_api::host::{Display, NativeWindow};
use cal3ds_api::pacing::Pacing;
use cal3ds_common::hitch_tracker::{self, Category, DisplayPacing, ScopeMode, hitch_scope};
use cal3ds_common::logging::trace_markers::trace;
use parking_lot::Mutex;
use picture::{Copies, Passes};
use pipe::Pipe;
use presenter::{Presenter, Shared};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use surface::{Shown, Surface, Swapchain};

/// Where the renderer draws: a swapchain image, or an image of our own that is copied to it.
///
/// While the display has none free, the frame stands for the next image that will be: it has the size and turn of one, and
/// `image`, `view` and `framebuffer` are null. So whatever is recorded for a frame takes these from [`Frame::target`], when
/// it is carried out, and draws nothing if there is no picture then.
#[must_use = "a frame that is not presented leaves the window waiting for it"]
pub struct Frame {
    pub image: vk::Image,
    pub view: vk::ImageView,
    pub framebuffer: vk::Framebuffer,
    /// Clears all of it first.
    pub pass: vk::RenderPass,
    /// The same without the clear, for a frame whose uncovered parts are cleared one by one. What it held is lost.
    pub pass_uncleared: vk::RenderPass,
    pub extent: vk::Extent2D,
    /// Turns the picture by this many quarters, so that the display controller need not. Clockwise as seen on the image.
    pub pre_rotation: u32,
    /// Of the image. 0 while there is none.
    pub index: usize,
    target: Target,
    late: Option<u32>,
}
impl Frame {
    fn new(target: Target, passes: Passes, extent: vk::Extent2D, pre_rotation: u32, late: Option<u32>) -> Self {
        let Picture { image, view, framebuffer, index, .. } = target.get().unwrap_or_default();
        let Passes { cleared: pass, uncleared: pass_uncleared } = passes;
        Self { image, view, framebuffer, pass, pass_uncleared, extent, pre_rotation, index, target, late }
    }
    /// For recorded commands.
    pub fn target(&self) -> Target {
        self.target.clone()
    }
}

/// A window and the way to it. It has to be dropped before a new one is made for the same display.
pub struct PresentWindow {
    shared: Arc<Shared>,
    pacing: Arc<Pacing>,
    format: vk::Format,
    /// For images of our own.
    passes: Passes,
    /// For images of the swapchain, if frames are drawn into them.
    direct_passes: Option<Passes>,
    /// Unless frames are drawn into the images of the swapchain.
    copies: Option<Copies>,
    has_front_buffer: bool,
    thread: Option<JoinHandle<Presenter>>,
    /// Without a thread.
    presenter: Option<Presenter>,
    window: Option<NonNull<c_void>>,
    last_present_id: u32,
    /// Frames given out by `acquire` that did not come back through `present`.
    in_hand: u32,
}
// SAFETY: the pointer is only compared.
unsafe impl Send for PresentWindow {}

impl PresentWindow {
    pub fn new(
        gfx: &mut Gfx,
        display: Display,
        window: NativeWindow,
        settings: &Arc<Settings>,
        pacing: Arc<Pacing>,
    ) -> Result<Self, vk::Result> {
        let main = display == Display::Primary;
        let front = FrontBuffer::new(&gfx.device, settings, main);
        let direct = cfg!(target_os = "android") && settings.async_presentation && front.is_none();
        Self::open(gfx, main, window, settings, pacing, direct, front)
    }
    fn open(
        gfx: &mut Gfx,
        main: bool,
        window: NativeWindow,
        settings: &Arc<Settings>,
        pacing: Arc<Pacing>,
        direct: bool,
        front: Option<FrontBuffer>,
    ) -> Result<Self, vk::Result> {
        let device = &gfx.device;
        let handle = window.handle();
        let swapchain = Swapchain::new(device, Surface::new(device, window)?)?;
        let format = swapchain.format();
        // The front buffer is of the other format, and pixels are copied into it as they are.
        let front = front.filter(|_| format == vk::Format::R8G8B8A8_UNORM);
        let has_front_buffer = front.is_some();
        let passes = Passes::new(device, format, false)?;
        let direct_passes = direct.then(|| Passes::new(device, format, true)).transpose();
        // SAFETY: just made.
        let direct_passes = direct_passes.inspect_err(|_| unsafe { passes.destroy(device) })?;

        let shared = Arc::new(Shared {
            device: device.clone(),
            ticks: gfx.scheduler.ticks().clone(),
            pipe: Pipe::new(direct, main),
            settings: Mutex::new(settings.clone()),
            size: Mutex::new(None),
            scale: Default::default(),
            shown: Mutex::new(Shown::default()),
            copies: GpuSpanMeter::new(device),
        });
        let presenter = Presenter::new(shared.clone(), swapchain, direct_passes, front);
        // From here on `drop` cleans up.
        let mut this = Self {
            shared,
            pacing,
            format,
            passes,
            direct_passes,
            copies: None,
            has_front_buffer,
            thread: None,
            presenter: Some(presenter),
            window: Some(handle),
            last_present_id: 0,
            in_hand: 0,
        };
        if !direct {
            let count = match (has_front_buffer, main) {
                (true, true) => 2,
                // The front buffer of a second display sleeps until that display does not read, whose refreshes are its
                // own. With 4 images the main display does not have to wait for that.
                (true, false) => 4,
                // A window that cannot be drawn into yet has not said how many.
                (false, _) => this.image_count().max(2),
            };
            let copies = Copies::new(device, format, passes, count)?;
            copies.pictures().for_each(|picture| this.shared.pipe.add_free(picture));
            this.copies = Some(copies);
        }
        // Images that are drawn into always need the thread: it gets them ahead.
        if direct || settings.async_presentation {
            let mut presenter = this.presenter.take().expect("just made");
            presenter.own_thread = true;
            let thread = std::thread::Builder::new().name("VulkanPresent".into());
            this.thread = Some(thread.spawn(move || presenter.run()).map_err(|error| {
                log::error!(target: "Render.Vulkan", "No thread that presents: {error}");
                vk::Result::ERROR_OUT_OF_HOST_MEMORY
            })?);
        }
        Ok(this)
    }

    /// The size of the window as the user sees it, which is that of the layout.
    pub fn resize(&mut self, width: u32, height: u32) {
        *self.shared.size.lock() = Some(vk::Extent2D { width, height });
    }
    pub fn apply_settings(&mut self, settings: &Arc<Settings>) {
        *self.shared.settings.lock() = settings.clone();
    }
    /// Another window for the same display, or none for now. Returns when the old one is out of use. Android gives a window
    /// again whose size changed: nothing happens then, see [`Self::resize`].
    pub fn set_window(&mut self, window: Option<NativeWindow>) {
        let pipe = &self.shared.pipe;
        let is_same = self.window.is_some() && self.window == window.as_ref().map(NativeWindow::handle);
        if is_same && !pipe.state().surface_gone {
            return;
        }
        if self.window.take().is_some() {
            if let Some(presenter) = &mut self.presenter {
                presenter.release(true);
            } else {
                pipe.state().detach = true;
                pipe.notify();
                drop(pipe.wait_until(|state| !state.detach));
            }
        }
        // One that nobody has taken yet goes as well, before its window can get another surface.
        drop(pipe.state().next.take());
        let Some(window) = window else { return };
        let handle = window.handle();
        // The device has said what went wrong. There is no window then, as before.
        let Ok(surface) = Surface::new(&self.shared.device, window) else { return };
        self.window = Some(handle);
        pipe.state().next = Some(surface);
        pipe.notify();
    }

    /// Blocks while every frame is in use. `None` if the window cannot show anything now.
    ///
    /// What was recorded for the game should be flushed before: the frame may wait for an image of the display, and the GPU
    /// can work on the rest meanwhile.
    pub fn acquire(&mut self, gfx: &mut Gfx) -> Option<Frame> {
        // Blocks when all presentation frames are queued or still being presented.
        let _trace = trace("Vulkan::WaitPresentFrame");
        let _stall = hitch_scope(Category::PresentQueue, ScopeMode::Exclusive);
        if let Some(presenter) = &mut self.presenter
            && !presenter.make_usable()
        {
            return None;
        }
        let shared = &self.shared;
        let Some(copies) = &mut self.copies else {
            let pipe::Taken { target, shape, late } = shared.pipe.acquire()?;
            if let Some(generation) = late {
                gfx.end_pass();
                let (shared, target) = (shared.clone(), target.clone());
                gfx.scheduler.record(move |_, _| {
                    let _trace = trace("Vulkan::WaitDisplayImage");
                    shared.pipe.bind_late(&target, generation);
                });
            }
            self.in_hand += 1;
            return Some(Frame::new(target, self.direct_passes?, shape.extent, shape.pre_rotation, late));
        };
        let shown = *shared.shown.lock();
        let extent = shown.frame_extent(*shared.size.lock());
        if extent.width == 0 || extent.height == 0 {
            return None;
        }
        let picture = shared.pipe.acquire()?.target.get()?;
        let picture = copies.prepare(picture, extent);
        self.in_hand += 1;
        Some(Frame::new(Target::of(picture), self.passes, extent, shown.pre_rotation, None))
    }

    /// Submits what was recorded for the frame and passes it on to the display. `vblank`: the one whose picture it is.
    pub fn present(&mut self, gfx: &mut Gfx, frame: Frame, vblank: u64) {
        self.in_hand -= 1;
        let Frame { target, late, .. } = frame;
        let late = late.is_some();
        // Of a frame that gets its image on the render thread they are not known yet.
        let drawn = target.clone();
        gfx.flush_late(move || match drawn.get() {
            Some(picture) => (Some(picture.render_ready), picture.image_acquired),
            None => (None, None),
        });
        let stamp = self.stamp(gfx, vblank, Instant::now());

        let shared = self.shared.clone();
        let note_queued = self.has_front_buffer && stamp.present_id != 0;
        let hand_over = move || {
            if note_queued {
                shared.pipe.pacer.note_queued(stamp.present_id, Instant::now());
            }
            shared.pipe.hand_over(&target, late, stamp);
        };
        if let Some(presenter) = &mut self.presenter {
            gfx.scheduler.wait_worker();
            hand_over();
            presenter.show_next();
        } else {
            gfx.scheduler.record(move |_, _| hand_over());
            // On to the render thread now. Left in the batch that is being recorded, the frame would be passed on only when
            // the next frame's drawing sends that batch: 5 to 15 ms of delay on the way to the screen for nothing.
            gfx.scheduler.dispatch();
        }
        self.publish_pacing();
    }
    fn stamp(&mut self, gfx: &Gfx, vblank: u64, now: Instant) -> Stamp {
        let mut stamp = Stamp {
            game_frame: hitch_tracker::current_game_frame(),
            submitted: now,
            present_id: 0,
            desired_ns: 0,
            tick: gfx.scheduler.ticks().current() - 1,
        };
        if !self.shared.pipe.main {
            return stamp;
        }
        self.last_present_id = self.last_present_id.checked_add(1).unwrap_or(1);
        stamp.present_id = self.last_present_id;

        let settings = self.shared.settings.lock().clone();
        let pacer = &self.shared.pipe.pacer;
        let shown = *self.shared.shown.lock();
        pacer.set_low_latency(settings.low_latency_pacing());
        // At another speed than the normal one there is no pace to keep.
        if shown.timed && shown.fifo && settings.frame_limit == 100.0 {
            stamp.desired_ns = pacer.schedule(stamp.present_id, vblank, now);
        } else {
            pacer.reset();
        }
        if hitch_tracker::is_enabled() {
            let status = pacer.status();
            hitch_tracker::set_pacing(DisplayPacing {
                active: status.active,
                locked: status.locked,
                overloaded: status.overloaded,
                speed: status.speed,
                lead_ms: status.lead_ms,
                target_ms: status.target_ms,
                work_ms: status.work_ms,
                ready_ms: status.ready_ms,
                slips: status.slips,
                misses: status.misses,
            });
        }
        stamp
    }
    /// Tells the frame limiter how fast the emulation is to run to keep in step with the display. `present` does so too. The
    /// renderer calls it at VBlanks without a new picture: the display goes on reporting.
    pub fn publish_pacing(&self) {
        if self.shared.pipe.main {
            self.pacing.pacing_scale.set(self.shared.pipe.pacer.speed_scale());
            self.pacing.pacing_active.store(self.shared.pipe.pacer.is_active(), Relaxed);
        }
    }

    /// Until every frame is on the display, or cannot get there. There must be none between `acquire` and `present`.
    pub fn wait_idle(&mut self) {
        self.shared.pipe.wait_idle();
    }
    /// Of the images of the swapchain, as the display's panel lies.
    pub fn extent(&self) -> vk::Extent2D {
        self.shared.shown.lock().extent
    }
    pub fn format(&self) -> vk::Format {
        self.format
    }
    /// For pipelines that draw frames. Those of frames and of [`Self::offscreen`] are all compatible with it.
    pub fn render_pass(&self) -> vk::RenderPass {
        self.passes.cleared
    }
    /// Images of the swapchain.
    pub fn image_count(&self) -> u32 {
        self.shared.shown.lock().image_count
    }
    /// Of the display. Zero if it is not known.
    pub fn refresh_period(&self) -> Duration {
        self.shared.shown.lock().refresh_period
    }
    /// How far apart in time the frames are. Zero is a VBlank of the console.
    pub fn set_image_period(&mut self, period: Duration) {
        self.shared.pipe.pacer.set_image_period(period);
    }
    /// The share of the window's lines and columns that the screens would take up in the game's own pixels: they are drawn
    /// that small, and the display makes the picture larger. 0 draws at full size. Only on Android; the images follow with
    /// one of the next frames.
    pub fn set_native_scale(&mut self, scale: f32) {
        self.shared.scale.set(scale);
    }
    /// An image like those of the window, as large as one likes, for screenshots.
    pub fn offscreen(&self, extent: vk::Extent2D) -> Result<Offscreen, vk::Result> {
        Offscreen::new(&self.shared.device, self.format, extent, self.passes)
    }

    #[cfg(all(test, not(any(target_os = "linux", target_os = "android"))))]
    pub(crate) fn offscreen_of(
        device: &Arc<crate::Device>,
        format: vk::Format,
        extent: vk::Extent2D,
    ) -> Result<Offscreen, vk::Result> {
        // ponytail: tests leak the two passes
        Offscreen::new(device, format, extent, Passes::new(device, format, false)?)
    }

    /// Time the GPU took to copy frames into images of the swapchain, since the last call.
    pub fn take_copy_time(&self) -> SpanSum {
        self.shared.copies.take()[0]
    }
    /// Frames whose image was waited for on the render thread, and for how long in all, since the last call.
    pub fn take_late_images(&self) -> (u32, Duration) {
        self.shared.pipe.take_late()
    }
}
impl Shown {
    /// The size to draw a frame at that is copied. `size`: of the window as the host says.
    fn frame_extent(&self, size: Option<vk::Extent2D>) -> vk::Extent2D {
        if self.reduced {
            return self.extent;
        }
        let vk::Extent2D { width, height } = size.unwrap_or(self.window);
        match self.pre_rotation % 2 {
            1 => vk::Extent2D { width: height, height: width },
            _ => vk::Extent2D { width, height },
        }
    }
}
impl Drop for PresentWindow {
    fn drop(&mut self) {
        let shared = &self.shared;
        // The render thread may be waiting for an image for a frame.
        shared.pipe.close();
        shared.pipe.wait_until_unused(self.in_hand != 0);
        // It may be after an image, or wait for a surface that does not come any more. A panic there has ended the program.
        let presenter = self.thread.take().and_then(|thread| thread.join().ok()).or(self.presenter.take());
        drop(presenter);
        drop(shared.pipe.state().next.take());
        if shared.pipe.main {
            self.pacing.pacing_scale.set(1.0);
            self.pacing.pacing_active.store(false, Relaxed);
        }
        with_idle_queues(&shared.device, || {
            self.copies = None;
            // SAFETY: the queues are done with them, and the frames they were for are over.
            unsafe {
                self.passes.destroy(&shared.device);
                self.direct_passes.take().into_iter().for_each(|passes| passes.destroy(&shared.device));
            }
        });
    }
}

#[cfg(test)]
pub(crate) mod tests;
