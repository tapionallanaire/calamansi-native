// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-present`: the surface of a window, and the swapchain on it.

use crate::Device;
use crate::scheduler::fatal;
use ash::{google, khr, vk};
use cal3ds_api::Settings;
use cal3ds_api::host::NativeWindow;
use cal3ds_common::logging::diagnostics;
use cal3ds_common::logging::trace_markers::trace;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::Duration;

/// Goes before the window it is on, whose reference it holds.
pub(super) struct Surface {
    pub handle: vk::SurfaceKHR,
    api: khr::surface::Instance,
    pub window: NativeWindow,
    #[expect(dead_code, reason = "outlives the surface")]
    device: Arc<Device>,
}
impl Surface {
    pub fn new(device: &Arc<Device>, window: NativeWindow) -> Result<Self, vk::Result> {
        let handle = device.create_surface(&window)?;
        let api = khr::surface::Instance::new(&device.entry, &device.instance);
        Ok(Self { handle, api, window, device: device.clone() })
    }
}
impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: no swapchain is on it any more. The owner of the swapchain sees to that.
        unsafe { self.api.destroy_surface(self.handle, None) };
    }
}

/// Holds both queues, with nothing left to do on them.
pub(crate) fn with_idle_queues<T>(device: &Device, work: impl FnOnce() -> T) -> T {
    let _queues = (device.queue_lock.lock(), device.present_lock.lock());
    // SAFETY: the queues are ours while the locks are held. If the device is lost nothing uses them any more either.
    unsafe {
        let _ = device.raw.queue_wait_idle(device.graphics.1);
        if has_own_queue(device) {
            let _ = device.raw.queue_wait_idle(device.present.1);
        }
    }
    work()
}
/// Handing an image to the display blocks until the display has taken the one before it, which with a busy GPU is most of
/// the time. On a queue of its own that holds up nobody: the render thread goes on submitting the next frame meanwhile.
pub(crate) fn has_own_queue(device: &Device) -> bool {
    device.present.1 != device.graphics.1
}

/// Why a swapchain cannot be used any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Trouble {
    /// It has to be made anew.
    Outdated,
    /// Its window cannot be drawn into now, as when it has no area.
    NotNow,
    /// Its surface is gone, and only another window helps.
    Lost,
}
impl Trouble {
    fn of(error: vk::Result, what: &str) -> Self {
        match error {
            vk::Result::ERROR_SURFACE_LOST_KHR => Self::Lost,
            vk::Result::ERROR_OUT_OF_DATE_KHR => Self::Outdated,
            _ => fatal(what, error),
        }
    }
    /// Drivers have answers of their own for a window that is being taken away. None of them ends the program: another
    /// window helps, unless the device is lost.
    fn of_acquire(error: vk::Result) -> Self {
        match error {
            vk::Result::ERROR_SURFACE_LOST_KHR | vk::Result::ERROR_OUT_OF_DATE_KHR | vk::Result::ERROR_DEVICE_LOST => {
                Self::of(error, "The display gives no image")
            }
            _ => {
                cal3ds_common::log_critical!(target: "Render.Vulkan", "Swapchain acquire returned unknown result {error}");
                Self::Lost
            }
        }
    }
}

/// The display hardware makes a picture larger that is smaller than its window. Windows has no such thing.
const SCALES: bool = cfg!(target_os = "android");

/// What the images are to be like. The scale of the console's pixels comes from the renderer, any thread.
#[derive(Default)]
pub(super) struct Scale(AtomicU32);
impl Scale {
    /// The share of the display's lines and columns that the screens take up in the game's own pixels, for the images to be
    /// that much smaller. 0 for none.
    pub fn set(&self, scale: f32) {
        self.0.store(native_units(scale), Relaxed);
    }
    fn wanted(&self, settings: &Settings) -> Reduction {
        if !SCALES {
            return Reduction::default();
        }
        let percent = if diagnostics::compares_half_output() { 50 } else { settings.output_resolution };
        Reduction::new(self.0.load(Relaxed), percent)
    }
}
fn native_units(scale: f32) -> u32 {
    if scale > 0.0 { ((scale * 4096.0 + 0.5) as u32).clamp(1, 4096) } else { 0 }
}

