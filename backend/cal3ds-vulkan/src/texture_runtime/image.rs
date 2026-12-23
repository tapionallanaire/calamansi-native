// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-texture-runtime`: one image with its views, and whether the driver compresses images of its kind.

use super::View;
use crate::Device;
use crate::device::Image;
use crate::scheduler::fatal;
use ash::vk;
use cal3ds_common::logging::Experiment;
use parking_lot::Mutex;
use std::sync::Arc;

const LOG: &str = "Render.Vulkan";

/// What the images of a surface are made with, so that another of the same kind can be made and take the place of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Kind {
    pub format: vk::Format,
    pub aspect: vk::ImageAspectFlags,
    pub usage: vk::ImageUsageFlags,
    pub flags: vk::ImageCreateFlags,
    pub levels: u32,
    /// The image says which formats its views have, for one that has some of another kind.
    pub format_list: bool,
    /// Whether the stencil of a depth and stencil image is declared as sampled where `usage` says sampled. Without it,
    /// where the device can tell the two apart, only the depth is. See `TextureRuntime::make_stencil_sampleable`.
    pub stencil_sampled: bool,
}
impl Kind {
    /// For the images that pictures are averaged in.
    pub fn plain(levels: u32) -> Self {
        use vk::ImageUsageFlags as Usage;
        Self {
            format: vk::Format::R8G8B8A8_UNORM,
            aspect: vk::ImageAspectFlags::COLOR,
            usage: Usage::TRANSFER_SRC | Usage::TRANSFER_DST | Usage::SAMPLED,
            flags: vk::ImageCreateFlags::empty(),
            levels,
            format_list: false,
            stencil_sampled: true,
        }
    }
    pub fn is_colour(&self) -> bool {
        self.aspect.contains(vk::ImageAspectFlags::COLOR)
    }
    /// Whether a new image is written once in full when it is made, see `record::init`. Not one of blocks, which cannot
    /// be cleared and is uploaded whole.
    pub fn is_written_when_new(&self) -> bool {
        !is_of_blocks(self.format) && !Experiment::UnwrittenImages.on()
    }
}

