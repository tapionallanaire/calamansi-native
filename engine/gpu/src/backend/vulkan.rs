//! Vulkan presentation backend

use std::ffi::CStr;
use std::mem::ManuallyDrop;
use std::sync::Arc;

use ash::vk;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

use super::framegen::{self, FrameGen, FrameGenOptions};
use super::vulkan_overlay::OverlayPainter;
use super::{part_of, place_configured, GpuScreen, Panel, Overlay, PresentError, Presenter, ScreenFilter, ScreenImage, ScreenLayout, ScreenOrientation, Shown, Stereo, StereoMode, Viewport};
use crate::raster::hardware::{can_render, render_device};
use crate::SharedDevice;

const VERTEX_SPIRV: &[u8] = include_bytes!("../../shaders/present.vert.spv");
const FRAGMENT_SPIRV: &[u8] = include_bytes!("../../shaders/present.frag.spv");
const STEREO_FRAGMENT_SPIRV: &[u8] = include_bytes!("../../shaders/present_stereo.frag.spv");
const PANEL_FRAGMENT_SPIRV: &[u8] = include_bytes!("../../shaders/present_panel.frag.spv");

/// byte offset of the vertex shader's push constants
const VERT_CONSTANTS_OFFSET: u32 = 0;

/// byte offset of the fragment shader's push constants
const FRAG_CONSTANTS_OFFSET: u32 = 16;

/// the bytes of push constants the fragment shader reads
/// where the screen lies in its image, the bounds its samples stay inside and the filter,
/// and for 3D how the eyes show plus the right eye's place in its image
const CONSTANTS: u32 = 36;
const STEREO_CONSTANTS: u32 = 80;
/// a panel's: the screen's, then its veil.
const PANEL_CONSTANTS: u32 = CONSTANTS + 4;

/// how many frames may be recorded b4 waiting on the oldest
const FRAMES_IN_FLIGHT: usize = 2;

/// where presents spend the host's time, for the benchmark line: nanoseconds waiting for the
/// frame's fence, in acquire, in queue submit and in queue present, then how many presents.
pub static PRESENT_NS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// the present timings since the last call, in ms per present, and how many presents.
pub fn take_present_stats() -> ([f64; 4], u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let count = PRESENT_NS[4].swap(0, Relaxed);
    let per = |i: usize| PRESENT_NS[i].swap(0, Relaxed) as f64 / 1e6 / count.max(1) as f64;
    ([per(0), per(1), per(2), per(3)], count)
}

fn note_present(part: usize, since: std::time::Instant) {
    PRESENT_NS[part].fetch_add(since.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
}

fn presentation_transform(capabilities: &vk::SurfaceCapabilitiesKHR) -> vk::SurfaceTransformFlagsKHR {
    // We draw in window coordinates, so the compositor must handle panel rotation.
    // shortcut: this can cost a composition pass; use pre-rotation only with matching geometry.
    if capabilities.supported_transforms.contains(vk::SurfaceTransformFlagsKHR::IDENTITY) {
        vk::SurfaceTransformFlagsKHR::IDENTITY
    } else {
        capabilities.current_transform
    }
}

#[cfg(test)]
mod rotation_tests {
    use super::*;

    #[test]
    fn window_coordinates_leave_panel_rotation_to_compositor() {
        for rotation in [
            vk::SurfaceTransformFlagsKHR::IDENTITY,
            vk::SurfaceTransformFlagsKHR::ROTATE_90,
            vk::SurfaceTransformFlagsKHR::ROTATE_180,
            vk::SurfaceTransformFlagsKHR::ROTATE_270,
        ] {
            let capabilities = vk::SurfaceCapabilitiesKHR::default()
                .supported_transforms(vk::SurfaceTransformFlagsKHR::IDENTITY | rotation)
                .current_transform(rotation);
            assert!(presentation_transform(&capabilities) == vk::SurfaceTransformFlagsKHR::IDENTITY);
        }
    }

    #[test]
    fn does_not_request_an_unsupported_transform() {
        let capabilities = vk::SurfaceCapabilitiesKHR::default()
            .supported_transforms(vk::SurfaceTransformFlagsKHR::INHERIT)
            .current_transform(vk::SurfaceTransformFlagsKHR::INHERIT);
        assert!(presentation_transform(&capabilities) == vk::SurfaceTransformFlagsKHR::INHERIT);
    }
}

/// a whole image, as the area of it a screen takes and the bounds its samples stay inside, for the fragment shader
const WHOLE: [f32; 8] = [0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0];

/// what a screen is drawn from in a frame
#[derive(Clone, Copy)]
enum Source {
    Nothing,
    /// the presenter's own image it uploads pixels to
    Own,
    /// one of the renderer's images, on the device they share
    Gpu(GpuScreen),
}

pub(super) fn fail(message: impl Into<String>) -> PresentError {
    PresentError::Backend(message.into())
}

pub(super) fn vk_fail(context: &str) -> impl Fn(vk::Result) -> PresentError + '_ {
    move |error| PresentError::Backend(format!("{context}: {error}"))
}

/// everything that belongs to one emulated screen
struct Screen {
    width: u32,
    height: u32,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    staging: vk::Buffer,
    staging_memory: vk::DeviceMemory,
    staging_mapping: *mut u8,
    staging_size: vk::DeviceSize,
    descriptor: vk::DescriptorSet,
    /// false till the image got transitioned out of UNDEFINED
    initialized: bool,
    /// set when new pixels were written into the staging buffer this frame
    dirty: bool,
    /// the image holds what the screen showed last, not one of the renderer's
    showing: bool,
}

/// secondary swapchain for dual-screen Android handhelds (e.g. AYN Thor bottom display)
struct SecondOutput {
    surface: vk::SurfaceKHR,
    swapchain: vk::SwapchainKHR,
    surface_format: vk::SurfaceFormatKHR,
    extent: vk::Extent2D,
    render_pass: vk::RenderPass,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    stereo_pipeline_layout: vk::PipelineLayout,
    stereo_pipeline: vk::Pipeline,
    image_views: Vec<vk::ImageView>,
    framebuffers: Vec<vk::Framebuffer>,
    image_available: Vec<vk::Semaphore>,
    render_finished: Vec<vk::Semaphore>,
    window: (u32, u32),
    stale: bool,
}

/// wrapper around a raw Android `ANativeWindow*` implementing raw-window-handle 0.6
struct AndroidWindowRef(*mut std::ffi::c_void);

impl HasDisplayHandle for AndroidWindowRef {
    fn display_handle(&self) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        let raw = raw_window_handle::RawDisplayHandle::Android(raw_window_handle::AndroidDisplayHandle::new());
        // safe: AndroidDisplayHandle is a zero-sized marker
        Ok(unsafe { raw_window_handle::DisplayHandle::borrow_raw(raw) })
    }
}

impl HasWindowHandle for AndroidWindowRef {
    fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let ptr = std::ptr::NonNull::new(self.0).ok_or(raw_window_handle::HandleError::Unavailable)?;
        let raw = raw_window_handle::RawWindowHandle::AndroidNdk(raw_window_handle::AndroidNdkWindowHandle::new(ptr));
        // safe: caller guarantees ANativeWindow* stays alive for surface creation
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(raw) })
    }
}

pub struct VulkanPresenter {
    _entry: ash::Entry,
    instance: ash::Instance,
    surface_instance: ash::khr::surface::Instance,
    surface: vk::SurfaceKHR,

    physical_device: vk::PhysicalDevice,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    device: ash::Device,
    queue_family: u32,
    queue: vk::Queue,

    swapchain_device: ash::khr::swapchain::Device,
    swapchain: vk::SwapchainKHR,
    surface_format: vk::SurfaceFormatKHR,
    extent: vk::Extent2D,
    image_views: Vec<vk::ImageView>,
    framebuffers: Vec<vk::Framebuffer>,

    render_pass: vk::RenderPass,
    descriptor_layout: vk::DescriptorSetLayout,
    descriptor_pool: vk::DescriptorPool,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    /// what draws the top screen's two pictures in one, for 3D in red and cyan or on alternate rows, w/ a set per frame in flight
    stereo_layout: vk::DescriptorSetLayout,
    stereo_pipeline_layout: vk::PipelineLayout,
    stereo_pipeline: vk::Pipeline,
    stereo_sets: Vec<vk::DescriptorSet>,
    /// what draws a panel, a piece of a screen blended by its premultiplied alpha.
    panel_pipeline_layout: vk::PipelineLayout,
    panel_pipeline: vk::Pipeline,
    sampler: vk::Sampler,
    /// a set per frame in flight and screen, pointed at the renderer's images when screens get drawn straight from them
    gpu_sets: Vec<[vk::DescriptorSet; 3]>,
    /// the device and instance, when the renderer draws on them too, they go w/ the last of the two instead of w/ this
    shared: Option<Arc<SharedDevice>>,
    /// does a present wait for the display, like FIFO does
    waits: bool,
    /// FIFO wanted: the display's vsync, not a timer, paces the frames.
    vsync: bool,
    /// under FIFO, the fewest images the surface allows rather than one more, so fewer
    /// finished frames wait for the display.
    short_queue: bool,
    /// swapchain images beyond the usual count (development switch).
    extra_images: u32,
    /// the transform differs from the panel's on purpose (see presentation_transform),
    /// which Android reports as suboptimal on every present: that alone is no reason to rebuild.
    rotated: bool,

    command_pool: vk::CommandPool,
    command_buffers: Vec<vk::CommandBuffer>,
    image_available: Vec<vk::Semaphore>,
    render_finished: Vec<vk::Semaphore>,
    in_flight: Vec<vk::Fence>,
    frame: usize,

    /// the top screen, the bottom one and the top one's picture for the
    /// right eye
    screens: [Screen; 3],
    /// what's drawn over the screens, none only while being dropped
    overlay: Option<OverlayPainter>,
    window: (u32, u32),
    arrangement: ScreenLayout,
    orientation: ScreenOrientation,
    top_width: f32,
    filter: ScreenFilter,
    integer: bool,
    stereo: Stereo,
    stretch: bool,
    second_stretch: bool,
    swap_screens: bool,
    /// the bottom screen at the window's bottom edge (`dock_bottom`)
    dock_bottom: bool,
    /// the screens at a portrait window's top edge (`dock_top`)
    dock_top: bool,
    /// pieces of the bottom screen drawn over the top one.
    panels: Vec<Panel>,
    /// set when the swapchain no longer matches the window
    stale: bool,
    /// optional second display swapchain (e.g. AYN Thor bottom screen)
    second: Option<SecondOutput>,
    /// why the second display's surface can no longer be presented to, till taken
    second_error: Option<String>,
    /// the last present left the second display out, it had no image free or is being made again
    second_missed: bool,
    /// swap top and bottom screens across the two displays, swap_screens swaps their places on one
    swap_displays: bool,
    /// frame generation wanted for now, and the graph once the first picture gave its size.
    frame_generation: Option<FrameGenOptions>,
    framegen: Option<FrameGen>,
    framegen_failed: bool,
    last_pictures: u32,
}

