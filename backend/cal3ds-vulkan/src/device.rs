// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-device`: Vulkan instance, device, feature and format negotiation, allocator, image memory blocks.
//!
//! Instance, device, queues, features, and memory for images and buffers.
//!
//! What a Vulkan 1.1 device offers beyond that version is used where it is there, except where a driver is
//! known to do it wrong. Images of surfaces share large blocks of memory (`image_memory`), all else has memory
//! of its own.

mod budget;
mod image_memory;
mod instance;
mod open;

pub use budget::{Budget, Tier};

use crate::formats::{Format, FormatTables};
use ash::{ext, vk};
use cal3ds_api::Settings;
use cal3ds_api::host::NativeWindow;
use cal3ds_common::host::host_memory;
use cal3ds_pica::shader_gen::{FormatTraits, Profile};
use cal3ds_video::custom_textures::CustomFormat;
use cal3ds_video::surface::PixelFormat;
use gpu_allocator::MemoryLocation;
use gpu_allocator::vulkan::{Allocation, AllocationCreateDesc, AllocationScheme, Allocator, AllocatorCreateDesc};
use image_memory::{ImageMemory, Place, milliseconds};
use instance::Host;
use open::Opened;
use parking_lot::Mutex;
use std::ffi::CString;
use std::sync::Arc;
use std::time::Instant;

/// What the device can do, after the exceptions for its driver.
#[derive(Clone, Debug, Default)]
pub struct Features {
    pub api_version: u32,
    pub vendor: u32,
    pub device: u32,
    pub driver: vk::DriverId,
    pub driver_version: u32,
    /// Which of our own Turnip drivers this is, by the number in its info string. 0 for any other driver.
    /// From 21 on it has the cure for the hang of the Adreno 650 at runs of draws that share a program.
    pub own_driver_version: u32,
    /// What the driver calls itself, and what it says of its build: Mesa its version and commit, Qualcomm its
    /// build numbers. The second tells builds of one version apart.
    pub driver_name: String,
    pub driver_info: String,
    /// Of the GPU.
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
    /// Always `false` on Android: tilers are very slow at them.
    pub geometry_shader: bool,
    pub clip_distance: bool,
    pub triangle_fan: bool,
    pub multisample: bool,
    pub layered_rendering: bool,
    pub anisotropy: bool,
    /// Without it the shader has to do it.
    pub logic_op: bool,
    /// Shaders may choose an image of an array while they run.
    pub dynamic_image_index: bool,
    /// RenderDoc or Nsight is attached, so objects are worth a name.
    pub debug_tool: bool,
    /// Largest side of a coarse fragment, as log2. 0 without fragment shading rate.
    pub shading_rate_log2: u32,
    /// A pass that this GPU draws in tiles can lose the clear it begins with: an Adreno 722 with Turnip. Where
    /// no draw of the pass goes, the target then keeps what it held some frames before, in stripes or coarse
    /// blocks, in some sessions and not in others (Dead or Alive: Dimensions, Hyrule Warriors Legends). Not
    /// with every pass drawn direct, and not where the clear is a command before the pass. So such a pass gets
    /// its clears twice: as commands first, and as what its tiles begin from, so that they are not loaded.
    pub loses_tile_clears: bool,
    /// Our own driver says that a pass that reads the target it writes is drawn one primitive at a time, so
    /// draws need not read their own target in the pass.
    pub own_pixel_by_primitive: bool,
    /// The driver gains from being given work early, at the end of each larger pass.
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
    /// `None` if it is in a block that it shares with others.
    pub memory: Option<Allocation>,
    pub size: u64,
    place: Option<Place>,
}
#[derive(Debug, Default)]
pub struct Buffer {
    pub handle: vk::Buffer,
    /// Mapped and coherent if it was made for the host: use `mapped_slice`.
    pub memory: Option<Allocation>,
}

pub struct Device {
    pub entry: ash::Entry,
    pub instance: ash::Instance,
    pub physical: vk::PhysicalDevice,
    pub raw: ash::Device,
    pub features: Features,
    /// Sizes for the buffers made at the start.
    pub budget: Budget,
    pub memory: vk::PhysicalDeviceMemoryProperties,
    /// Family and queue. `present` is a second queue of the same family where there is one: handing an image to
    /// the display can block for as long as a frame takes, and nothing may be submitted to that queue meanwhile.
    pub graphics: (u32, vk::Queue),
    pub present: (u32, vk::Queue),
    /// Hold it for `vkQueueSubmit` and `vkQueuePresentKHR` if both queues are the same.
    pub queue_lock: Mutex<()>,
    allocator: Mutex<Option<Allocator>>,
    images: Option<ImageMemory>,
    formats: FormatTables,
    names: Option<ext::debug_utils::Device>,
    host: Host,
}