/// How much smaller than the display the images are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reduction {
    /// In 1/4096. 0 where the share of the output resolution is as small or smaller, or the screens are as large as the
    /// display.
    native: u32,
    percent: u32,
}
impl Default for Reduction {
    fn default() -> Self {
        Self { native: 0, percent: 100 }
    }
}
impl Reduction {
    fn new(native: u32, percent: u32) -> Self {
        if native != 0 && native * 100 < percent * 4096 {
            Self { native, percent: 100 }
        } else {
            Self { native: 0, percent }
        }
    }
    fn is_reduced(self) -> bool {
        self.percent < 100 || self.native != 0
    }
    /// Whether images made for `self` do not do for `wanted`.
    fn is_outdated(self, wanted: Self) -> bool {
        if (self.native == 0) != (wanted.native == 0) {
            return true;
        }
        if wanted.native != 0 {
            // Not for every small change, such as one of the layout by a pixel.
            return wanted.native * 50 > self.native * 51 || wanted.native * 51 < self.native * 50;
        }
        self.percent != wanted.percent
    }
    fn apply(self, size: u32, lowest: u32, highest: u32) -> u32 {
        let reduced = if self.native != 0 {
            // As large as the screens are in the game's own pixels.
            ((u64::from(size) * u64::from(self.native) + 2048) / 4096) as u32
        } else if self.percent < 100 {
            size * self.percent / 100
        } else {
            return size;
        };
        (reduced & !1).max(2).max(lowest).min(highest)
    }
}

/// What the speed limit and the settings say of how images are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mode {
    mode: vk::PresentModeKHR,
    vsync: bool,
    /// The speed limit chose the mode, and wanted images that do not wait for the display.
    by_speed: Option<bool>,
}
impl Mode {
    fn choose(modes: &[vk::PresentModeKHR], settings: &Settings) -> Self {
        use vk::PresentModeKHR as Kind;
        let (immediate, mailbox) = (modes.contains(&Kind::IMMEDIATE), modes.contains(&Kind::MAILBOX));
        let vsync = settings.use_vsync;
        if !immediate && !mailbox {
            log::warn!(target: "Render.Vulkan", "Forcing Fifo present mode as no alternatives are available");
            return Self { mode: Kind::FIFO, vsync, by_speed: None };
        }
        if !vsync {
            // The least latency. There may be tearing.
            return Self { mode: if immediate { Kind::IMMEDIATE } else { Kind::MAILBOX }, vsync, by_speed: None };
        }
        // The speed limit picks the mode from here on: the swapchain is made anew when it changes across 100 % (turbo on or
        // off). One made at the normal speed shows an image at each refresh at most, which holds turbo to the display's rate,
        // 200 % on a 120 Hz display, whatever its limit.
        let unpaced = wants_unpaced(settings.frame_limit);
        let mode = match unpaced {
            false => Kind::FIFO,
            true if mailbox => Kind::MAILBOX,
            true => {
                log::warn!(
                    target: "Render.Vulkan",
                    "Vsync enabled while frame limiting and no mailbox support, expect tearing"
                );
                Kind::IMMEDIATE
            }
        };
        Self { mode, vsync, by_speed: Some(unpaced) }
    }
    fn is_outdated(self, settings: &Settings) -> bool {
        self.vsync != settings.use_vsync
            || self.by_speed.is_some_and(|unpaced| unpaced != wants_unpaced(settings.frame_limit))
    }
    fn name(self) -> &'static str {
        match self.mode {
            vk::PresentModeKHR::IMMEDIATE => "immediate",
            vk::PresentModeKHR::MAILBOX => "mailbox",
            vk::PresentModeKHR::FIFO => "fifo",
            vk::PresentModeKHR::FIFO_RELAXED => "fifo relaxed",
            _ => "other",
        }
    }
}
/// Whether a speed limit wants images shown without waiting for the display. 0 is no limit.
fn wants_unpaced(frame_limit: f64) -> bool {
    frame_limit > 100.0 || frame_limit == 0.0
}