impl VulkanPresenter {
    /// create a presenter directly from an Android `ANativeWindow*`
    pub fn from_android_window(
        window: *mut std::ffi::c_void,
        size: (u32, u32),
    ) -> Result<VulkanPresenter, PresentError> {
        let handle = AndroidWindowRef(window);
        Self::new(&handle, size)
    }

    /// replace the primary Android `ANativeWindow*` without tearing down the shared Vulkan device (null only detaches)
    pub fn replace_android_window(
        &mut self,
        window: *mut std::ffi::c_void,
        size: (u32, u32),
    ) -> Result<(), PresentError> {
        self.detach_surface();
        if window.is_null() || size.0 == 0 || size.1 == 0 {
            return Ok(());
        }
        self.attach_surface(&AndroidWindowRef(window), size)?;
        self.build_swapchain()
    }

    /// attach or detach the secondary Android `ANativeWindow*` (null detaches)
    pub fn set_second_android_window(
        &mut self,
        window: *mut std::ffi::c_void,
        size: (u32, u32),
    ) -> Result<(), PresentError> {
        unsafe { self.device.device_wait_idle() }.map_err(vk_fail("waiting for idle"))?;
        if let Some(old) = self.second.take() {
            self.destroy_second_output(old);
        }
        if window.is_null() || size.0 == 0 || size.1 == 0 {
            return Ok(());
        }
        self.second_error = None;
        let handle = AndroidWindowRef(window);
        let display = handle.display_handle().map_err(|e| fail(format!("no display handle: {e}")))?;
        let win_h = handle.window_handle().map_err(|e| fail(format!("no window handle: {e}")))?;
        let surface = unsafe {
            ash_window::create_surface(
                &self._entry,
                &self.instance,
                display.as_raw(),
                win_h.as_raw(),
                None,
            )
        }
        .map_err(vk_fail("creating secondary android surface"))?;
        let supported = unsafe {
            self.surface_instance.get_physical_device_surface_support(
                self.physical_device,
                self.queue_family,
                surface,
            )
        }
        .unwrap_or(false);
        if !supported {
            unsafe { self.surface_instance.destroy_surface(surface, None) };
            return Err(fail("secondary display surface not supported on graphics queue"));
        }
        // a window takes one surface, so one that is no use goes, or the next try finds the window taken
        let surface_format = choose_format(&self.surface_instance, self.physical_device, surface)
            .inspect_err(|_| unsafe { self.surface_instance.destroy_surface(surface, None) })?;
        let render_pass = create_render_pass(&self.device, surface_format.format)?;
        let (pipeline_layout, pipeline) = create_pipeline(
            &self.device,
            render_pass,
            self.descriptor_layout,
            FRAGMENT_SPIRV,
            CONSTANTS,
            false,
        )?;
        let (stereo_pipeline_layout, stereo_pipeline) =
            create_pipeline(&self.device, render_pass, self.stereo_layout, STEREO_FRAGMENT_SPIRV, STEREO_CONSTANTS, false)?;
        let mut image_available = Vec::with_capacity(FRAMES_IN_FLIGHT);
        let mut render_finished = Vec::with_capacity(FRAMES_IN_FLIGHT);
        let sem_info = vk::SemaphoreCreateInfo::default();
        for _ in 0..FRAMES_IN_FLIGHT {
            image_available.push(
                unsafe { self.device.create_semaphore(&sem_info, None) }
                    .map_err(vk_fail("creating secondary acquire semaphore"))?,
            );
            render_finished.push(
                unsafe { self.device.create_semaphore(&sem_info, None) }
                    .map_err(vk_fail("creating secondary render semaphore"))?,
            );
        }
        let mut sec = SecondOutput {
            surface,
            swapchain: vk::SwapchainKHR::null(),
            surface_format,
            extent: vk::Extent2D { width: size.0, height: size.1 },
            render_pass,
            pipeline_layout,
            pipeline,
            stereo_pipeline_layout,
            stereo_pipeline,
            image_views: Vec::new(),
            framebuffers: Vec::new(),
            image_available,
            render_finished,
            window: size,
            stale: false,
        };
        if let Err(error) = self.build_second_swapchain(&mut sec) {
            self.destroy_second_output(sec);
            return Err(error);
        }
        self.second = Some(sec);
        log::info!("attached secondary Vulkan display ({}x{})", size.0, size.1);
        Ok(())
    }

    /// which display shows which screen, while there are two
    pub fn set_swap_screens(&mut self, swap: bool) {
        self.swap_displays = swap;
    }

    /// the size of the pictures shown in the window, which the overlay's pixels count from.
    pub fn window_size(&self) -> (u32, u32) {
        (self.extent.width, self.extent.height)
    }

    /// whether the second display's picture fills it, apart from the first one's (set_geometry)
    pub fn set_second_stretch(&mut self, stretch: bool) {
        self.second_stretch = stretch;
    }

    pub fn has_second_display(&self) -> bool {
        self.second.is_some()
    }

    /// why the second display's surface failed since the last call (surface lost, say), none while it
    /// is fine. the main window's present goes on either way, and only a new surface brings it back.
    pub fn take_second_error(&mut self) -> Option<String> {
        self.second_error.take()
    }

    /// did the last present leave the second display out, so its picture is still to be shown
    pub fn missed_second(&self) -> bool {
        self.second_missed
    }

    /// does the next present draw the top and the bottom screen anywhere
    pub fn shows(&self) -> [bool; 2] {
        if self.second.is_some() {
            return [true, true];
        }
        let places = place_configured(self.extent.width, self.extent.height, self.arrangement, self.orientation, self.top_width, self.integer, self.stereo, false, self.stretch, self.swap_screens);
        [
            places.iter().any(|(_, shown)| matches!(shown, Shown::Top | Shown::Both)),
            !self.panels.is_empty() || places.iter().any(|(_, shown)| *shown == Shown::Bottom),
        ]
    }