impl Device {
    /// `driver` is a custom driver loaded by the host (Adreno), otherwise the system's.
    pub fn new(
        window: Option<&NativeWindow>,
        driver: Option<Arc<libloading::Library>>,
        settings: &Settings,
    ) -> Result<Arc<Self>, String> {
        let mut host = Host::new(driver, settings.renderer_debug, settings.dump_command_buffers)?;
        if window.is_some() && !host.shows_windows {
            // SAFETY: nothing was made from it.
            unsafe { host.destroy() };
            return Err("Presentation not supported on this platform".into());
        }
        match Opened::new(&host, settings) {
            Ok(opened) => Self::with(host, opened),
            Err(error) => {
                // SAFETY: `Opened` leaves nothing behind when it fails.
                unsafe { host.destroy() };
                Err(error)
            }
        }
    }

    fn with(host: Host, opened: Opened) -> Result<Arc<Self>, String> {
        let Opened { physical, raw, features, family, queue_count, etc2 } = opened;
        let instance = host.instance.clone();
        // SAFETY: queries, and queues that the device was made with.
        let (memory, graphics, present) = unsafe {
            (
                instance.get_physical_device_memory_properties(physical),
                raw.get_device_queue(family, 0),
                raw.get_device_queue(family, queue_count - 1),
            )
        };
        let installed = host_memory().0;
        let budget = Budget::new(installed);
        if budget.tier != Tier::Standard {
            log::info!(
                target: "Render.Vulkan",
                "Vulkan memory budget ({:?} tier, {:.1} GiB host RAM): upload {} MiB, download {} MiB, stream {} MiB, \
                 uniform {} MiB, image block {} MiB",
                budget.tier, installed as f64 / f64::from(1 << 30), budget.upload >> 20, budget.download >> 20,
                budget.stream >> 20, budget.uniform >> 20, budget.image_block >> 20
            );
        }
        // SAFETY: a query.
        let formats = FormatTables::new(
            |format| unsafe { instance.get_physical_device_format_properties(physical, format) },
            etc2,
        );
        let kept = if formats.etc.is_some() { "can be kept in their blocks" } else { "are decoded (no ETC2)" };
        log::info!(target: "Render.Vulkan", "ETC1 textures {kept}");

        // SAFETY: a query.
        let named = unsafe { instance.get_device_proc_addr(raw.handle(), c"vkSetDebugUtilsObjectNameEXT".as_ptr()) };
        let names = named.is_some().then(|| ext::debug_utils::Device::new(&instance, &raw));

        // From here on `drop` cleans up.
        let mut device = Self {
            entry: host.entry.clone(),
            instance,
            physical,
            raw,
            features,
            budget,
            memory,
            graphics: (family, graphics),
            present: (family, present),
            queue_lock: Mutex::new(()),
            allocator: Mutex::new(None),
            images: None,
            formats,
            names,
            host,
        };
        let allocator = Allocator::new(&AllocatorCreateDesc {
            instance: device.instance.clone(),
            device: device.raw.clone(),
            physical_device: physical,
            debug_settings: Default::default(),
            buffer_device_address: false,
            allocation_sizes: Default::default(),
        });
        *device.allocator.get_mut() = Some(allocator.map_err(|error| format!("No allocator of GPU memory: {error}"))?);

        // The kind of memory for images that are never mapped.
        match find_memory_type(&device.memory, vk::MemoryPropertyFlags::DEVICE_LOCAL, !0, UNUSUAL) {
            Some(kind) => {
                let source = Blocks { device: device.raw.clone(), kind };
                let images = ImageMemory::new(source, kind, budget.image_block);
                device.images =
                    images.inspect_err(|error| log::warn!(target: "Render.Vulkan", "Image memory: {error}")).ok();
            }
            None => log::warn!(target: "Render.Vulkan", "Image memory: no kind of memory found for it, not in use"),
        }
        Ok(Arc::new(device))
    }