/// What follows from what the surface can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Properties {
    /// As it is seen, before anything is turned or made smaller.
    window: vk::Extent2D,
    extent: vk::Extent2D,
    image_count: u32,
    transform: vk::SurfaceTransformFlagsKHR,
    pre_rotation: u32,
    alpha: vk::CompositeAlphaFlagsKHR,
}
impl Properties {
    /// `size`: of the window, for a surface that does not know its own. `queues_ahead`: images are given to the display
    /// before their time.
    fn new(can: &vk::SurfaceCapabilitiesKHR, size: vk::Extent2D, queues_ahead: bool, reduction: Reduction) -> Self {
        use vk::SurfaceTransformFlagsKHR as Transform;
        let (least, most) = (can.min_image_extent, can.max_image_extent);
        let mut extent = can.current_extent;
        if extent.width == u32::MAX {
            extent.width = size.width.min(most.width).max(least.width);
            extent.height = size.height.min(most.height).max(least.height);
        }
        let window = extent;

        // One in the background to work on. Images that are queued ahead of the refresh they are meant for need one more.
        let mut image_count = can.min_image_count + 1 + u32::from(queues_ahead);
        if can.max_image_count > 0 {
            image_count = image_count.min(can.max_image_count);
        }

        // Where the panel lies turned, the images are made the way it lies and what is drawn into them is turned instead, so
        // that the compositor need not turn them. Otherwise upright if possible.
        let pre_rotation = match can.current_transform {
            Transform::ROTATE_90 => 1,
            Transform::ROTATE_180 => 2,
            Transform::ROTATE_270 => 3,
            _ => 0,
        };
        let upright = pre_rotation == 0 && can.supported_transforms.contains(Transform::IDENTITY);
        if pre_rotation % 2 == 1 {
            // The size of the surface is given as it is seen, the images are as the panel lies.
            std::mem::swap(&mut extent.width, &mut extent.height);
        }
        // Android shows an image of another size than its surface's enlarged to that, where it can with the scaler of the
        // display's hardware.
        extent.width = reduction.apply(extent.width, least.width, most.width);
        extent.height = reduction.apply(extent.height, least.height, most.height);

        // Opaque is not supported everywhere.
        let opaque = can.supported_composite_alpha.contains(vk::CompositeAlphaFlagsKHR::OPAQUE);
        Self {
            window,
            extent,
            image_count,
            transform: if upright { Transform::IDENTITY } else { can.current_transform },
            pre_rotation,
            alpha: if opaque { vk::CompositeAlphaFlagsKHR::OPAQUE } else { vk::CompositeAlphaFlagsKHR::INHERIT },
        }
    }
}

/// What an attempt to get an image gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Acquired {
    Image(usize),
    /// None came free in that time.
    None,
    Trouble(Trouble),
}

/// The settings a swapchain was made for.
#[derive(Clone, Copy)]
struct MadeFor {
    mode: Mode,
    low_latency: bool,
    reduction: Reduction,
    size: Option<vk::Extent2D>,
}
struct Images {
    handle: vk::SwapchainKHR,
    images: Vec<vk::Image>,
    /// For copies into an image. Frames that are drawn into it bring semaphores of their own.
    acquired: Vec<vk::Semaphore>,
    ready: Vec<vk::Semaphore>,
    turn: usize,
    made_for: MadeFor,
    properties: Properties,
}