    fn build_second_swapchain(&self, sec: &mut SecondOutput) -> Result<(), PresentError> {
        let capabilities = unsafe {
            self.surface_instance
                .get_physical_device_surface_capabilities(self.physical_device, sec.surface)
        }
        .map_err(vk_fail("querying secondary surface capabilities"))?;
        let extent = if capabilities.current_extent.width == u32::MAX {
            vk::Extent2D {
                width: sec.window.0.clamp(capabilities.min_image_extent.width, capabilities.max_image_extent.width),
                height: sec.window.1.clamp(capabilities.min_image_extent.height, capabilities.max_image_extent.height),
            }
        } else {
            capabilities.current_extent
        };
        if extent.width == 0 || extent.height == 0 {
            sec.extent = extent;
            return Ok(());
        }
        let mut image_count = capabilities.min_image_count + 1;
        if capabilities.max_image_count > 0 && image_count > capabilities.max_image_count {
            image_count = capabilities.max_image_count;
        }
        let present_modes = unsafe {
            self.surface_instance
                .get_physical_device_surface_present_modes(self.physical_device, sec.surface)
        }
        .unwrap_or_default();
        // Never double-VSync on the secondary display: prefer MAILBOX or IMMEDIATE so only primary paces VSync!
        let present_mode = [vk::PresentModeKHR::MAILBOX, vk::PresentModeKHR::IMMEDIATE, vk::PresentModeKHR::FIFO]
            .into_iter()
            .find(|m| present_modes.contains(m))
            .unwrap_or(vk::PresentModeKHR::FIFO);
        let composite_alpha = if capabilities.supported_composite_alpha.contains(vk::CompositeAlphaFlagsKHR::OPAQUE) {
            vk::CompositeAlphaFlagsKHR::OPAQUE
        } else {
            vk::CompositeAlphaFlagsKHR::INHERIT
        };
        let old = sec.swapchain;
        let info = vk::SwapchainCreateInfoKHR::default()
            .surface(sec.surface)
            .min_image_count(image_count)
            .image_format(sec.surface_format.format)
            .image_color_space(sec.surface_format.color_space)
            .image_extent(extent)
            .image_array_layers(1)
            .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(presentation_transform(&capabilities))
            .composite_alpha(composite_alpha)
            .present_mode(present_mode)
            .clipped(true)
            .old_swapchain(old);
        let swapchain = unsafe { self.swapchain_device.create_swapchain(&info, None) }
            .map_err(vk_fail("creating secondary swapchain"))?;
        unsafe {
            for fb in sec.framebuffers.drain(..) {
                self.device.destroy_framebuffer(fb, None);
            }
            for view in sec.image_views.drain(..) {
                self.device.destroy_image_view(view, None);
            }
            if old != vk::SwapchainKHR::null() {
                self.swapchain_device.destroy_swapchain(old, None);
            }
        }
        sec.swapchain = swapchain;
        sec.extent = extent;
        let images = unsafe { self.swapchain_device.get_swapchain_images(swapchain) }
            .map_err(vk_fail("getting secondary swapchain images"))?;
        for image in images {
            let view = unsafe {
                self.device.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(sec.surface_format.format)
                        .subresource_range(
                            vk::ImageSubresourceRange::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .level_count(1)
                                .layer_count(1),
                        ),
                    None,
                )
            }
            .map_err(vk_fail("creating secondary image view"))?;
            let attachments = [view];
            let fb = unsafe {
                self.device.create_framebuffer(
                    &vk::FramebufferCreateInfo::default()
                        .render_pass(sec.render_pass)
                        .attachments(&attachments)
                        .width(extent.width)
                        .height(extent.height)
                        .layers(1),
                    None,
                )
            }
            .map_err(vk_fail("creating secondary framebuffer"))?;
            sec.image_views.push(view);
            sec.framebuffers.push(fb);
        }
        sec.stale = false;
        Ok(())
    }

    fn destroy_second_output(&self, mut sec: SecondOutput) {
        unsafe {
            for fb in sec.framebuffers.drain(..) {
                self.device.destroy_framebuffer(fb, None);
            }
            for view in sec.image_views.drain(..) {
                self.device.destroy_image_view(view, None);
            }
            if sec.swapchain != vk::SwapchainKHR::null() {
                self.swapchain_device.destroy_swapchain(sec.swapchain, None);
            }
            for s in sec.image_available.drain(..) {
                self.device.destroy_semaphore(s, None);
            }
            for s in sec.render_finished.drain(..) {
                self.device.destroy_semaphore(s, None);
            }
            self.device.destroy_pipeline(sec.pipeline, None);
            self.device.destroy_pipeline_layout(sec.pipeline_layout, None);
            self.device.destroy_pipeline(sec.stereo_pipeline, None);
            self.device.destroy_pipeline_layout(sec.stereo_pipeline_layout, None);
            self.device.destroy_render_pass(sec.render_pass, None);
            self.surface_instance.destroy_surface(sec.surface, None);
        }
    }

    /// what the main window shows, alone or next to a second display
    /// two displays keep a screen each even in a frame the second one had no image for
    fn primary_arrangement(&self) -> ScreenLayout {
        match (self.second.is_some(), self.swap_displays) {
            (true, true) => ScreenLayout::BottomOnly,
            (true, false) => ScreenLayout::TopOnly,
            (false, _) => self.arrangement,
        }
    }

    fn primary_places(&self, right: bool) -> Vec<(Viewport, Shown)> {
        // w/ a display per screen swap_displays says which shows which
        let split = self.second.is_some();
        let swap = self.swap_screens && !split;
        // the 3D goes with the top screen, to the display that shows it
        let stereo = if split && self.swap_displays { Stereo::default() } else { self.stereo };
        let mut places = place_configured(self.extent.width, self.extent.height, self.primary_arrangement(), self.orientation, self.top_width, self.integer, stereo, right, self.stretch, swap);
        if self.dock_bottom {
            super::dock_bottom(&mut places, self.extent.height);
        }
        if self.dock_top {
            super::dock_top(&mut places, self.extent.width, self.extent.height);
        }
        places
    }

    fn second_places(&self, extent: vk::Extent2D, right: bool) -> Vec<(Viewport, Shown)> {
        let arrangement = if self.swap_displays { ScreenLayout::TopOnly } else { ScreenLayout::BottomOnly };
        let stereo = if self.swap_displays { self.stereo } else { Stereo::default() };
        place_configured(extent.width, extent.height, arrangement, self.orientation, self.top_width, self.integer, stereo, right, self.second_stretch, false)
    }

    /// where the bottom screen goes: on the main window (0) or the second display (1), and its place there
    pub fn bottom_place(&self) -> Option<(usize, Viewport)> {
        let (slot, places) = match &self.second {
            Some(second) if !self.swap_displays => (1, self.second_places(second.extent, false)),
            _ => (0, self.primary_places(false)),
        };
        places.into_iter().find(|(_, shown)| *shown == Shown::Bottom).map(|(place, _)| (slot, place))
    }

    pub fn set_geometry(&mut self, stretch: bool, swap_screens: bool, dock_bottom: bool, dock_top: bool) {
        self.stretch = stretch;
        self.swap_screens = swap_screens;
        self.dock_bottom = dock_bottom;
        self.dock_top = dock_top;
    }

    pub fn new(
        window: &(impl HasDisplayHandle + HasWindowHandle),
        size: (u32, u32),
    ) -> Result<VulkanPresenter, PresentError> {
        let entry = crate::instance::entry()
            .map_err(|e| fail(format!("no Vulkan loader: {e}")))?;
        Self::with_entry(window, size, entry)
    }

    /// The caller must retain any external library backing the entry until
    /// every presenter and renderer made from it has been destroyed.
    pub fn with_entry(
        window: &(impl HasDisplayHandle + HasWindowHandle),
        size: (u32, u32),
        entry: ash::Entry,
    ) -> Result<VulkanPresenter, PresentError> {
        Self::make(window, size, entry, None)
    }

    /// A presenter for another window on the device (and instance) another
    /// presenter already shares with the renderer, so it shows the renderer's
    /// images straight from the GPU too, rather than copies read back to the
    /// host. Fails when that device's queue family cannot present to this window.
    pub fn with_shared(
        window: &(impl HasDisplayHandle + HasWindowHandle),
        size: (u32, u32),
        shared: Arc<SharedDevice>,
    ) -> Result<VulkanPresenter, PresentError> {
        let entry = shared._entry.clone();
        Self::make(window, size, entry, Some(shared))
    }

    fn make(
        window: &(impl HasDisplayHandle + HasWindowHandle),
        size: (u32, u32),
        entry: ash::Entry,
        joining: Option<Arc<SharedDevice>>,
    ) -> Result<VulkanPresenter, PresentError> {
        let display = window
            .display_handle()
            .map_err(|e| fail(format!("no display handle: {e}")))?;
        let window_handle = window
            .window_handle()
            .map_err(|e| fail(format!("no window handle: {e}")))?;

        // 1.3, which the renderer needs to share the device
        let application = vk::ApplicationInfo::default()
            .application_name(c"Zakuro")
            .application_version(vk::make_api_version(0, 0, 1, 0))
            .engine_name(c"Zakuro")
            .api_version(vk::API_VERSION_1_3);

        let extensions = ash_window::enumerate_required_extensions(display.as_raw())
            .map_err(vk_fail("querying surface extensions"))?
            .to_vec();

        let instance = match &joining {
            Some(shared) => shared.instance.clone(),
            None => crate::instance::new(&entry, &application, &extensions)
                .map_err(vk_fail("creating the instance"))?,
        };

        let surface_instance = ash::khr::surface::Instance::new(&entry, &instance);
        let surface = unsafe {
            ash_window::create_surface(
                &entry,
                &instance,
                display.as_raw(),
                window_handle.as_raw(),
                None,
            )
        }
        .map_err(vk_fail("creating the surface"))?;

        let (physical_device, queue_family) = match &joining {
            Some(shared) => {
                // SAFETY: the surface was just made on this instance
                let supported = unsafe {
                    surface_instance.get_physical_device_surface_support(shared.physical, shared.family, surface)
                }
                .unwrap_or(false);
                if !supported {
                    // SAFETY: nothing was made from the surface yet
                    unsafe { surface_instance.destroy_surface(surface, None) };
                    return Err(fail("the renderer's queue cannot present to this window".to_owned()));
                }
                (shared.physical, shared.family)
            }
            None => pick_device(&instance, &surface_instance, surface)?,
        };

        let properties = unsafe { instance.get_physical_device_properties(physical_device) };
        let name = unsafe { CStr::from_ptr(properties.device_name.as_ptr()) };

        let memory_properties =
            unsafe { instance.get_physical_device_memory_properties(physical_device) };

        // the renderer draws on this device too when it can,
        // so the screens it draws get shown from its images instead of copied out and back up again,
        // ZAKURO_COPY_SCREENS keeps the copies
        let copy = std::env::var_os("ZAKURO_COPY_SCREENS").is_some();
        let swapchain_extension = [ash::khr::swapchain::NAME.as_ptr()];
        let shared = if joining.is_some() {
            joining
        } else if copy || !can_render(&instance, physical_device, queue_family) {
            None
        } else {
            render_device(&entry, &instance, physical_device, queue_family, &swapchain_extension)
                .inspect_err(|error| log::warn!("could not make a device to share with the renderer, {error}"))
                .ok()
                .map(Arc::new)
        };
        // not destroyed on the way out of a failure below, which leaves what was made from it, like everything else here does
        let shared = ManuallyDrop::new(shared);
        let device = match shared.as_deref() {
            Some(shared) => shared.device.clone(),
            None => {
                let priorities = [1.0f32];
                let queue_info = [vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(queue_family)
                    .queue_priorities(&priorities)];
                let mut extensions = swapchain_extension.to_vec();
                extensions.extend(crate::instance::portability_subset(&instance, physical_device).map(CStr::as_ptr));
                let device_info = vk::DeviceCreateInfo::default()
                    .queue_create_infos(&queue_info)
                    .enabled_extension_names(&extensions);
                unsafe { instance.create_device(physical_device, &device_info, None) }
                    .map_err(vk_fail("creating the device"))?
            }
        };
        let queue = unsafe { device.get_device_queue(queue_family, 0) };
        let sharing = if shared.is_some() { ", the renderer's device too" } else { "" };
        // driver and API versions name the driver build in a bug report (Qualcomm and Mali pack theirs as Vulkan versions)
        let version = |v: u32| format!("{}.{}.{}", vk::api_version_major(v), vk::api_version_minor(v), vk::api_version_patch(v));
        log::info!("Vulkan on {}{sharing}, driver {} (0x{:08X}), API {}, vendor 0x{:04X} device 0x{:04X}", name.to_string_lossy(),
            version(properties.driver_version), properties.driver_version, version(properties.api_version), properties.vendor_id, properties.device_id);

        let swapchain_device = ash::khr::swapchain::Device::new(&instance, &device);
        let surface_format = choose_format(&surface_instance, physical_device, surface)?;
        let render_pass = create_render_pass(&device, surface_format.format)?;

        let descriptor_layout = create_descriptor_layout(&device, 1)?;
        let (pipeline_layout, pipeline) =
            create_pipeline(&device, render_pass, descriptor_layout, FRAGMENT_SPIRV, CONSTANTS, false)?;
        let stereo_layout = create_descriptor_layout(&device, 2)?;
        let (stereo_pipeline_layout, stereo_pipeline) =
            create_pipeline(&device, render_pass, stereo_layout, STEREO_FRAGMENT_SPIRV, STEREO_CONSTANTS, false)?;
        let (panel_pipeline_layout, panel_pipeline) =
            create_pipeline(&device, render_pass, descriptor_layout, PANEL_FRAGMENT_SPIRV, PANEL_CONSTANTS, true)?;
        let srgb = matches!(surface_format.format, vk::Format::B8G8R8A8_SRGB | vk::Format::R8G8B8A8_SRGB);
        let overlay = OverlayPainter::new(&device, render_pass, FRAMES_IN_FLIGHT, srgb)?;

        let sampler = unsafe {
            device.create_sampler(
                &vk::SamplerCreateInfo::default()
                    // linear, the screens come drawn at up to 4x the console's res and get shrunk as often as grown
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )
        }
        .map_err(vk_fail("creating the sampler"))?;

        let descriptor_pool = unsafe {
            // a screen whose size changes gets made again b4 the old one goes and gives its set back,
            // so there's room for both, then the sets for the renderer's images and the 3D sets,
            // which hold two pictures each
            let sets = 6 + 4 * FRAMES_IN_FLIGHT as u32;
            let sizes = [vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(6 + 5 * FRAMES_IN_FLIGHT as u32)];
            device.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                    .pool_sizes(&sizes)
                    .max_sets(sets),
                None,
            )
        }
        .map_err(vk_fail("creating the descriptor pool"))?;

        let gpu_sets = unsafe {
            let layouts = [descriptor_layout; 3 * FRAMES_IN_FLIGHT];
            device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(descriptor_pool)
                    .set_layouts(&layouts),
            )
        }
        .map_err(vk_fail("allocating descriptor sets"))?
        .chunks(3)
        .map(|sets| [sets[0], sets[1], sets[2]])
        .collect();
        let stereo_sets = unsafe {
            let layouts = [stereo_layout; FRAMES_IN_FLIGHT];
            device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(descriptor_pool)
                    .set_layouts(&layouts),
            )
        }
        .map_err(vk_fail("allocating descriptor sets"))?;

        let command_pool = unsafe {
            device.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(queue_family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )
        }
        .map_err(vk_fail("creating the command pool"))?;

        let command_buffers = unsafe {
            device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(command_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(FRAMES_IN_FLIGHT as u32),
            )
        }
        .map_err(vk_fail("allocating command buffers"))?;

        let mut image_available = Vec::with_capacity(FRAMES_IN_FLIGHT);
        let mut render_finished = Vec::with_capacity(FRAMES_IN_FLIGHT);
        let mut in_flight = Vec::with_capacity(FRAMES_IN_FLIGHT);
        for _ in 0..FRAMES_IN_FLIGHT {
            let semaphore_info = vk::SemaphoreCreateInfo::default();
            image_available.push(
                unsafe { device.create_semaphore(&semaphore_info, None) }
                    .map_err(vk_fail("creating a semaphore"))?,
            );
            render_finished.push(
                unsafe { device.create_semaphore(&semaphore_info, None) }
                    .map_err(vk_fail("creating a semaphore"))?,
            );
            in_flight.push(
                unsafe {
                    device.create_fence(
                        // signaled, so the first frame doesn't wait forever
                        &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                        None,
                    )
                }
                .map_err(vk_fail("creating a fence"))?,
            );
        }

        // the screens start at their native sizes, upload grows them if a title ever reports something different
        let screens = [
            Screen::new(
                &device,
                &memory_properties,
                descriptor_pool,
                descriptor_layout,
                sampler,
                400,
                240,
            )?,
            Screen::new(
                &device,
                &memory_properties,
                descriptor_pool,
                descriptor_layout,
                sampler,
                320,
                240,
            )?,
            Screen::new(
                &device,
                &memory_properties,
                descriptor_pool,
                descriptor_layout,
                sampler,
                400,
                240,
            )?,
        ];

        let mut presenter = VulkanPresenter {
            _entry: entry,
            instance,
            surface_instance,
            surface,
            physical_device,
            memory_properties,
            device,
            queue_family,
            queue,
            swapchain_device,
            swapchain: vk::SwapchainKHR::null(),
            surface_format,
            extent: vk::Extent2D {
                width: size.0,
                height: size.1,
            },
            image_views: Vec::new(),
            framebuffers: Vec::new(),
            render_pass,
            descriptor_layout,
            descriptor_pool,
            pipeline_layout,
            pipeline,
            stereo_layout,
            stereo_pipeline_layout,
            stereo_pipeline,
            panel_pipeline_layout,
            panel_pipeline,
            stereo_sets,
            sampler,
            gpu_sets,
            shared: ManuallyDrop::into_inner(shared),
            waits: true,
            vsync: false,
            short_queue: false,
            extra_images: 0,
            rotated: false,
            command_pool,
            command_buffers,
            image_available,
            render_finished,
            in_flight,
            frame: 0,
            screens,
            overlay: Some(overlay),
            window: size,
            arrangement: ScreenLayout::default(),
            orientation: ScreenOrientation::default(),
            top_width: super::TOP_WIDTH,
            filter: ScreenFilter::default(),
            integer: false,
            stereo: Stereo::default(),
            stretch: false,
            second_stretch: false,
            swap_screens: false,
            dock_bottom: false,
            dock_top: false,
            panels: Vec::new(),
            stale: false,
            second: None,
            second_error: None,
            second_missed: false,
            swap_displays: false,
            frame_generation: None,
            framegen: None,
            framegen_failed: false,
            last_pictures: 1,
        };

        presenter.build_swapchain()?;
        Ok(presenter)
    }

    fn build_swapchain(&mut self) -> Result<(), PresentError> {
        let capabilities = unsafe {
            self.surface_instance
                .get_physical_device_surface_capabilities(self.physical_device, self.surface)
        }
        .map_err(vk_fail("querying surface capabilities"))?;

        // a current extent of u32::MAX means the surface takes its size from
        // the swapchain rather than the other way round. Android still reports
        // the size the last swapchain had when the window has just turned, and
        // nothing says so later (a rotated window ignores suboptimal), so there
        // the window's own size is taken.
        let extent = if capabilities.current_extent.width == u32::MAX || cfg!(target_os = "android") {
            vk::Extent2D {
                width: self.window.0.clamp(
                    capabilities.min_image_extent.width,
                    capabilities.max_image_extent.width,
                ),
                height: self.window.1.clamp(
                    capabilities.min_image_extent.height,
                    capabilities.max_image_extent.height,
                ),
            }
        } else {
            capabilities.current_extent
        };

        if extent.width == 0 || extent.height == 0 {
            // the window's minimized, nothing to build
            self.extent = extent;
            return Ok(());
        }

        let present_modes = unsafe {
            self.surface_instance
                .get_physical_device_surface_present_modes(self.physical_device, self.surface)
        }
        .map_err(vk_fail("querying present modes"))?;
        // mailbox where there's one, the frontend keeps frames to the console's rate itself,
        // and a present that waits for the display (like FIFO on Mesa under Wayland) holds the next frame back w/
        // it
        // FIFO is always there otherwise, ZAKURO_PRESENT_MODE=fifo, mailbox or immediate picks one
        let wanted = match std::env::var("ZAKURO_PRESENT_MODE").as_deref() {
            Ok("fifo") => vec![vk::PresentModeKHR::FIFO],
            Ok("immediate") => vec![vk::PresentModeKHR::IMMEDIATE],
            // our gates always name a mode, and mailbox gives way to a frontend that lets vsync pace
            Ok("mailbox") if !self.vsync => vec![vk::PresentModeKHR::MAILBOX],
            _ if self.vsync => vec![vk::PresentModeKHR::FIFO],
            _ => vec![vk::PresentModeKHR::MAILBOX, vk::PresentModeKHR::FIFO],
        };
        let present_mode = wanted.into_iter().find(|mode| present_modes.contains(mode)).unwrap_or(vk::PresentModeKHR::FIFO);
        self.waits = present_mode == vk::PresentModeKHR::FIFO;
        let mut image_count = capabilities.min_image_count + u32::from(!(self.waits && self.short_queue)) + self.extra_images;
        if capabilities.max_image_count > 0 && image_count > capabilities.max_image_count {
            image_count = capabilities.max_image_count;
        }
        {
            let name = |mode: vk::PresentModeKHR| match mode {
                vk::PresentModeKHR::FIFO => "fifo".to_owned(),
                vk::PresentModeKHR::MAILBOX => "mailbox".to_owned(),
                vk::PresentModeKHR::IMMEDIATE => "immediate".to_owned(),
                vk::PresentModeKHR::FIFO_RELAXED => "fifo relaxed".to_owned(),
                other => format!("mode {}", other.as_raw()),
            };
            let all: Vec<String> = present_modes.iter().copied().map(name).collect();
            log::info!("presenting in {} mode, of {}, {} images (min {})", name(present_mode), all.join(", "), image_count, capabilities.min_image_count);
        }

        let composite_alpha = if capabilities.supported_composite_alpha.contains(vk::CompositeAlphaFlagsKHR::OPAQUE) {
            vk::CompositeAlphaFlagsKHR::OPAQUE
        } else {
            vk::CompositeAlphaFlagsKHR::INHERIT
        };
        let old = self.swapchain;
        let info = vk::SwapchainCreateInfoKHR::default()
            .surface(self.surface)
            .min_image_count(image_count)
            .image_format(self.surface_format.format)
            .image_color_space(self.surface_format.color_space)
            .image_extent(extent)
            .image_array_layers(1)
            .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform({
                let transform = presentation_transform(&capabilities);
                self.rotated = transform != capabilities.current_transform;
                transform
            })
            .composite_alpha(composite_alpha)
            .present_mode(present_mode)
            .clipped(true)
            .old_swapchain(old);

        let swapchain = unsafe { self.swapchain_device.create_swapchain(&info, None) }
            .map_err(vk_fail("creating the swapchain"))?;

        self.destroy_swapchain_resources();
        if old != vk::SwapchainKHR::null() {
            unsafe { self.swapchain_device.destroy_swapchain(old, None) };
        }

        self.swapchain = swapchain;
        self.extent = extent;

        let images = unsafe { self.swapchain_device.get_swapchain_images(swapchain) }
            .map_err(vk_fail("getting swapchain images"))?;

        for image in images {
            let view = unsafe {
                self.device.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(self.surface_format.format)
                        .subresource_range(
                            vk::ImageSubresourceRange::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .level_count(1)
                                .layer_count(1),
                        ),
                    None,
                )
            }
            .map_err(vk_fail("creating a swapchain image view"))?;

            let attachments = [view];
            let framebuffer = unsafe {
                self.device.create_framebuffer(
                    &vk::FramebufferCreateInfo::default()
                        .render_pass(self.render_pass)
                        .attachments(&attachments)
                        .width(extent.width)
                        .height(extent.height)
                        .layers(1),
                    None,
                )
            }
            .map_err(vk_fail("creating a framebuffer"))?;

            self.image_views.push(view);
            self.framebuffers.push(framebuffer);
        }

        self.stale = false;
        Ok(())
    }

    fn destroy_swapchain_resources(&mut self) {
        unsafe {
            for framebuffer in self.framebuffers.drain(..) {
                self.device.destroy_framebuffer(framebuffer, None);
            }
            for view in self.image_views.drain(..) {
                self.device.destroy_image_view(view, None);
            }
        }
    }

    /// copies pixels into a screen's staging buffer, reallocating the image if the size changed
    fn upload(&mut self, index: usize, image: &ScreenImage<'_>) -> Result<(), PresentError> {
        if self.screens[index].width != image.width || self.screens[index].height != image.height
        {
            unsafe { self.device.device_wait_idle() }.map_err(vk_fail("waiting for idle"))?;
            let old = std::mem::replace(
                &mut self.screens[index],
                Screen::new(
                    &self.device,
                    &self.memory_properties,
                    self.descriptor_pool,
                    self.descriptor_layout,
                    self.sampler,
                    image.width,
                    image.height,
                )?,
            );
            old.destroy(&self.device, self.descriptor_pool);
        }

        let screen = &mut self.screens[index];
        let bytes = (image.width * image.height * 4) as usize;
        let count = bytes.min(image.pixels.len());
        // safe bc the staging buffer is host visible, persistently mapped and at least bytes long,
        // and no command using it is in flight since the frame's fence got waited on first
        unsafe {
            std::ptr::copy_nonoverlapping(image.pixels.as_ptr(), screen.staging_mapping, count);
        }
        screen.dirty = true;
        screen.showing = true;
        Ok(())
    }

    /// the device, for the renderer to draw on, when it can share it
    pub fn shared_device(&self) -> Option<Arc<SharedDevice>> {
        self.shared.clone()
    }

    /// lets go of the window's surface and swapchain, keeping the device the
    /// renderer draws on, for a window the platform takes away (an app switch
    /// on Android). presents show nothing until attach_surface.
    pub fn detach_surface(&mut self) {
        unsafe {
            let _ = self.device.device_wait_idle();
            self.destroy_swapchain_resources();
            if self.swapchain != vk::SwapchainKHR::null() {
                self.swapchain_device.destroy_swapchain(self.swapchain, None);
                self.swapchain = vk::SwapchainKHR::null();
            }
            self.surface_instance.destroy_surface(self.surface, None);
            self.surface = vk::SurfaceKHR::null();
        }
        self.stale = true;
    }

    /// presents to a new window on the same device, so the renderer's images
    /// are still shown straight from the GPU. fails, leaving nothing attached,
    /// when the device cannot present there in the same format.
    pub fn attach_surface(
        &mut self,
        window: &(impl HasDisplayHandle + HasWindowHandle),
        size: (u32, u32),
    ) -> Result<(), PresentError> {
        let display = window.display_handle().map_err(|e| fail(format!("no display handle: {e}")))?;
        let handle = window.window_handle().map_err(|e| fail(format!("no window handle: {e}")))?;
        let surface = unsafe {
            ash_window::create_surface(&self._entry, &self.instance, display.as_raw(), handle.as_raw(), None)
        }
        .map_err(vk_fail("creating the surface"))?;
        let supported = unsafe {
            self.surface_instance.get_physical_device_surface_support(self.physical_device, self.queue_family, surface)
        }
        .unwrap_or(false);
        // the render pass was made for the first surface's format
        let format = choose_format(&self.surface_instance, self.physical_device, surface);
        let same = format.is_ok_and(|f| f.format == self.surface_format.format && f.color_space == self.surface_format.color_space);
        if !supported || !same {
            unsafe { self.surface_instance.destroy_surface(surface, None) };
            return Err(fail("the new window needs a different device or format"));
        }
        self.surface = surface;
        self.window = (size.0.max(1), size.1.max(1));
        self.stale = true;
        Ok(())
    }

    /// presents in FIFO, each frame on its own vsync where the display runs at
    /// the console's rate, or back in the preferred mode. a change rebuilds the
    /// swapchain on the next present, so callers may set it every frame.
    pub fn set_vsync(&mut self, vsync: bool) {
        if self.vsync != vsync {
            self.vsync = vsync;
            self.stale = true;
        }
    }

    /// see short_queue; a change rebuilds the swapchain like set_vsync.
    pub fn set_short_queue(&mut self, short: bool) {
        if self.short_queue != short {
            self.short_queue = short;
            self.stale = true;
        }
    }

    /// whether the GPU has not yet finished the last frame presented, and with it everything the
    /// renderer handed over before it: a GPU that is behind.
    pub fn behind(&self) -> bool {
        let last = self.in_flight[(self.frame + FRAMES_IN_FLIGHT - 1) % FRAMES_IN_FLIGHT];
        // SAFETY: a fence of ours, created signalled and only reset right before its submit
        !unsafe { self.device.get_fence_status(last) }.unwrap_or(true)
    }

    /// swapchain images beyond the usual count; a change rebuilds the swapchain like set_vsync.
    pub fn set_extra_images(&mut self, extra: u32) {
        if self.extra_images != extra {
            self.extra_images = extra;
            self.stale = true;
        }
    }

    /// generates pictures between the top screen's own while this is some. callers may set it every frame.
    pub fn set_frame_generation(&mut self, options: Option<&FrameGenOptions>) {
        if self.frame_generation.as_ref() != options {
            self.frame_generation = options.cloned();
            self.framegen_failed = false;
            if options.is_none() && self.framegen.take().is_some() {
                log::info!("frame generation is off");
            }
        }
    }

    /// how many pictures the last present showed, more than one where frame generation made some.
    pub fn last_pictures(&self) -> u32 {
        self.last_pictures
    }

    /// whether frame generation gave up on this surface; the game goes on without it.
    pub fn frame_generation_failed(&self) -> bool {
        self.framegen_failed
    }

    /// the pictures to present for this refresh, none when this frame goes up as it is.
    fn generated_pictures(&mut self, top: &ScreenImage<'_>, right: &ScreenImage<'_>) -> Option<Vec<(GpuScreen, bool)>> {
        let options = self.frame_generation.as_ref()?;
        let gpu = top.gpu.filter(FrameGen::takes)?;
        if !right.is_empty() || self.framegen_failed || self.shared.is_none() {
            return None;
        }
        // new options, or a picture of a new size: the resolution changed with the game running
        // (Gpu::restart_hardware_renderer), and a graph only takes the size it was built for
        if self.framegen.as_ref().is_some_and(|made| !made.follows(options) || !made.fits(&gpu)) {
            self.framegen = None;
        }
        if self.framegen.is_none() {
            let on = framegen::Device {
                instance: &self.instance,
                physical: self.physical_device,
                device: &self.device,
                family: self.queue_family,
                queue: self.queue,
                memory: &self.memory_properties,
            };
            match FrameGen::new(on, options, gpu.rect[2], gpu.rect[3]) {
                Ok(made) => self.framegen = Some(made),
                Err(error) => {
                    log::error!("frame generation is off: {error}");
                    self.framegen_failed = true;
                    return None;
                }
            }
        }
        let made = self.framegen.as_mut()?;
        match made.tick(gpu) {
            Ok(pictures) if !pictures.is_empty() => Some(pictures),
            Ok(_) => None,
            Err(error) => {
                log::error!("frame generation stopped: {error}");
                self.framegen_failed = true;
                None
            }
        }
    }

    /// does a present wait for the display, instead of handing the frame over and moving on
    pub fn waits_for_display(&self) -> bool {
        self.waits
    }

    /// what a screen gets drawn from this frame, pixels uploaded to its own image or one of the renderer's images the frame's set points at
    fn source(&mut self, index: usize, image: &ScreenImage<'_>) -> Result<Source, PresentError> {
        if let Some(gpu) = image.gpu {
            self.screens[index].showing = false;
            let info = [vk::DescriptorImageInfo::default()
                .sampler(self.sampler)
                .image_view(gpu.view)
                .image_layout(gpu.layout)];
            let write = vk::WriteDescriptorSet::default()
                .dst_set(self.gpu_sets[self.frame][index])
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&info);
            // safe bc the frame's fence was waited on, so no command using the set is in flight
            unsafe { self.device.update_descriptor_sets(&[write], &[]) };
            return Ok(Source::Gpu(gpu));
        }
        if !image.is_empty() {
            self.upload(index, image)?;
            return Ok(Source::Own);
        }
        let screen = &self.screens[index];
        Ok(if screen.initialized && screen.showing { Source::Own } else { Source::Nothing })
    }

    /// points the frame's 3D set at the top screen's two pictures, wherever each gets drawn from
    fn write_stereo_set(&self, sources: &[Source; 3]) {
        let view = |index: usize| match sources[index] {
            Source::Gpu(gpu) => Some((gpu.view, gpu.layout)),
            Source::Own => Some((self.screens[index].view, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)),
            Source::Nothing => None,
        };
        let (Some(left), Some(right)) = (view(0), view(2)) else { return };
        let infos = [left, right]
            .map(|(view, layout)| [vk::DescriptorImageInfo::default().sampler(self.sampler).image_view(view).image_layout(layout)]);
        let writes = [0, 1].map(|binding| {
            vk::WriteDescriptorSet::default()
                .dst_set(self.stereo_sets[self.frame])
                .dst_binding(binding as u32)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&infos[binding])
        });
        // safe bc the frame's fence was waited on, so no command using the set is in flight
        unsafe { self.device.update_descriptor_sets(&writes, &[]) };
    }

    /// keeps the overlay's changes for the next frame drawn
    fn defer(&mut self, overlay: &Overlay) {
        if let Some(painter) = &mut self.overlay {
            painter.defer(overlay);
        }
    }

    fn record(
        &self,
        command_buffer: vk::CommandBuffer,
        framebuffer: vk::Framebuffer,
        second_target: Option<(&SecondOutput, u32)>,
        painter: &mut OverlayPainter,
        overlay: &Overlay,
        sources: [Source; 3],
        right: bool,
    ) -> Result<(), PresentError> {
        let device = &self.device;
        unsafe {
            device
                .begin_command_buffer(
                    command_buffer,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .expect("begin command buffer");
        }
        painter.upload(device, &self.memory_properties, command_buffer, self.frame, overlay)?;
        unsafe {

            for screen in &self.screens {
                if !screen.dirty {
                    continue;
                }
                let old_layout = if screen.initialized {
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                } else {
                    vk::ImageLayout::UNDEFINED
                };
                transition(
                    device,
                    command_buffer,
                    screen.image,
                    old_layout,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                );

                device.cmd_copy_buffer_to_image(
                    command_buffer,
                    screen.staging,
                    screen.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[vk::BufferImageCopy::default()
                        .image_subresource(
                            vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .layer_count(1),
                        )
                        .image_extent(vk::Extent3D {
                            width: screen.width,
                            height: screen.height,
                            depth: 1,
                        })],
                );

                transition(
                    device,
                    command_buffer,
                    screen.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                );
            }

            // the renderer's work came first on the queue, its images get read once what it wrote is there
            if sources.iter().any(|source| matches!(source, Source::Gpu(_))) {
                let barrier = vk::MemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                    .dst_access_mask(vk::AccessFlags::SHADER_READ);
                device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                    vk::DependencyFlags::empty(),
                    &[barrier],
                    &[],
                    &[],
                );
            }

            let clear = [vk::ClearValue {
                color: vk::ClearColorValue {
                    float32: [0.0, 0.0, 0.0, 1.0],
                },
            }];
            device.cmd_begin_render_pass(
                command_buffer,
                &vk::RenderPassBeginInfo::default()
                    .render_pass(self.render_pass)
                    .framebuffer(framebuffer)
                    .render_area(vk::Rect2D {
                        offset: vk::Offset2D { x: 0, y: 0 },
                        extent: self.extent,
                    })
                    .clear_values(&clear),
                vk::SubpassContents::INLINE,
            );
            // each screen's set and place in its image
            let crop = |index: usize| match sources[index] {
                Source::Nothing => None,
                Source::Own => Some((self.screens[index].descriptor, WHOLE, false)),
                Source::Gpu(gpu) => {
                    let [x, y, width, height] = gpu.area;
                    let [left, top, right, bottom] = gpu.bounds;
                    Some((self.gpu_sets[self.frame][index], [x, y, width, height, left, top, right, bottom], gpu.transposed))
                }
            };
            // what a place draws: its constants, set, whether its image is transposed and whether it mixes both eyes
            let picked = |shown: Shown| {
                let index = match shown {
                    Shown::Top | Shown::Both => 0,
                    Shown::Bottom => 1,
                    Shown::Right => 2,
                };
                let (descriptor, area, transposed) = crop(index)?;
                let mut constants: Vec<u8> = area.iter().flat_map(|c| c.to_le_bytes()).collect();
                constants.extend_from_slice(&self.filter.mode().to_le_bytes());
                if shown != Shown::Both {
                    return Some((constants, descriptor, transposed, false));
                }
                // then how the eyes show, and the right eye's place
                let (_, right, _) = crop(2)?;
                let stereo = if self.stereo.mode == StereoMode::Anaglyph { 1i32 } else { 2 };
                for word in [stereo, self.stereo.swap as i32, 0] {
                    constants.extend_from_slice(&word.to_le_bytes());
                }
                constants.extend(right.iter().flat_map(|c| c.to_le_bytes()));
                Some((constants, self.stereo_sets[self.frame], transposed, true))
            };
            let primary_arrangement = self.primary_arrangement();
            for (viewport, shown) in self.primary_places(right) {
                let Some((constants, set, transposed, mixed)) = picked(shown) else { continue };
                let (pipeline, layout) = if mixed {
                    (self.stereo_pipeline, self.stereo_pipeline_layout)
                } else {
                    (self.pipeline, self.pipeline_layout)
                };
                set_viewport(device, command_buffer, viewport, self.extent);
                device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, pipeline);
                device.cmd_bind_descriptor_sets(command_buffer, vk::PipelineBindPoint::GRAPHICS, layout, 0, &[set], &[]);
                let vertex: Vec<u8> = [self.orientation.clockwise_angle() as i32, transposed as i32].iter().flat_map(|c| c.to_le_bytes()).collect();
                device.cmd_push_constants(command_buffer, layout, vk::ShaderStageFlags::VERTEX, VERT_CONSTANTS_OFFSET, &vertex);
                device.cmd_push_constants(command_buffer, layout, vk::ShaderStageFlags::FRAGMENT, FRAG_CONSTANTS_OFFSET, &constants);
                device.cmd_draw(command_buffer, 3, 1, 0, 0);
                // the panels over each top screen drawn, upright only: their places are the top screen's own.
                // a top screen the bottom one floats over is dimmed first, by a veil over all of it
                let veil = if primary_arrangement.floats_bottom() { super::FLOAT_VEIL } else { 0.0 };
                if shown != Shown::Bottom && self.orientation == ScreenOrientation::North && (!self.panels.is_empty() || veil > 0.0) {
                    if let Some((descriptor, area, transposed)) = crop(1) {
                        device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, self.panel_pipeline);
                        device.cmd_bind_descriptor_sets(command_buffer, vk::PipelineBindPoint::GRAPHICS, self.panel_pipeline_layout, 0, &[descriptor], &[]);
                        device.cmd_push_constants(command_buffer, self.panel_pipeline_layout, vk::ShaderStageFlags::VERTEX, VERT_CONSTANTS_OFFSET, &vertex);
                        if veil > 0.0 {
                            let mut constants: Vec<u8> = area.iter().flat_map(|c| c.to_le_bytes()).collect();
                            constants.extend_from_slice(&self.filter.mode().to_le_bytes());
                            constants.extend_from_slice(&veil.to_le_bytes());
                            set_viewport(device, command_buffer, viewport, self.extent);
                            device.cmd_push_constants(command_buffer, self.panel_pipeline_layout, vk::ShaderStageFlags::FRAGMENT, FRAG_CONSTANTS_OFFSET, &constants);
                            device.cmd_draw(command_buffer, 3, 1, 0, 0);
                        }
                        for panel in &self.panels {
                            let part = part_of(area, transposed, panel.source_rect());
                            let mut constants: Vec<u8> = part.iter().flat_map(|c| c.to_le_bytes()).collect();
                            constants.extend_from_slice(&self.filter.mode().to_le_bytes());
                            constants.extend_from_slice(&0f32.to_le_bytes());
                            set_viewport(device, command_buffer, panel.viewport(viewport), self.extent);
                            device.cmd_push_constants(command_buffer, self.panel_pipeline_layout, vk::ShaderStageFlags::FRAGMENT, FRAG_CONSTANTS_OFFSET, &constants);
                            device.cmd_draw(command_buffer, 3, 1, 0, 0);
                        }
                    }
                }
            }

            painter.draw(device, command_buffer, self.frame, overlay, self.extent);
            device.cmd_end_render_pass(command_buffer);

            // Secondary display render pass (e.g. AYN Thor bottom display) in the same command buffer
            if let Some((sec, sec_idx)) = second_target {
                device.cmd_begin_render_pass(
                    command_buffer,
                    &vk::RenderPassBeginInfo::default()
                        .render_pass(sec.render_pass)
                        .framebuffer(sec.framebuffers[sec_idx as usize])
                        .render_area(vk::Rect2D {
                            offset: vk::Offset2D { x: 0, y: 0 },
                            extent: sec.extent,
                        })
                        .clear_values(&clear),
                    vk::SubpassContents::INLINE,
                );
                for (viewport, shown) in self.second_places(sec.extent, right) {
                    let Some((constants, set, transposed, mixed)) = picked(shown) else { continue };
                    let (pipeline, layout) = if mixed {
                        (sec.stereo_pipeline, sec.stereo_pipeline_layout)
                    } else {
                        (sec.pipeline, sec.pipeline_layout)
                    };
                    set_viewport(device, command_buffer, viewport, sec.extent);
                    device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, pipeline);
                    device.cmd_bind_descriptor_sets(command_buffer, vk::PipelineBindPoint::GRAPHICS, layout, 0, &[set], &[]);
                    let vertex: Vec<u8> = [self.orientation.clockwise_angle() as i32, transposed as i32].iter().flat_map(|c| c.to_le_bytes()).collect();
                    device.cmd_push_constants(command_buffer, layout, vk::ShaderStageFlags::VERTEX, VERT_CONSTANTS_OFFSET, &vertex);
                    device.cmd_push_constants(command_buffer, layout, vk::ShaderStageFlags::FRAGMENT, FRAG_CONSTANTS_OFFSET, &constants);
                    device.cmd_draw(command_buffer, 3, 1, 0, 0);
                }
                device.cmd_end_render_pass(command_buffer);
            }

            device.end_command_buffer(command_buffer).expect("end command buffer");
        }
        Ok(())
    }
}