    /// Names of the GPUs, for the settings.
    pub fn list() -> Vec<String> {
        let names = Host::new(None, false, false).and_then(|mut host| {
            // SAFETY: queries, and nothing is made from the instance.
            unsafe {
                let devices = host.instance.enumerate_physical_devices();
                let name = |device| name_of(&host.instance.get_physical_device_properties(device));
                let names = devices.map(|devices| devices.into_iter().map(name).collect());
                host.destroy();
                names.map_err(|error| error.to_string())
            }
        });
        names.unwrap_or_else(|error| {
            log::error!(target: "Render.Vulkan", "No list of GPUs: {error}");
            Vec::new()
        })
    }
    pub fn create_surface(&self, window: &NativeWindow) -> Result<vk::SurfaceKHR, vk::Result> {
        instance::create_surface(&self.entry, &self.instance, window)
    }
    /// With `usage` for all but storage. An `Invalid` format has no traits.
    pub fn format(&self, format: PixelFormat) -> &Format {
        const NONE: &Format = &Format {
            transfer: false,
            blit: false,
            attachment: false,
            storage: false,
            needs_conversion: false,
            needs_emulation: false,
            usage: vk::ImageUsageFlags::empty(),
            aspect: vk::ImageAspectFlags::empty(),
            native: vk::Format::UNDEFINED,
        };
        self.formats.pixel.get(format as usize).unwrap_or(NONE)
    }
    pub fn custom_format(&self, format: CustomFormat) -> &Format {
        &self.formats.custom[format as usize]
    }
    /// ETC1 as ETC2 blocks, if the GPU samples them.
    pub fn etc_blocks(&self) -> Option<&Format> {
        self.formats.etc.as_ref()
    }
    /// By PICA type (0..4) and components (1..=4).
    pub fn vertex_format(&self, kind: u32, count: u32) -> &Format {
        assert!((1..=4).contains(&count), "vertex attribute of {count} components");
        &self.formats.vertex[(kind * 4 + count - 1) as usize]
    }
    /// For the shader generators. Its formats are those of [`Self::vertex_format`], by type times 4 plus
    /// components minus 1.
    pub fn profile(&self, settings: &Settings) -> Profile {
        Profile {
            accurate_mul: false,
            clip_planes: self.features.clip_distance,
            geometry_shader: self.features.geometry_shader,
            custom_border_color: self.features.custom_border_color,
            shader_interlock: self.features.fragment_shader_interlock,
            shader_barycentric: self.features.fragment_shader_barycentric,
            blend_minmax_factor: false,
            logic_op: self.features.logic_op,
            disable_spirv_optimizer: settings.disable_spirv_optimizer,
            use_spirv_generator: settings.spirv_shader_gen,
            formats: self.formats.vertex.map(|format| FormatTraits {
                transfer: format.transfer,
                blit: format.blit,
                attachment: format.attachment,
                storage: format.storage,
                needs_conversion: format.needs_conversion,
                needs_emulation: format.needs_emulation,
                usage: format.usage.as_raw(),
                aspect: format.aspect.as_raw(),
                format: format.native.as_raw(),
            }),
        }
    }