/// The images of a surface.
pub(super) struct Swapchain {
    device: Arc<Device>,
    api: khr::swapchain::Device,
    timing: Option<google::display_timing::Device>,
    format: vk::SurfaceFormatKHR,
    images: Option<Images>,
    surface: Option<Surface>,
}
/// What others may know of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Shown {
    pub window: vk::Extent2D,
    pub extent: vk::Extent2D,
    pub pre_rotation: u32,
    pub image_count: u32,
    /// The images are smaller than the display, which scales them up.
    pub reduced: bool,
    pub refresh_period: Duration,
    /// Every image is displayed, in the order presented.
    pub fifo: bool,
    /// The display can tell when images reached it.
    pub timed: bool,
    pub mode: &'static str,
}

impl Swapchain {
    /// Without images yet.
    pub fn new(device: &Arc<Device>, surface: Surface) -> Result<Self, vk::Result> {
        // SAFETY: a live surface.
        let formats = unsafe { surface.api.get_physical_device_surface_formats(device.physical, surface.handle) }?;
        let format = choose_format(&formats).ok_or_else(|| {
            log::error!(target: "Render.Vulkan", "Unable to find required swapchain format!");
            vk::Result::ERROR_FORMAT_NOT_SUPPORTED
        })?;
        let timed = device.features.display_timing;
        Ok(Self {
            device: device.clone(),
            api: khr::swapchain::Device::new(&device.instance, &device.raw),
            timing: timed.then(|| google::display_timing::Device::new(&device.instance, &device.raw)),
            format,
            images: None,
            surface: Some(surface),
        })
    }
    pub fn format(&self) -> vk::Format {
        self.format.format
    }
    pub fn has_surface(&self) -> bool {
        self.surface.is_some()
    }
    pub fn set_surface(&mut self, surface: Option<Surface>) {
        assert!(self.images.is_none(), "images are on it");
        self.surface = surface;
    }
    pub fn window(&self) -> Option<NonNull<std::ffi::c_void>> {
        self.surface.as_ref().map(|surface| surface.window.handle())
    }

