// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-device`: Vulkan instance, device, feature and format negotiation, allocator, image memory blocks.
//!
//! Instance, device, queues, features, and memory for images and buffers.

use crate::formats::Format;
use ash::vk;
use cal3ds_api::Settings;
use cal3ds_api::host::NativeWindow;
use cal3ds_pica::shader_gen::Profile;
use cal3ds_video::custom_textures::CustomFormat;
use cal3ds_video::surface::PixelFormat;
use gpu_allocator::vulkan::Allocation;
use std::sync::Arc;

/// What the device can do, after the exceptions for its driver.
#[derive(Clone, Debug, Default)]
pub struct Features {
    pub api_version: u32,
    pub vendor: u32,
    pub device: u32,
    pub driver: vk::DriverId,
    pub driver_version: u32,
    pub name: String,
    pub pipeline_cache_uuid: [u8; vk::UUID_SIZE],
    pub timeline_semaphore: bool,
    pub extended_dynamic_state: bool,
    pub custom_border_color: bool,
    pub index_type_uint8: bool,
    pub null_descriptor: bool,
    pub fragment_shader_interlock: bool,
    pub fragment_shader_barycentric: bool,
    pub image_format_list: bool,
    pub separate_stencil_usage: bool,
    pub display_timing: bool,
    pub pipeline_library: bool,
    pub pipeline_feedback: bool,
    pub pipeline_cache_control: bool,
    pub shader_stencil_export: bool,
    pub external_memory_host: bool,
    pub geometry_shader: bool,
    pub clip_distance: bool,
    pub triangle_fan: bool,
    pub multisample: bool,
    pub layered_rendering: bool,
    pub anisotropy: bool,
    pub logic_op: bool,
    /// Largest side of a coarse fragment, as log2. 0 without fragment shading rate.
    pub shading_rate_log2: u32,
    /// Turnip loses `vkCmdClearAttachments` in some passes.
    pub loses_tile_clears: bool,
    /// Reads of the pixel a fragment is drawn to are ordered by primitive on this GPU.
    pub own_pixel_by_primitive: bool,
    /// The driver gains from being given work early.
    pub should_flush: bool,
    pub uniform_alignment: u64,
    pub non_coherent_atom: u64,
    pub max_texel_buffer: u64,
    pub vertex_stride_alignment: u32,
    pub host_pointer_alignment: u64,
}

/// Image and its memory. The owner gives it back with [`Device::destroy_image`].
#[derive(Debug, Default)]
pub struct Image {
    pub handle: vk::Image,
    pub memory: Option<Allocation>,
    pub size: u64,
}
#[derive(Debug, Default)]
pub struct Buffer {
    pub handle: vk::Buffer,
    pub memory: Option<Allocation>,
}

pub struct Device {
    pub entry: ash::Entry,
    pub instance: ash::Instance,
    pub physical: vk::PhysicalDevice,
    pub raw: ash::Device,
    pub features: Features,
    /// Family and queue. `present` equals `graphics` on most devices.
    pub graphics: (u32, vk::Queue),
    pub present: (u32, vk::Queue),
    /// Hold it for `vkQueueSubmit` and `vkQueuePresentKHR`: scheduler and present thread share a queue.
    pub queue_lock: parking_lot::Mutex<()>,
    allocator: parking_lot::Mutex<Option<gpu_allocator::vulkan::Allocator>>,
}

impl Device {
    /// `driver` is a custom driver loaded by the host (Adreno), otherwise the system's.
    pub fn new(
        window: Option<&NativeWindow>,
        driver: Option<Arc<libloading::Library>>,
        settings: &Settings,
    ) -> Result<Arc<Self>, String> {
        todo!("vulkan-device")
    }
    /// Names of the GPUs, for the settings.
    pub fn list() -> Vec<String> {
        todo!("vulkan-device")
    }
    pub fn create_surface(&self, window: &NativeWindow) -> Result<vk::SurfaceKHR, vk::Result> {
        todo!("vulkan-device")
    }
    pub fn format(&self, format: PixelFormat) -> &Format {
        todo!("vulkan-device")
    }
    pub fn custom_format(&self, format: CustomFormat) -> &Format {
        todo!("vulkan-device")
    }
    /// ETC1 as ETC2 blocks, if the GPU samples them.
    pub fn etc_blocks(&self) -> Option<&Format> {
        todo!("vulkan-device")
    }
    /// By PICA type (0..4) and components (1..=4).
    pub fn vertex_format(&self, kind: u32, count: u32) -> &Format {
        todo!("vulkan-device")
    }
    /// For the shader generators.
    pub fn profile(&self, settings: &Settings) -> Profile {
        todo!("vulkan-device")
    }
    /// Surfaces share large blocks of memory, so that making one is cheap.
    pub fn create_image(&self, info: &vk::ImageCreateInfo<'_>) -> Result<Image, vk::Result> {
        todo!("vulkan-device")
    }
    pub fn destroy_image(&self, image: Image) {
        todo!("vulkan-device")
    }
    pub fn create_buffer(&self, info: &vk::BufferCreateInfo<'_>, host: bool) -> Result<Buffer, vk::Result> {
        todo!("vulkan-device")
    }
    pub fn destroy_buffer(&self, buffer: Buffer) {
        todo!("vulkan-device")
    }
    /// Bytes that surfaces may use before the cache frees old ones.
    pub fn memory_budget(&self) -> u64 {
        todo!("vulkan-device")
    }
    pub fn set_name<H: vk::Handle>(&self, handle: H, name: &str) {
        todo!("vulkan-device")
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        todo!("vulkan-device")
    }
}