    /// Surfaces share large blocks of memory, so that making one is cheap.
    pub fn create_image(&self, info: &vk::ImageCreateInfo<'_>) -> Result<Image, vk::Result> {
        if info.tiling == vk::ImageTiling::OPTIMAL
            && let Some(image) = self.image_in_block(info)?
        {
            return Ok(image);
        }
        // SAFETY: the caller's description, and the image is bound to memory made for it.
        unsafe {
            let handle = self.raw.create_image(info, None)?;
            let requirements = self.raw.get_image_memory_requirements(handle);
            let scheme = AllocationScheme::DedicatedImage(handle);
            let memory = self.allocate(&requirements, scheme, &[vk::MemoryPropertyFlags::DEVICE_LOCAL, ANY]);
            let image = Image { handle, size: requirements.size, memory: memory.ok(), place: None };
            let bound = match &image.memory {
                Some(memory) => self.raw.bind_image_memory(handle, memory.memory(), memory.offset()),
                None => Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY),
            };
            if let Err(error) = bound {
                log::error!(target: "Render.Vulkan", "Failed allocating image with error {error:?}");
                self.destroy_image(image);
                return Err(error);
            }
            Ok(image)
        }
    }

    /// `None` if it is not one for the blocks.
    fn image_in_block(&self, info: &vk::ImageCreateInfo<'_>) -> Result<Option<Image>, vk::Result> {
        let Some(images) = &self.images else { return Ok(None) };
        // SAFETY: as in `create_image`. The place is this image's alone until it is given back.
        unsafe {
            let handle = self.raw.create_image(info, None)?;
            // What it needs, and whether the driver would rather give it memory of its own.
            let mut dedicated = vk::MemoryDedicatedRequirements::default();
            let mut requirements = vk::MemoryRequirements2::default().push_next(&mut dedicated);
            let of_image = vk::ImageMemoryRequirementsInfo2::default().image(handle);
            self.raw.get_image_memory_requirements2(&of_image, &mut requirements);
            let need = requirements.memory_requirements;
            let own = dedicated.prefers_dedicated_allocation | dedicated.requires_dedicated_allocation != vk::FALSE;
            let Some(place) = images.take(&need, own) else {
                self.raw.destroy_image(handle, None);
                return Ok(None);
            };
            let bound = self.raw.bind_image_memory(handle, place.memory, place.offset);
            let image = Image { handle, memory: None, size: need.size, place: Some(place) };
            if bound.is_err() {
                self.destroy_image(image);
                return Ok(None);
            }
            Ok(Some(image))
        }
    }

    /// The GPU must be done with it.
    pub fn destroy_image(&self, image: Image) {
        // SAFETY: made here, and the owner gives it up.
        unsafe { self.raw.destroy_image(image.handle, None) };
        if let (Some(place), Some(images)) = (image.place, &self.images) {
            images.free(place);
        }
        self.free(image.memory);
    }

    /// `host` for memory that the CPU reads and writes at `memory.mapped_slice()`, otherwise the GPU's own.
    pub fn create_buffer(&self, info: &vk::BufferCreateInfo<'_>, host: bool) -> Result<Buffer, vk::Result> {
        use vk::MemoryPropertyFlags as Kind;
        const HOST: Kind = Kind::from_raw(Kind::HOST_VISIBLE.as_raw() | Kind::HOST_COHERENT.as_raw());
        // Coherent always, so that nobody has to flush. Cached is far faster to read.
        let kinds = if host { [HOST | Kind::HOST_CACHED, HOST] } else { [Kind::DEVICE_LOCAL, ANY] };
        // SAFETY: as in `create_image`.
        unsafe {
            let handle = self.raw.create_buffer(info, None)?;
            let requirements = self.raw.get_buffer_memory_requirements(handle);
            let memory = self.allocate(&requirements, AllocationScheme::DedicatedBuffer(handle), &kinds);
            let buffer = Buffer { handle, memory: memory.ok() };
            let bound = match &buffer.memory {
                Some(memory) => self.raw.bind_buffer_memory(handle, memory.memory(), memory.offset()),
                None => Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY),
            };
            if let Err(error) = bound {
                log::error!(target: "Render.Vulkan", "Failed allocating buffer with error {error:?}");
                self.destroy_buffer(buffer);
                return Err(error);
            }
            Ok(buffer)
        }
    }
    /// The GPU must be done with it.
    pub fn destroy_buffer(&self, buffer: Buffer) {
        // SAFETY: made here, and the owner gives it up.
        unsafe { self.raw.destroy_buffer(buffer.handle, None) };
        self.free(buffer.memory);
    }

    /// Memory for one image or buffer, of the first of `kinds` that the driver has some of.
    ///
    /// Never a part of a block of the allocator: `gpu-allocator` 0.27 ignores the sizes it is given for those
    /// and asks for 256 MiB at the first use, on the thread that asks, which a phone with 4 GB does not survive.
    /// What comes here is large, wants memory of its own, or is one of a few buffers.
    fn allocate(
        &self,
        requirements: &vk::MemoryRequirements,
        scheme: AllocationScheme,
        kinds: &[vk::MemoryPropertyFlags],
    ) -> Result<Allocation, vk::Result> {
        let mut left = requirements.memory_type_bits;
        for &kind in kinds {
            // A kind that is used up is passed over.
            while let Some(index) = find_memory_type(&self.memory, kind, left, UNUSUAL) {
                left &= !(1 << index);
                let start = Instant::now();
                let made = self.allocator.lock().as_mut().expect("there until the device goes").allocate(
                    &AllocationCreateDesc {
                        name: "",
                        requirements: vk::MemoryRequirements { memory_type_bits: 1 << index, ..*requirements },
                        location: MemoryLocation::Unknown,
                        linear: matches!(scheme, AllocationScheme::DedicatedBuffer(_)),
                        allocation_scheme: scheme,
                    },
                );
                // The kernel hands memory over at a few hundred megabytes a second, on the thread that asks.
                let time = milliseconds(start.elapsed());
                if time >= 5.0 {
                    let size = requirements.size as f64 / f64::from(1 << 20);
                    log::info!(target: "Render.Vulkan", "Memory: {size:.1} MiB from the driver in {time:.1} ms");
                }
                match made {
                    Ok(memory) => return Ok(memory),
                    Err(error) => log::warn!(target: "Render.Vulkan", "No memory of kind {index}: {error}"),
                }
            }
        }
        Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)
    }
    fn free(&self, memory: Option<Allocation>) {
        if let (Some(memory), Some(allocator)) = (memory, self.allocator.lock().as_mut())
            && let Err(error) = allocator.free(memory)
        {
            log::error!(target: "Render.Vulkan", "Memory was not freed: {error}");
        }
    }

    /// Bytes that surfaces may use before the cache frees old ones: four fifths of the GPU's memory, which is
    /// what the allocator of the C++ takes as its limit.
    pub fn memory_budget(&self) -> u64 {
        let heaps = self.memory.memory_heaps_as_slice().iter();
        let own = heaps.filter(|heap| heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL));
        own.map(|heap| heap.size).max().unwrap_or(0) / 10 * 8
    }
    /// For debugging tools. Does nothing unless one is attached or `renderer_debug` is on.
    pub fn set_name<H: vk::Handle>(&self, handle: H, name: &str) {
        let Some(names) = &self.names else { return };
        let name = CString::new(name.replace('\0', "")).unwrap_or_default();
        let info = vk::DebugUtilsObjectNameInfoEXT::default().object_handle(handle).object_name(&name);
        // SAFETY: a live object of this device.
        if let Err(error) = unsafe { names.set_debug_utils_object_name(&info) } {
            log::debug!(target: "Render.Vulkan", "{name:?} got no name: {error}");
        }
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        // Both free memory of the device, and the first has a thread that uses it.
        self.images = None;
        *self.allocator.get_mut() = None;
        // SAFETY: who made something from the device keeps an `Arc` of it until that is destroyed.
        unsafe {
            self.raw.destroy_device(None);
            self.host.destroy();
        }
    }
}