    /// Makes the images. Those there were must be gone. `size`: of the window as the host says, if it did.
    pub fn create(&mut self, size: Option<vk::Extent2D>, scale: &Scale, settings: &Settings) -> Result<Shown, Trouble> {
        assert!(self.images.is_none(), "the old images are still there");
        let Some(surface) = &self.surface else { return Err(Trouble::Lost) };
        let lost = |error| {
            log::error!(target: "Render.Vulkan", "Surface lost during swapchain creation: {error}");
            Trouble::of(error, "The surface of a window does not answer")
        };
        let physical = self.device.physical;
        // SAFETY: queries of a live surface.
        let (modes, can) = unsafe {
            let modes = surface.api.get_physical_device_surface_present_modes(physical, surface.handle);
            let can = surface.api.get_physical_device_surface_capabilities(physical, surface.handle);
            (modes.map_err(lost)?, can.map_err(lost)?)
        };
        let mode = Mode::choose(&modes, settings);
        let fifo = mode.mode == vk::PresentModeKHR::FIFO;
        let low_latency = settings.low_latency_pacing();
        let reduction = scale.wanted(settings);
        let queues_ahead = fifo && self.timing.is_some() && !low_latency;
        let properties = Properties::new(&can, size.unwrap_or_default(), queues_ahead, reduction);
        let extent = properties.extent;
        if extent.width == 0 || extent.height == 0 {
            return Err(Trouble::NotNow);
        }
        log::info!(
            target: "Render.Vulkan",
            "Swapchain: the surface is {}x{} and its transform {:?}; images of {}x{}, what is drawn into them turned by {} \
             degrees",
            can.current_extent.width, can.current_extent.height, can.current_transform, extent.width, extent.height,
            properties.pre_rotation * 90
        );

        // Both queues are of one family, so the images belong to it alone.
        let info = vk::SwapchainCreateInfoKHR::default()
            .surface(surface.handle)
            .min_image_count(properties.image_count)
            .image_format(self.format.format)
            .image_color_space(self.format.color_space)
            .image_extent(extent)
            .image_array_layers(1)
            .image_usage(
                vk::ImageUsageFlags::COLOR_ATTACHMENT
                    | vk::ImageUsageFlags::TRANSFER_SRC
                    | vk::ImageUsageFlags::TRANSFER_DST,
            )
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(properties.transform)
            .composite_alpha(properties.alpha)
            .present_mode(mode.mode)
            .clipped(true);
        // SAFETY: as the surface allows, and there is no other swapchain on it.
        let (handle, images) = unsafe {
            let handle = self.api.create_swapchain(&info, None).map_err(|error| match error {
                // Another program has the window, or it changed its size since it was asked.
                vk::Result::ERROR_NATIVE_WINDOW_IN_USE_KHR | vk::Result::ERROR_INITIALIZATION_FAILED => {
                    log::error!(target: "Render.Vulkan", "No swapchain for now: {error}");
                    Trouble::NotNow
                }
                _ => lost(error),
            })?;
            let images = self.api.get_swapchain_images(handle);
            (handle, images.unwrap_or_else(|error| fatal("The swapchain has no images", error)))
        };
        let refresh_period = self.timing.as_ref().map_or(Duration::ZERO, |timing| {
            // SAFETY: a live swapchain.
            let cycle = unsafe { timing.get_refresh_cycle_duration(handle) };
            Duration::from_nanos(cycle.map_or(0, |cycle| cycle.refresh_duration))
        });
        let semaphores = |what: &str| -> Vec<vk::Semaphore> {
            (0..images.len())
                .map(|at| new_semaphore(&self.device, &format!("Swapchain Semaphore: {what} {at}")))
                .collect()
        };
        let (acquired, ready) = (semaphores("image_acquired"), semaphores("present_ready"));
        for (at, image) in images.iter().enumerate() {
            self.device.set_name(*image, &format!("Swapchain Image {at}"));
        }
        log::info!(
            target: "Render.Vulkan",
            "Swapchain with {} images, present mode {}, refresh period {} ns",
            images.len(), mode.name(), refresh_period.as_nanos()
        );
        let shown = Shown {
            window: properties.window,
            extent,
            pre_rotation: properties.pre_rotation,
            image_count: images.len() as u32,
            reduced: reduction.is_reduced(),
            refresh_period,
            fifo,
            timed: self.timing.is_some(),
            mode: mode.name(),
        };
        // A host that did not say how large the window is means the size it has.
        let made_for = MadeFor { mode, low_latency, reduction, size: Some(size.unwrap_or(properties.window)) };
        self.images = Some(Images { handle, images, acquired, ready, turn: 0, made_for, properties });
        Ok(shown)
    }
    /// Nothing may use the images any more.
    pub fn destroy(&mut self) {
        let Some(images) = self.images.take() else { return };
        // SAFETY: promised by the caller.
        unsafe {
            self.api.destroy_swapchain(images.handle, None);
            images.acquired.into_iter().chain(images.ready).for_each(|at| self.device.raw.destroy_semaphore(at, None));
        }
    }

    /// Whether it was made for another size, speed limit or output resolution than there is now.
    pub fn is_outdated(&self, size: Option<vk::Extent2D>, scale: &Scale, settings: &Settings) -> bool {
        self.images.as_ref().is_some_and(|images| {
            let MadeFor { mode, low_latency, reduction, size: made_for } = images.made_for;
            mode.is_outdated(settings)
                || low_latency != settings.low_latency_pacing()
                || reduction.is_outdated(scale.wanted(settings))
                || (size.is_some() && size != made_for)
        })
    }
    pub fn images(&self) -> &[vk::Image] {
        self.images.as_ref().map_or(&[], |images| &images.images)
    }
    pub fn extent(&self) -> vk::Extent2D {
        self.images.as_ref().map_or_else(Default::default, |images| images.properties.extent)
    }
    pub fn pre_rotation(&self) -> u32 {
        self.images.as_ref().map_or(0, |images| images.properties.pre_rotation)
    }