/// An image, its views and a framebuffer of it alone. The GPU must be done with it when it is dropped: the runtime's
/// `retire_images` sees to that.
pub(super) struct Handle {
    device: Arc<Device>,
    image: Image,
    format: vk::Format,
    aspect: vk::ImageAspectFlags,
    views: [vk::ImageView; 6],
    pub framebuffer: vk::Framebuffer,
    pub width: u32,
    pub height: u32,
    pub levels: u32,
    /// Six for a cube.
    pub layers: u32,
}
impl Handle {
    /// `name` is for debugging tools and is only asked for when there is one.
    pub fn new(
        device: &Arc<Device>,
        kind: &Kind,
        (width, height): (u32, u32),
        samples: u8,
        name: impl FnOnce() -> String,
    ) -> Self {
        use vk::ImageUsageFlags as Usage;
        const FORMATS: [vk::Format; 2] = [vk::Format::R8G8B8A8_UNORM, vk::Format::R32_UINT];
        let features = &device.features;
        let is_cube = kind.flags.contains(vk::ImageCreateFlags::CUBE_COMPATIBLE) && features.layered_rendering;
        let layers = if is_cube { 6 } else { 1 };

        let mut formats = vk::ImageFormatListCreateInfo::default().view_formats(&FORMATS);
        // What the stencil is used for, where that is less than what the depth is used for.
        let of_stencil = kind.usage & !(Usage::SAMPLED | Usage::INPUT_ATTACHMENT);
        let mut stencil = vk::ImageStencilUsageCreateInfo::default().stencil_usage(of_stencil);
        let flags = if is_cube { kind.flags } else { kind.flags & !vk::ImageCreateFlags::CUBE_COMPATIBLE };
        let mut info = vk::ImageCreateInfo::default()
            .flags(flags)
            .image_type(vk::ImageType::TYPE_2D)
            .format(kind.format)
            .extent(vk::Extent3D { width, height, depth: 1 })
            .mip_levels(kind.levels)
            .array_layers(layers)
            .samples(vk::SampleCountFlags::from_raw(samples.into()))
            .usage(kind.usage);
        if kind.format_list {
            info = info.push_next(&mut formats);
        } else if !kind.stencil_sampled
            && features.separate_stencil_usage
            && kind.aspect.contains(vk::ImageAspectFlags::STENCIL)
            && of_stencil != kind.usage
        {
            info = info.push_next(&mut stencil);
        }
        let image = device.create_image(&info).unwrap_or_else(|error| fatal("Failed allocating image", error));
        report_compression(device, &info);

        let mut handle = Self {
            device: device.clone(),
            image,
            format: kind.format,
            aspect: kind.aspect,
            views: Default::default(),
            framebuffer: vk::Framebuffer::null(),
            width,
            height,
            levels: kind.levels,
            layers,
        };
        let view = handle.view(View::Sample);
        if features.debug_tool {
            let name = name();
            if !name.is_empty() {
                device.set_name(handle.image(), &name);
                device.set_name(view, &format!("{name} View({:?})", kind.aspect));
            }
        }
        handle
    }
    pub fn image(&self) -> vk::Image {
        self.image.handle
    }
    /// Made when it is first asked for.
    pub fn view(&mut self, view: View) -> vk::ImageView {
        // The view for sampling is the one to draw to as well, where it has only that level.
        let view = if view == View::Mip0 && self.levels == 1 && self.layers == 1 { View::Sample } else { view };
        let made = &mut self.views[view as usize];
        if *made != vk::ImageView::null() {
            return *made;
        }
        let view_type = match (self.layers, view) {
            (1, _) => vk::ImageViewType::TYPE_2D,
            (_, View::Sample) => vk::ImageViewType::CUBE,
            _ => vk::ImageViewType::TYPE_2D_ARRAY,
        };
        let aspect = match view {
            View::Depth => vk::ImageAspectFlags::DEPTH,
            View::Stencil => vk::ImageAspectFlags::STENCIL,
            _ => self.aspect,
        };
        let level_count = if matches!(view, View::Mip0 | View::Storage) { 1 } else { vk::REMAINING_MIP_LEVELS };
        let alpha = if view == View::Opaque { vk::ComponentSwizzle::ONE } else { vk::ComponentSwizzle::IDENTITY };
        let info = vk::ImageViewCreateInfo::default()
            .image(self.image.handle)
            .view_type(view_type)
            .format(if view == View::Storage { vk::Format::R32_UINT } else { self.format })
            .components(vk::ComponentMapping::default().a(alpha))
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: aspect,
                base_mip_level: 0,
                level_count,
                base_array_layer: 0,
                layer_count: vk::REMAINING_ARRAY_LAYERS,
            });
        // SAFETY: a view of the image next to it, destroyed with it.
        *made = unsafe { self.device.raw.create_image_view(&info, None) }
            .unwrap_or_else(|error| fatal("An image view cannot be created", error));
        *made
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the GPU is done with them. Null handles are ignored.
        unsafe {
            self.device.raw.destroy_framebuffer(self.framebuffer, None);
            for view in self.views {
                self.device.raw.destroy_image_view(view, None);
            }
        }
        self.device.destroy_image(std::mem::take(&mut self.image));
    }
}

pub(super) fn is_of_blocks(format: vk::Format) -> bool {
    (vk::Format::BC1_RGB_UNORM_BLOCK.as_raw()..=vk::Format::ASTC_12X12_SRGB_BLOCK.as_raw()).contains(&format.as_raw())
}
/// Bytes of a pixel, or of a block, of the formats that surfaces have (`formats`). 0 for no format.
pub(super) fn block_bytes(format: vk::Format) -> u32 {
    use vk::Format as F;
    match format {
        F::UNDEFINED => 0,
        F::R5G5B5A1_UNORM_PACK16 | F::R5G6B5_UNORM_PACK16 | F::R4G4B4A4_UNORM_PACK16 | F::D16_UNORM => 2,
        F::B8G8R8_UNORM => 3,
        F::R8G8B8A8_UNORM | F::X8_D24_UNORM_PACK32 | F::D32_SFLOAT | F::D24_UNORM_S8_UINT => 4,
        F::D32_SFLOAT_S8_UINT => 5,
        F::BC1_RGBA_UNORM_BLOCK | F::ETC2_R8G8B8_UNORM_BLOCK => 8,
        _ if is_of_blocks(format) => 16,
        _ => unreachable!("no surface is of the format {format:?}"),
    }
}

/// The colour format that a plain image of a depth format's size is measured with.
fn plain_twin(format: vk::Format) -> vk::Format {
    match format {
        vk::Format::D16_UNORM => vk::Format::R16_UINT,
        vk::Format::D32_SFLOAT_S8_UINT => vk::Format::R32G32_UINT,
        _ => vk::Format::R32_UINT,
    }
}