impl VulkanPresenter {
    fn present_one(
        &mut self,
        top: ScreenImage<'_>,
        bottom: ScreenImage<'_>,
        right: ScreenImage<'_>,
        overlay: &Overlay,
    ) -> Result<(), PresentError> {
        if self.surface == vk::SurfaceKHR::null() {
            // the window is gone (detach_surface), wait for the next one
            self.defer(overlay);
            return Ok(());
        }
        if self.stale {
            // the swapchain no longer matches the window
            // rebuilding it is what lets a minimized window come back, while minimized the surface has no size,
            // nothing gets built, and stale stays set till the window's restored to a size again,
            // so the guard below for an empty extent must not come first
            self.defer(overlay);
            unsafe { self.device.device_wait_idle() }.map_err(vk_fail("waiting for idle"))?;
            self.build_swapchain()?;
            if self.extent.width == 0 || self.extent.height == 0 {
                // still minimized, keep waiting for a size
                return Ok(());
            }
            return Err(PresentError::OutOfDate);
        }
        if self.extent.width == 0 || self.extent.height == 0 {
            self.defer(overlay);
            return Ok(());
        }

        let frame = self.frame;
        let fence = self.in_flight[frame];
        let start = std::time::Instant::now();
        unsafe {
            self.device
                .wait_for_fences(&[fence], true, u64::MAX)
                .map_err(vk_fail("waiting for a fence"))?;
        }
        note_present(0, start);

        let start = std::time::Instant::now();
        let acquired = unsafe {
            self.swapchain_device.acquire_next_image(
                self.swapchain,
                u64::MAX,
                self.image_available[frame],
                vk::Fence::null(),
            )
        };
        note_present(1, start);
        let (image_index, suboptimal) = match acquired {
            Ok(result) => result,
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.stale = true;
                self.defer(overlay);
                return Err(PresentError::OutOfDate);
            }
            Err(error) => {
                self.defer(overlay);
                return Err(vk_fail("acquiring an image")(error));
            }
        };