    /// Gets an image, which is free to be drawn into once the semaphore is signalled.
    pub fn acquire(&self, semaphore: vk::Semaphore, patience: Duration) -> Acquired {
        let Some(images) = &self.images else { return Acquired::Trouble(Trouble::Outdated) };
        let _trace = trace("vkAcquireNextImageKHR");
        // SAFETY: nothing waits for the semaphore and it is not signalled.
        let got = unsafe {
            self.api.acquire_next_image(images.handle, patience.as_nanos() as u64, semaphore, vk::Fence::null())
        };
        match got {
            // One that only suits the display less well is an image too.
            Ok((image, _)) => Acquired::Image(image as usize),
            Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => Acquired::None,
            Err(error) => Acquired::Trouble(Trouble::of_acquire(error)),
        }
    }
    /// The semaphore for the next `acquire` of an image that is copied into.
    pub fn acquired(&self) -> vk::Semaphore {
        self.images.as_ref().map_or(vk::Semaphore::null(), |images| images.acquired[images.turn])
    }
    /// After such an image was presented.
    pub fn next_turn(&mut self) {
        if let Some(images) = &mut self.images {
            images.turn = (images.turn + 1) % images.acquired.len();
        }
    }
    /// The one for the copy into that image to signal.
    pub fn ready(&self, image: usize) -> vk::Semaphore {
        self.images.as_ref().map_or(vk::Semaphore::null(), |images| images.ready[image])
    }

    /// Shows the image once `ready` is signalled. A `present_id` other than 0 asks the display, where it can tell, when the
    /// image reached it: see [`Self::take_timings`]. `desired_ns` other than 0 is the time to show it at, instead of as soon
    /// as possible. The caller holds the lock of the queue.
    pub fn present(&self, image: usize, ready: vk::Semaphore, present_id: u32, desired_ns: u64) -> Result<(), Trouble> {
        let Some(images) = &self.images else { return Err(Trouble::Outdated) };
        let times = [vk::PresentTimeGOOGLE { present_id, desired_present_time: desired_ns }];
        let mut times = vk::PresentTimesInfoGOOGLE::default().times(&times);
        let (ready, swapchains, indices) = ([ready], [images.handle], [image as u32]);
        let mut info =
            vk::PresentInfoKHR::default().wait_semaphores(&ready).swapchains(&swapchains).image_indices(&indices);
        if present_id != 0 && self.timing.is_some() {
            info = info.push_next(&mut times);
        }
        let _trace = trace("vkQueuePresentKHR");
        // SAFETY: the image was acquired and what signals the semaphore is submitted.
        match unsafe { self.api.queue_present(self.device.present.1, &info) } {
            Ok(_) => Ok(()),
            Err(error) => Err(Trouble::of(error, "Swapchain presentation failed")),
        }
    }
    /// When the display showed images that were presented with an id, for those it has not reported yet.
    pub fn take_timings(&self) -> Vec<vk::PastPresentationTimingGOOGLE> {
        let (Some(timing), Some(images)) = (&self.timing, &self.images) else { return Vec::new() };
        // SAFETY: a live swapchain.
        unsafe { timing.get_past_presentation_timing(images.handle) }.unwrap_or_default()
    }
}
impl Drop for Swapchain {
    fn drop(&mut self) {
        self.destroy();
    }
}

pub(super) fn new_semaphore(device: &Device, name: &str) -> vk::Semaphore {
    // SAFETY: a plain semaphore.
    let semaphore = unsafe { device.raw.create_semaphore(&Default::default(), None) };
    let semaphore = semaphore.unwrap_or_else(|error| fatal("No semaphore", error));
    device.set_name(semaphore, name);
    semaphore
}