const ANY: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::empty();
/// Kinds of memory that need special care, or are not real.
const UNUSUAL: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::from_raw(
    vk::MemoryPropertyFlags::PROTECTED.as_raw()
        | vk::MemoryPropertyFlags::LAZILY_ALLOCATED.as_raw()
        | vk::MemoryPropertyFlags::DEVICE_COHERENT_AMD.as_raw()
        | vk::MemoryPropertyFlags::DEVICE_UNCACHED_AMD.as_raw(),
);

/// The first kind of memory with all of `wanted` and none of `excluded`. Bits of `among` say which may be used.
pub fn find_memory_type(
    memory: &vk::PhysicalDeviceMemoryProperties,
    wanted: vk::MemoryPropertyFlags,
    among: u32,
    excluded: vk::MemoryPropertyFlags,
) -> Option<u32> {
    let fits = |flags: vk::MemoryPropertyFlags| flags.contains(wanted) && !flags.intersects(excluded);
    let mut kinds = memory.memory_types_as_slice().iter().zip(0..);
    kinds.find_map(|(kind, index)| (among & 1 << index != 0 && fits(kind.property_flags)).then_some(index))
}

struct Blocks {
    device: ash::Device,
    kind: u32,
}
impl image_memory::Source for Blocks {
    fn allocate(&self, size: u64) -> Result<vk::DeviceMemory, vk::Result> {
        let info = vk::MemoryAllocateInfo::default().allocation_size(size).memory_type_index(self.kind);
        // SAFETY: a kind of memory of this device.
        unsafe { self.device.allocate_memory(&info, None) }
    }
    fn free(&self, memory: vk::DeviceMemory) {
        // SAFETY: from `allocate`, and no image is in it any more.
        unsafe { self.device.free_memory(memory, None) };
    }
}

fn name_of(properties: &vk::PhysicalDeviceProperties) -> String {
    properties.device_name_as_c_str().unwrap_or_default().to_string_lossy().into_owned()
}

impl Features {
    /// The version of the driver as its maker writes it.
    pub fn driver_version_name(&self) -> String {
        // From functions.php of vulkan.gpuinfo.org.
        let version = self.driver_version;
        match self.driver {
            vk::DriverId::NVIDIA_PROPRIETARY => {
                let (major, minor) = (version >> 22 & 0x3FF, version >> 14 & 0xFF);
                format!("{major}.{minor}.{}.{}", version >> 6 & 0xFF, version & 0x3F)
            }
            vk::DriverId::INTEL_PROPRIETARY_WINDOWS => format!("{}.{}", version >> 14, version & 0x3FFF),
            _ => version_name(version),
        }
    }
}

fn version_name(version: u32) -> String {
    // Of all 10 bits, as the drivers use them: `api_version_major` would take 3 of them for the variant.
    format!("{}.{}.{}", version >> 22, version >> 12 & 0x3FF, version & 0xFFF)
}

#[cfg(test)]
mod tests;