        // only reset the fence once we know we're going to submit
        unsafe {
            self.device
                .reset_fences(&[fence])
                .map_err(vk_fail("resetting a fence"))?;
        }

        for screen in &mut self.screens {
            screen.dirty = false;
        }
        // the right eye's picture shows only in a frame that has one
        let has_right = !right.is_empty();
        let sources = [self.source(0, &top)?, self.source(1, &bottom)?, self.source(2, &right)?];
        if has_right && matches!(self.stereo.mode, StereoMode::Anaglyph | StereoMode::Interlaced) {
            self.write_stereo_set(&sources);
        }

        let command_buffer = self.command_buffers[frame];
        unsafe {
            self.device
                .reset_command_buffer(command_buffer, vk::CommandBufferResetFlags::empty())
                .map_err(vk_fail("resetting a command buffer"))?;
        }
        // Rebuild secondary swapchain if marked stale (never fails the primary frame)
        if let Some(mut sec) = self.second.take() {
            if sec.stale {
                let _ = unsafe { self.device.device_wait_idle() };
                if let Err(e) = self.build_second_swapchain(&mut sec) {
                    self.second_error = Some(e.to_string());
                }
            }
            self.second = Some(sec);
        }

        // Acquire secondary image if attached and valid
        let mut second_acquired: Option<(u32, bool)> = None;
        if let Some(sec) = self.second.as_mut() {
            if sec.swapchain != vk::SwapchainKHR::null() && sec.extent.width > 0 && sec.extent.height > 0 {
                match unsafe {
                    self.swapchain_device.acquire_next_image(
                        sec.swapchain,
                        0, // never block primary frame waiting on secondary
                        sec.image_available[frame],
                        vk::Fence::null(),
                    )
                } {
                    Ok((idx, sub)) => second_acquired = Some((idx, sub)),
                    Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => sec.stale = true,
                    // no image is free yet, as acquiring doesn't wait
                    Err(vk::Result::NOT_READY | vk::Result::TIMEOUT) => {}
                    Err(error) => self.second_error = Some(format!("acquiring an image: {error}")),
                }
            }
        }
        self.second_missed = self.second.is_some() && second_acquired.is_none();