fn choose_format(offered: &[vk::SurfaceFormatKHR]) -> Option<vk::SurfaceFormatKHR> {
    // A single undefined one: the device does not care.
    if offered.first()?.format == vk::Format::UNDEFINED {
        return Some(vk::SurfaceFormatKHR {
            format: vk::Format::R8G8B8A8_UNORM,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        });
    }
    let fits =
        |offer: &&vk::SurfaceFormatKHR| matches!(offer.format, vk::Format::R8G8B8A8_UNORM | vk::Format::B8G8R8A8_UNORM);
    offered.iter().find(fits).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use vk::PresentModeKHR as Kind;

    fn settings(use_vsync: bool, frame_limit: f64) -> Settings {
        Settings { use_vsync, frame_limit, ..Default::default() }
    }
    fn size(width: u32, height: u32) -> vk::Extent2D {
        vk::Extent2D { width, height }
    }
    fn surface() -> vk::SurfaceCapabilitiesKHR {
        vk::SurfaceCapabilitiesKHR {
            min_image_count: 3,
            max_image_count: 0,
            current_extent: size(1920, 1080),
            min_image_extent: size(1, 1),
            max_image_extent: size(4096, 4096),
            max_image_array_layers: 1,
            supported_transforms: vk::SurfaceTransformFlagsKHR::IDENTITY,
            current_transform: vk::SurfaceTransformFlagsKHR::IDENTITY,
            supported_composite_alpha: vk::CompositeAlphaFlagsKHR::OPAQUE,
            supported_usage_flags: vk::ImageUsageFlags::COLOR_ATTACHMENT,
        }
    }

    #[test]
    fn the_mode_follows_the_settings() {
        let all = [Kind::FIFO, Kind::MAILBOX, Kind::IMMEDIATE];
        let no_mailbox = [Kind::FIFO, Kind::IMMEDIATE];
        for (modes, vsync, limit, expected) in [
            (&all[..], true, 100.0, Kind::FIFO),
            (&all, true, 50.0, Kind::FIFO),
            (&all, true, 200.0, Kind::MAILBOX),
            (&all, true, 0.0, Kind::MAILBOX),
            (&all, false, 100.0, Kind::IMMEDIATE),
            (&all[..2], false, 100.0, Kind::MAILBOX),
            (&no_mailbox, true, 200.0, Kind::IMMEDIATE),
            (&all[..1], false, 200.0, Kind::FIFO),
        ] {
            assert_eq!(Mode::choose(modes, &settings(vsync, limit)).mode, expected, "{modes:?} {vsync} {limit}");
        }
        let normal = Mode::choose(&all, &settings(true, 100.0));
        assert!(!normal.is_outdated(&settings(true, 80.0)));
        assert!(normal.is_outdated(&settings(true, 150.0)) && normal.is_outdated(&settings(false, 100.0)));
        // There is nothing else to choose.
        assert!(!Mode::choose(&all[..1], &settings(true, 100.0)).is_outdated(&settings(true, 0.0)));
    }
    #[test]
    fn how_much_smaller_the_images_are() {
        assert_eq!([0.0, -1.0, f32::NAN, 0.25, 1.0, 7.0].map(native_units), [0, 0, 0, 1024, 4096, 4096]);
        let reduce = |native, percent, size| Reduction::new(native, percent).apply(size, 1, 4096);
        assert_eq!(reduce(0, 100, 1081), 1081);
        assert_eq!(reduce(0, 50, 1081), 540);
        assert_eq!(reduce(0, 75, 1083), 812);
        assert_eq!(reduce(1024, 100, 1080), 270);
        // The smaller of the two wins.
        assert_eq!(reduce(1024, 25, 1080), 270);
        assert_eq!(reduce(2048, 25, 1080), 270);
        assert_eq!(reduce(4096, 100, 1081), 1081);
        assert_eq!(Reduction::new(0, 50).apply(100, 80, 4096), 80);

        let outdated = |a: (u32, u32), b: (u32, u32)| Reduction::new(a.0, a.1).is_outdated(Reduction::new(b.0, b.1));
        assert!(!outdated((0, 50), (0, 50)) && outdated((0, 50), (0, 75)));
        assert!(outdated((1000, 100), (0, 100)) && outdated((0, 100), (1000, 100)));
        assert!(!outdated((1000, 100), (1020, 100)) && outdated((1000, 100), (1021, 100)));
        assert!(!outdated((1000, 100), (981, 100)) && outdated((1000, 100), (980, 100)));
    }
    #[test]
    fn images_lie_as_the_panel_does() {
        let new =
            |can: &vk::SurfaceCapabilitiesKHR, ahead| Properties::new(can, size(640, 480), ahead, Reduction::default());
        let plain = new(&surface(), false);
        assert_eq!((plain.extent, plain.image_count, plain.pre_rotation), (size(1920, 1080), 4, 0));
        assert_eq!(new(&surface(), true).image_count, 5);
        assert_eq!(new(&vk::SurfaceCapabilitiesKHR { max_image_count: 4, ..surface() }, true).image_count, 4);
        for (transform, quarters, extent) in [
            (vk::SurfaceTransformFlagsKHR::ROTATE_90, 1, size(1080, 1920)),
            (vk::SurfaceTransformFlagsKHR::ROTATE_180, 2, size(1920, 1080)),
            (vk::SurfaceTransformFlagsKHR::ROTATE_270, 3, size(1080, 1920)),
        ] {
            let turned = new(&vk::SurfaceCapabilitiesKHR { current_transform: transform, ..surface() }, false);
            assert_eq!((turned.pre_rotation, turned.extent, turned.window), (quarters, extent, size(1920, 1080)));
            assert_eq!(turned.transform, transform);
        }
        let mirrored = vk::SurfaceTransformFlagsKHR::HORIZONTAL_MIRROR;
        let mirrored = new(&vk::SurfaceCapabilitiesKHR { current_transform: mirrored, ..surface() }, false);
        assert_eq!((mirrored.pre_rotation, mirrored.transform), (0, vk::SurfaceTransformFlagsKHR::IDENTITY));
        // One that has the size of what is shown on it.
        let unknown = vk::SurfaceCapabilitiesKHR {
            current_extent: size(u32::MAX, u32::MAX),
            max_image_extent: size(600, 4096),
            supported_composite_alpha: vk::CompositeAlphaFlagsKHR::INHERIT,
            ..surface()
        };
        let unknown = new(&unknown, false);
        assert_eq!((unknown.extent, unknown.alpha), (size(600, 480), vk::CompositeAlphaFlagsKHR::INHERIT));
    }
    #[test]
    fn a_window_that_goes_away_does_not_end_the_program() {
        assert_eq!(Trouble::of_acquire(vk::Result::ERROR_OUT_OF_DATE_KHR), Trouble::Outdated);
        for error in
            [vk::Result::ERROR_SURFACE_LOST_KHR, vk::Result::ERROR_UNKNOWN, vk::Result::ERROR_OUT_OF_HOST_MEMORY]
        {
            assert_eq!(Trouble::of_acquire(error), Trouble::Lost, "{error:?}");
        }
    }
    #[test]
    fn the_format_is_one_we_can_draw() {
        let offer = |format| vk::SurfaceFormatKHR { format, color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR };
        let choose = |formats: &[vk::Format]| {
            choose_format(&formats.iter().map(|&format| offer(format)).collect::<Vec<_>>()).map(|chosen| chosen.format)
        };
        let (rgba, bgra) = (vk::Format::R8G8B8A8_UNORM, vk::Format::B8G8R8A8_UNORM);
        assert_eq!(choose(&[vk::Format::UNDEFINED]), Some(rgba));
        assert_eq!(choose(&[vk::Format::R8G8B8A8_SRGB, bgra, rgba]), Some(bgra));
        assert_eq!((choose(&[vk::Format::R5G6B5_UNORM_PACK16]), choose(&[])), (None, None));
    }
}