/// Says in the log, once for each kind of render target, whether the driver compresses it.
///
/// The kind is probed at 1024x1024, where the metadata of compression (about a 256th of the pixels' bytes) is clearly
/// more than what sizes are rounded to. A colour image is held against the same image with views of any format, which a
/// driver cannot compress. A depth image keeps its compression that way (it has no other format to be viewed as), so it
/// is held against a plain colour image of as many bytes a pixel, plus the buffer Turnip keeps with every depth image for
/// its early depth test (LRZ: 16 bits for each block of 8x8, rows and columns in 32s). The compression of the depth
/// buffer on the Adreno 610 is what this is for: unknown for both drivers there.
fn report_compression(device: &Device, info: &vk::ImageCreateInfo<'_>) {
    use vk::ImageUsageFlags as Usage;
    type Seen = (vk::Format, Usage, vk::ImageCreateFlags, bool);
    static SEEN: Mutex<Vec<Seen>> = Mutex::new(Vec::new());
    const SIDE: u32 = 1024;

    if info.mip_levels != 1
        || info.samples != vk::SampleCountFlags::TYPE_1
        || !info.usage.intersects(Usage::COLOR_ATTACHMENT | Usage::DEPTH_STENCIL_ATTACHMENT)
    {
        return;
    }
    {
        let mut seen = SEEN.lock();
        let kind = (info.format, info.usage, info.flags, !info.p_next.is_null());
        if seen.len() >= 16 || seen.contains(&kind) {
            return;
        }
        seen.push(kind);
    }
    let measure = |probe: vk::ImageCreateInfo<'_>| {
        let probe = probe.extent(vk::Extent3D { width: SIDE, height: SIDE, depth: 1 });
        // SAFETY: the image never gets memory and is gone at once.
        unsafe {
            let Ok(image) = device.raw.create_image(&probe, None) else { return 0 };
            let size = device.raw.get_image_memory_requirements(image).size;
            device.raw.destroy_image(image, None);
            size
        }
    };
    let is_depth = info.usage.contains(Usage::DEPTH_STENCIL_ATTACHMENT);
    let size = measure(*info);
    let mut plain_info = *info;
    plain_info.p_next = std::ptr::null();
    plain_info.flags |= vk::ImageCreateFlags::MUTABLE_FORMAT;
    if is_depth {
        plain_info.format = plain_twin(info.format);
        plain_info.usage = Usage::COLOR_ATTACHMENT | Usage::TRANSFER_SRC | Usage::TRANSFER_DST;
    }
    let plain = measure(plain_info);
    let of_early_test = if is_depth && device.features.driver == vk::DriverId::MESA_TURNIP {
        let blocks = u64::from(SIDE.div_ceil(8).next_multiple_of(32));
        blocks * blocks * 2
    } else {
        0
    };
    log::info!(
        target: LOG,
        "Images: {:?} targets like one of {}x{} ({:?}{}): at 1024x1024 {} KiB, a plain image {} KiB{}: {}",
        info.format,
        info.extent.width,
        info.extent.height,
        info.usage,
        if info.p_next.is_null() { "" } else { ", with its stencil's own use or a list of view formats" },
        size / 1024,
        plain / 1024,
        match of_early_test {
            0 => String::new(),
            bytes => format!(" and {} KiB for the early depth test", bytes / 1024),
        },
        compression(is_depth, size, plain, of_early_test)
    );
}
/// Sizes of 0 are not known.
pub(super) fn compression(is_depth: bool, size: u64, plain: u64, of_early_test: u64) -> &'static str {
    /// What is left of a depth image without compression is what the bookkeeping of the depth-test buffer and the
    /// rounding to pages come to (4 KiB at most). The metadata of compression at this size is 8 KiB or more.
    const LEFT_WITH_METADATA: u64 = 6 * 1024;
    let is_compressed = match (is_depth, of_early_test) {
        _ if size == 0 || plain == 0 => return "not known",
        (false, _) => size > plain,
        (true, 0) => return "see the sizes (the depth-test buffer of this driver is not known)",
        (true, extra) => size.saturating_sub(plain + extra) >= LEFT_WITH_METADATA,
    };
    if is_compressed { "compressed" } else { "not compressed" }
}