        // the painter gets taken out while it records, since it and the presenter are both borrowed
        let mut painter = self.overlay.take().expect("the overlay painter lives as long as the presenter");
        painter.begin_frame(&self.device, frame);
        let second_target = match (self.second.as_ref(), second_acquired) {
            (Some(sec), Some((idx, _))) => Some((sec, idx)),
            _ => None,
        };
        let recorded = self.record(command_buffer, self.framebuffers[image_index as usize], second_target, &mut painter, overlay, sources, has_right);
        painter.free(frame, overlay);
        self.overlay = Some(painter);
        recorded?;

        for screen in &mut self.screens {
            if screen.dirty {
                screen.initialized = true;
            }
        }

        let buffers = [command_buffer];
        let mut wait = Vec::with_capacity(2);
        let mut stages = Vec::with_capacity(2);
        let mut signal = Vec::with_capacity(2);
        wait.push(self.image_available[frame]);
        stages.push(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT);
        signal.push(self.render_finished[frame]);
        if let (Some(sec), Some(_)) = (self.second.as_ref(), second_acquired) {
            wait.push(sec.image_available[frame]);
            stages.push(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT);
            signal.push(sec.render_finished[frame]);
        }
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(&wait)
            .wait_dst_stage_mask(&stages)
            .command_buffers(&buffers)
            .signal_semaphores(&signal);
        let start = std::time::Instant::now();
        unsafe {
            self.device
                .queue_submit(self.queue, &[submit], fence)
                .map_err(vk_fail("submitting"))?;
        }
        note_present(2, start);

        let primary_signal = [self.render_finished[frame]];
        let swapchains = [self.swapchain];
        let indices = [image_index];
        let present = vk::PresentInfoKHR::default()
            .wait_semaphores(&primary_signal)
            .swapchains(&swapchains)
            .image_indices(&indices);
        let start = std::time::Instant::now();
        let result = unsafe { self.swapchain_device.queue_present(self.queue, &present) };
        note_present(3, start);
        PRESENT_NS[4].fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        if let (Some(sec), Some((sec_idx, sec_sub))) = (self.second.as_mut(), second_acquired) {
            let sec_signal = [sec.render_finished[frame]];
            let sec_swap = [sec.swapchain];
            let sec_indices = [sec_idx];
            let sec_present = vk::PresentInfoKHR::default()
                .wait_semaphores(&sec_signal)
                .swapchains(&sec_swap)
                .image_indices(&sec_indices);
            match unsafe { self.swapchain_device.queue_present(self.queue, &sec_present) } {
                // On Android WSI, preTransform=IDENTITY on rotated displays returns VK_SUBOPTIMAL_KHR
                // on every frame; rebuilding the swapchain on SUBOPTIMAL causes vkDeviceWaitIdle every frame.
                Ok(false) if !sec_sub => {}
                Ok(_) if cfg!(target_os = "android") => {}
                Ok(_) => sec.stale = true,
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => (sec.stale, self.second_missed) = (true, true),
                Err(error) => self.second_error = Some(format!("presenting: {error}")),
            }
        }

        self.frame = (self.frame + 1) % FRAMES_IN_FLIGHT;

        match result {
            // On Android a rebuild over SUBOPTIMAL makes the same swapchain again: the extent is the window's own
            // and the compositor turns the picture. A window that really changed says OUT_OF_DATE or resizes.
            Ok(late) if !(late || suboptimal) || self.rotated || cfg!(target_os = "android") => Ok(()),
            Ok(_) => {
                self.stale = true;
                Ok(())
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.stale = true;
                Err(PresentError::OutOfDate)
            }
            Err(error) => Err(vk_fail("presenting")(error)),
        }
    }
}

impl Presenter for VulkanPresenter {
    fn name(&self) -> &'static str {
        "vulkan"
    }

    fn present(
        &mut self,
        top: ScreenImage<'_>,
        bottom: ScreenImage<'_>,
        right: ScreenImage<'_>,
        overlay: &Overlay,
    ) -> Result<(), PresentError> {
        let pictures = self.generated_pictures(&top, &right);
        self.last_pictures = pictures.as_ref().map_or(1, |pictures| pictures.len() as u32);
        let Some(pictures) = pictures else {
            return self.present_one(top, bottom, right, overlay);
        };
        // the first picture makes the overlay's new textures and the last frees its old ones, all draw it
        let last = pictures.len() - 1;
        for (index, (gpu, generated)) in pictures.into_iter().enumerate() {
            let shown = ScreenImage { width: top.width, height: top.height, pixels: &[], gpu: Some(gpu) };
            let under = ScreenImage { width: bottom.width, height: bottom.height, pixels: bottom.pixels, gpu: bottom.gpu };
            let none = ScreenImage { width: 0, height: 0, pixels: &[], gpu: None };
            let again;
            let over = match last {
                0 => overlay,
                _ => {
                    again = overlay.part(index == 0, index == last);
                    &again
                }
            };
            if let Err(error) = self.present_one(shown, under, none, over) {
                if index < last {
                    self.defer(&Overlay { free: overlay.free.clone(), ..Overlay::default() });
                }
                return Err(error);
            }
            if generated {
                framegen::GENERATED_SHOWN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        Ok(())
    }

    fn resize(&mut self, width: u32, height: u32) {
        self.window = (width.max(1), height.max(1));
        self.stale = true;
    }

    fn set_layout(&mut self, arrangement: ScreenLayout) {
        self.arrangement = arrangement;
    }

    fn set_orientation(&mut self, orientation: ScreenOrientation) {
        self.orientation = orientation;
    }

    fn set_top_width(&mut self, width: f32) {
        self.top_width = width;
    }

    fn set_panels(&mut self, panels: &[Panel]) {
        self.panels.clear();
        self.panels.extend_from_slice(panels);
    }

    fn set_scaling(&mut self, filter: ScreenFilter, integer: bool) {
        self.filter = filter;
        self.integer = integer;
    }

    fn set_stereo(&mut self, stereo: Stereo) {
        self.stereo = stereo;
    }
}

impl Drop for VulkanPresenter {
    fn drop(&mut self) {
        self.framegen = None;
        unsafe {
            let _ = self.device.device_wait_idle();
            if let Some(sec) = self.second.take() {
                self.destroy_second_output(sec);
            }
            for screen in std::mem::replace(&mut self.screens, [Screen::null(), Screen::null(), Screen::null()]) {
                screen.destroy(&self.device, self.descriptor_pool);
            }
            self.destroy_swapchain_resources();
            if self.swapchain != vk::SwapchainKHR::null() {
                self.swapchain_device.destroy_swapchain(self.swapchain, None);
            }
            for semaphore in self.image_available.drain(..) {
                self.device.destroy_semaphore(semaphore, None);
            }
            for semaphore in self.render_finished.drain(..) {
                self.device.destroy_semaphore(semaphore, None);
            }
            for fence in self.in_flight.drain(..) {
                self.device.destroy_fence(fence, None);
            }
            if let Some(mut painter) = self.overlay.take() {
                painter.destroy(&self.device);
            }
            self.device.destroy_command_pool(self.command_pool, None);
            self.device.destroy_sampler(self.sampler, None);
            self.device.destroy_pipeline(self.pipeline, None);
            self.device.destroy_pipeline_layout(self.pipeline_layout, None);
            self.device.destroy_pipeline(self.stereo_pipeline, None);
            self.device.destroy_pipeline_layout(self.stereo_pipeline_layout, None);
            self.device.destroy_pipeline(self.panel_pipeline, None);
            self.device.destroy_pipeline_layout(self.panel_pipeline_layout, None);
            self.device.destroy_descriptor_set_layout(self.stereo_layout, None);
            self.device
                .destroy_descriptor_pool(self.descriptor_pool, None);
            self.device
                .destroy_descriptor_set_layout(self.descriptor_layout, None);
            self.device.destroy_render_pass(self.render_pass, None);
            // a shared device and its instance go w/ the last of the renderer and this, the surface b4
            if self.shared.is_none() {
                self.device.destroy_device(None);
            }
            self.surface_instance.destroy_surface(self.surface, None);
            if self.shared.is_none() {
                self.instance.destroy_instance(None);
            }
        }
        let _ = self.queue_family;
    }
}

// setup helpers

fn pick_device(
    instance: &ash::Instance,
    surface_instance: &ash::khr::surface::Instance,
    surface: vk::SurfaceKHR,
) -> Result<(vk::PhysicalDevice, u32), PresentError> {
    let devices = unsafe { instance.enumerate_physical_devices() }
        .map_err(vk_fail("enumerating devices"))?;

    let mut best: Option<(vk::PhysicalDevice, u32, u32)> = None;
    for device in devices {
        let families = unsafe { instance.get_physical_device_queue_family_properties(device) };
        for (index, family) in families.iter().enumerate() {
            if !family.queue_flags.contains(vk::QueueFlags::GRAPHICS) {
                continue;
            }
            let supported = unsafe {
                surface_instance.get_physical_device_surface_support(
                    device,
                    index as u32,
                    surface,
                )
            }
            .unwrap_or(false);
            if !supported {
                continue;
            }
            // prefer a discrete GPU, then integrated, then whatever
            let properties = unsafe { instance.get_physical_device_properties(device) };
            let score = match properties.device_type {
                vk::PhysicalDeviceType::DISCRETE_GPU => 3,
                vk::PhysicalDeviceType::INTEGRATED_GPU => 2,
                _ => 1,
            };
            if best.is_none_or(|(_, _, current)| score > current) {
                best = Some((device, index as u32, score));
            }
            break;
        }
    }

    best.map(|(device, family, _)| (device, family))
        .ok_or_else(|| fail("no Vulkan device can present to this window"))
}

fn choose_format(
    surface_instance: &ash::khr::surface::Instance,
    physical_device: vk::PhysicalDevice,
    surface: vk::SurfaceKHR,
) -> Result<vk::SurfaceFormatKHR, PresentError> {
    let formats = unsafe {
        surface_instance.get_physical_device_surface_formats(physical_device, surface)
    }
    .map_err(vk_fail("querying surface formats"))?;

    // the emulator makes straight sRGB ish bytes, so an UNORM target keeps them looking like the console does
    formats
        .iter()
        .copied()
        .find(|f| {
            f.format == vk::Format::B8G8R8A8_UNORM
                && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
        })
        .or_else(|| formats.first().copied())
        .ok_or_else(|| fail("the surface reports no formats"))
}

fn create_render_pass(
    device: &ash::Device,
    format: vk::Format,
) -> Result<vk::RenderPass, PresentError> {
    let attachments = [vk::AttachmentDescription::default()
        .format(format)
        .samples(vk::SampleCountFlags::TYPE_1)
        .load_op(vk::AttachmentLoadOp::CLEAR)
        .store_op(vk::AttachmentStoreOp::STORE)
        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .final_layout(vk::ImageLayout::PRESENT_SRC_KHR)];

    let color = [vk::AttachmentReference::default()
        .attachment(0)
        .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
    let subpasses = [vk::SubpassDescription::default()
        .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
        .color_attachments(&color)];

    let dependencies = [vk::SubpassDependency::default()
        .src_subpass(vk::SUBPASS_EXTERNAL)
        .dst_subpass(0)
        .src_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
        .dst_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
        .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)];

    unsafe {
        device.create_render_pass(
            &vk::RenderPassCreateInfo::default()
                .attachments(&attachments)
                .subpasses(&subpasses)
                .dependencies(&dependencies),
            None,
        )
    }
    .map_err(vk_fail("creating the render pass"))
}

/// a set of pictures the fragment shader samples, one, or the top screen's two for 3D
fn create_descriptor_layout(
    device: &ash::Device,
    pictures: u32,
) -> Result<vk::DescriptorSetLayout, PresentError> {
    let bindings: Vec<vk::DescriptorSetLayoutBinding> = (0..pictures)
        .map(|binding| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(binding)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT)
        })
        .collect();
    unsafe {
        device.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
            None,
        )
    }
    .map_err(vk_fail("creating the descriptor set layout"))
}

fn create_pipeline(
    device: &ash::Device,
    render_pass: vk::RenderPass,
    descriptor_layout: vk::DescriptorSetLayout,
    fragment_spirv: &[u8],
    constants_size: u32,
    blended: bool,
) -> Result<(vk::PipelineLayout, vk::Pipeline), PresentError> {
    let vertex = create_shader_module(device, VERTEX_SPIRV)?;
    let fragment = create_shader_module(device, fragment_spirv)?;

    let layouts = [descriptor_layout];
    let constants = [
        vk::PushConstantRange::default()
        .stage_flags(vk::ShaderStageFlags::VERTEX)
        .offset(VERT_CONSTANTS_OFFSET)
        .size(8),
        vk::PushConstantRange::default()
        .stage_flags(vk::ShaderStageFlags::FRAGMENT)
        .offset(FRAG_CONSTANTS_OFFSET)
        .size(constants_size)];
    let pipeline_layout = unsafe {
        device.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default()
                .set_layouts(&layouts)
                .push_constant_ranges(&constants),
            None,
        )
    }
    .map_err(vk_fail("creating the pipeline layout"))?;

    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vertex)
            .name(c"main"),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(fragment)
            .name(c"main"),
    ];

    // the vertex shader builds its own triangle, so there's no input state
    let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
    let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport_state = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
        .line_width(1.0);
    let multisample = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);
    // a panel's colour comes premultiplied by its alpha, laid over what is there
    let blend_attachments = [vk::PipelineColorBlendAttachmentState::default()
        .color_write_mask(vk::ColorComponentFlags::RGBA)
        .blend_enable(blended)
        .src_color_blend_factor(vk::BlendFactor::ONE)
        .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .color_blend_op(vk::BlendOp::ADD)
        .src_alpha_blend_factor(vk::BlendFactor::ONE)
        .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .alpha_blend_op(vk::BlendOp::ADD)];
    let blend =
        vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments);
    let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dynamic =
        vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);

    let info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&assembly)
        .viewport_state(&viewport_state)
        .rasterization_state(&rasterization)
        .multisample_state(&multisample)
        .color_blend_state(&blend)
        .dynamic_state(&dynamic)
        .layout(pipeline_layout)
        .render_pass(render_pass)
        .subpass(0);

    let pipelines = unsafe {
        device.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
    }
    .map_err(|(_, error)| vk_fail("creating the pipeline")(error))?;

    unsafe {
        device.destroy_shader_module(vertex, None);
        device.destroy_shader_module(fragment, None);
    }

    Ok((pipeline_layout, pipelines[0]))
}

pub(super) fn create_shader_module(
    device: &ash::Device,
    spirv: &[u8],
) -> Result<vk::ShaderModule, PresentError> {
    if !spirv.len().is_multiple_of(4) {
        return Err(fail("SPIR-V is not a whole number of words"));
    }
    let words: Vec<u32> = spirv
        .as_chunks::<4>().0.iter()
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    unsafe {
        device.create_shader_module(
            &vk::ShaderModuleCreateInfo::default().code(&words),
            None,
        )
    }
    .map_err(vk_fail("creating a shader module"))
}

pub(super) fn find_memory_type(
    properties: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
    wanted: vk::MemoryPropertyFlags,
) -> Option<u32> {
    (0..properties.memory_type_count).find(|&i| {
        type_bits & (1 << i) != 0
            && properties.memory_types[i as usize]
                .property_flags
                .contains(wanted)
    })
}

pub(super) fn transition(
    device: &ash::Device,
    command_buffer: vk::CommandBuffer,
    image: vk::Image,
    from: vk::ImageLayout,
    to: vk::ImageLayout,
) {
    let (src_access, dst_access, src_stage, dst_stage) = match (from, to) {
        (vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL) => (
            vk::AccessFlags::empty(),
            vk::AccessFlags::TRANSFER_WRITE,
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::TRANSFER,
        ),
        (vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL) => (
            vk::AccessFlags::SHADER_READ,
            vk::AccessFlags::TRANSFER_WRITE,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::PipelineStageFlags::TRANSFER,
        ),
        _ => (
            vk::AccessFlags::TRANSFER_WRITE,
            vk::AccessFlags::SHADER_READ,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
        ),
    };

    let barrier = vk::ImageMemoryBarrier::default()
        .old_layout(from)
        .new_layout(to)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1),
        )
        .src_access_mask(src_access)
        .dst_access_mask(dst_access);

    unsafe {
        device.cmd_pipeline_barrier(
            command_buffer,
            src_stage,
            dst_stage,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[barrier],
        );
    }
}

fn set_viewport(
    device: &ash::Device,
    command_buffer: vk::CommandBuffer,
    viewport: Viewport,
    extent: vk::Extent2D,
) {
    unsafe {
        device.cmd_set_viewport(
            command_buffer,
            0,
            &[vk::Viewport {
                x: viewport.x,
                y: viewport.y,
                width: viewport.width,
                height: viewport.height,
                min_depth: 0.0,
                max_depth: 1.0,
            }],
        );
        // the scissor has to be clamped to the framebuffer or validation complains when the window's smaller than the layout wants
        let x = viewport.x.max(0.0) as i32;
        let y = viewport.y.max(0.0) as i32;
        let width = (viewport.width as u32).min(extent.width.saturating_sub(x as u32));
        let height = (viewport.height as u32).min(extent.height.saturating_sub(y as u32));
        device.cmd_set_scissor(
            command_buffer,
            0,
            &[vk::Rect2D {
                offset: vk::Offset2D { x, y },
                extent: vk::Extent2D { width, height },
            }],
        );
    }
}

impl Screen {
    fn null() -> Screen {
        Screen {
            width: 0,
            height: 0,
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
            staging: vk::Buffer::null(),
            staging_memory: vk::DeviceMemory::null(),
            staging_mapping: std::ptr::null_mut(),
            staging_size: 0,
            descriptor: vk::DescriptorSet::null(),
            initialized: false,
            dirty: false,
            showing: false,
        }
    }

    fn new(
        device: &ash::Device,
        memory_properties: &vk::PhysicalDeviceMemoryProperties,
        pool: vk::DescriptorPool,
        layout: vk::DescriptorSetLayout,
        sampler: vk::Sampler,
        width: u32,
        height: u32,
    ) -> Result<Screen, PresentError> {
        let size = (width as vk::DeviceSize) * (height as vk::DeviceSize) * 4;

        let image = unsafe {
            device.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(vk::Format::R8G8B8A8_UNORM)
                    .extent(vk::Extent3D {
                        width,
                        height,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .initial_layout(vk::ImageLayout::UNDEFINED),
                None,
            )
        }
        .map_err(vk_fail("creating a screen image"))?;

        let requirements = unsafe { device.get_image_memory_requirements(image) };
        let type_index = find_memory_type(
            memory_properties,
            requirements.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        )
        .ok_or_else(|| fail("no device-local memory for a screen image"))?;
        let memory = unsafe {
            device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(requirements.size)
                    .memory_type_index(type_index),
                None,
            )
        }
        .map_err(vk_fail("allocating image memory"))?;
        unsafe { device.bind_image_memory(image, memory, 0) }
            .map_err(vk_fail("binding image memory"))?;

        let view = unsafe {
            device.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(vk::Format::R8G8B8A8_UNORM)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    ),
                None,
            )
        }
        .map_err(vk_fail("creating a screen image view"))?;

        let staging = unsafe {
            device.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size)
                    .usage(vk::BufferUsageFlags::TRANSFER_SRC)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )
        }
        .map_err(vk_fail("creating a staging buffer"))?;

        let staging_requirements = unsafe { device.get_buffer_memory_requirements(staging) };
        let staging_type = find_memory_type(
            memory_properties,
            staging_requirements.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        )
        .ok_or_else(|| fail("no host-visible memory for a staging buffer"))?;
        let staging_memory = unsafe {
            device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(staging_requirements.size)
                    .memory_type_index(staging_type),
                None,
            )
        }
        .map_err(vk_fail("allocating staging memory"))?;
        unsafe { device.bind_buffer_memory(staging, staging_memory, 0) }
            .map_err(vk_fail("binding staging memory"))?;

        // mapped once and kept mapped, the buffer gets written every frame
        let staging_mapping = unsafe {
            device.map_memory(
                staging_memory,
                0,
                staging_requirements.size,
                vk::MemoryMapFlags::empty(),
            )
        }
        .map_err(vk_fail("mapping staging memory"))? as *mut u8;

        let layouts = [layout];
        let descriptors = unsafe {
            device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(pool)
                    .set_layouts(&layouts),
            )
        }
        .map_err(vk_fail("allocating a descriptor set"))?;
        let descriptor = descriptors[0];

        let image_info = [vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        unsafe {
            device.update_descriptor_sets(
                &[vk::WriteDescriptorSet::default()
                    .dst_set(descriptor)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&image_info)],
                &[],
            );
        }

        Ok(Screen {
            width,
            height,
            image,
            memory,
            view,
            staging,
            staging_memory,
            staging_mapping,
            staging_size: staging_requirements.size,
            descriptor,
            initialized: false,
            dirty: false,
            showing: false,
        })
    }

    fn destroy(self, device: &ash::Device, pool: vk::DescriptorPool) {
        if self.image == vk::Image::null() {
            return;
        }
        unsafe {
            let _ = device.free_descriptor_sets(pool, &[self.descriptor]);
            device.destroy_image_view(self.view, None);
            device.destroy_image(self.image, None);
            device.free_memory(self.memory, None);
            device.unmap_memory(self.staging_memory);
            device.destroy_buffer(self.staging, None);
            device.free_memory(self.staging_memory, None);
        }
        let _ = self.staging_size;
    }
}
