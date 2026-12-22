// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-blit-helper`: on the GPU of this computer, against the same conversions written for the CPU. Computers
//! without Vulkan pass.
//!
//! These go around `Surface`: they give the passes images of their own.

use super::*;
use crate::Device;
use crate::device::{Buffer, Image};
use crate::scheduler::tests::{assert_no_misuse, device};
use parking_lot::{Mutex, MutexGuard};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

const RGBA8: PixelFormat = PixelFormat::Rgba8;
const D24S8: PixelFormat = PixelFormat::D24S8;
const DEPTH: vk::ImageAspectFlags = vk::ImageAspectFlags::DEPTH;
const STENCIL: vk::ImageAspectFlags = vk::ImageAspectFlags::STENCIL;
const COLOUR: vk::ImageAspectFlags = vk::ImageAspectFlags::COLOR;

struct Texture {
    picture: Picture,
    format: PixelFormat,
    size: (u32, u32),
    view: vk::ImageView,
    stencil: Option<vk::ImageView>,
    framebuffer: Option<vk::Framebuffer>,
}
struct Lab {
    // `Gfx` waits for the GPU, so it goes first, as in `TextureRuntime`.
    gfx: Gfx,
    blits: BlitHelper,
    textures: Vec<(Image, Vec<vk::ImageView>, Option<vk::Framebuffer>)>,
    buffers: Vec<Buffer>,
    device: Arc<Device>,
    _alone: MutexGuard<'static, ()>,
}
impl Lab {
    fn new() -> Option<Self> {
        // See the tests of the render passes.
        static KEEPS_THE_DRIVER: LazyLock<Option<Arc<Device>>> = LazyLock::new(device);
        /// One at a time: a PC may have only 256 MiB of the memory that the stencil buffers are in.
        static ONE: Mutex<()> = Mutex::new(());
        KEEPS_THE_DRIVER.as_ref()?;
        let alone = ONE.lock();
        let device = device()?;
        let mut gfx = Gfx::new(&device);
        let blits = BlitHelper::new(&mut gfx);
        Some(Self { gfx, blits, textures: Vec::new(), buffers: Vec::new(), device, _alone: alone })
    }
    fn texture(&mut self, format: PixelFormat, size: (u32, u32), samples: u32) -> Texture {
        use vk::ImageUsageFlags as Usage;
        let native = self.device.format(format).native;
        let depth = matches!(format, PixelFormat::D16 | D24S8);
        let aspect = self.device.format(format).aspect;
        let target = if depth { Usage::DEPTH_STENCIL_ATTACHMENT } else { Usage::COLOR_ATTACHMENT };
        let stored = if native == vk::Format::R8G8B8A8_UNORM { Usage::STORAGE } else { Usage::empty() };
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(native)
            .extent(vk::Extent3D { width: size.0, height: size.1, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::from_raw(samples))
            .usage(target | stored | Usage::SAMPLED | Usage::TRANSFER_SRC | Usage::TRANSFER_DST);
        let image = self.device.create_image(&info).unwrap();
        let handle = image.handle;
        let view = |aspect_mask| {
            let range = vk::ImageSubresourceRange { aspect_mask, level_count: 1, layer_count: 1, ..Default::default() };
            let info = vk::ImageViewCreateInfo::default()
                .image(handle)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(native)
                .subresource_range(range);
            // SAFETY: destroyed with the lab.
            unsafe { self.device.raw.create_image_view(&info, None).unwrap() }
        };
        let mut views = vec![view(if depth { DEPTH } else { COLOUR })];
        let stencil = (format == D24S8).then(|| view(STENCIL));
        views.extend(stencil);
        let framebuffer = (samples == 1).then(|| {
            views.push(view(aspect));
            let attachments = [*views.last().unwrap()];
            let info = vk::FramebufferCreateInfo::default()
                .render_pass(self.gfx.passes.get(&pass_of(format)))
                .attachments(&attachments)
                .width(size.0)
                .height(size.1)
                .layers(1);
            // SAFETY: as above.
            unsafe { self.device.raw.create_framebuffer(&info, None).unwrap() }
        });
        let picture = Picture {
            image: handle,
            aspect,
            access: Access::MEMORY_READ | Access::MEMORY_WRITE,
            stages: Stages::ALL_COMMANDS,
        };
        self.gfx.scheduler.record(move |device, commands| {
            let ready = picture.barrier((Access::empty(), Layout::UNDEFINED), (picture.access, Layout::GENERAL));
            let (top, all) = (Stages::TOP_OF_PIPE, Stages::ALL_COMMANDS);
            // SAFETY: as above.
            unsafe { device.cmd_pipeline_barrier(commands, top, all, Default::default(), &[], &[], &[ready]) };
        });
        let texture = Texture { picture, format, size, view: views[0], stencil, framebuffer };
        self.textures.push((image, views, framebuffer));
        texture
    }
    fn buffer(&mut self, size: usize) -> usize {
        use vk::BufferUsageFlags as Usage;
        let usage = Usage::TRANSFER_SRC | Usage::TRANSFER_DST | Usage::STORAGE_BUFFER;
        let info = vk::BufferCreateInfo::default().size(size as u64).usage(usage);
        self.buffers.push(self.device.create_buffer(&info, true).unwrap());
        self.buffers.len() - 1
    }
    fn memory(&mut self, buffer: usize) -> &mut [u8] {
        self.buffers[buffer].memory.as_mut().unwrap().mapped_slice_mut().unwrap()
    }
    /// Copies one aspect of an image to or from a buffer.
    fn transfer(&mut self, texture: &Texture, aspect_mask: vk::ImageAspectFlags, buffer: usize, up: bool) {
        let (picture, (width, height), buffer) = (texture.picture, texture.size, self.buffers[buffer].handle);
        self.gfx.end_pass();
        self.gfx.scheduler.record(move |device, commands| {
            let everything = Access::MEMORY_READ | Access::MEMORY_WRITE;
            let all = [vk::MemoryBarrier::default().src_access_mask(everything).dst_access_mask(everything)];
            let copy = [vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers { aspect_mask, layer_count: 1, ..Default::default() })
                .image_extent(vk::Extent3D { width, height, depth: 1 })];
            let (any, none) = (Stages::ALL_COMMANDS | Stages::HOST, vk::DependencyFlags::empty());
            // SAFETY: as above.
            unsafe {
                device.cmd_pipeline_barrier(commands, any, any, none, &all, &[], &[]);
                if up {
                    device.cmd_copy_buffer_to_image(commands, buffer, picture.image, Layout::GENERAL, &copy);
                } else {
                    device.cmd_copy_image_to_buffer(commands, picture.image, Layout::GENERAL, buffer, &copy);
                }
                device.cmd_pipeline_barrier(commands, any, any, none, &all, &[], &[]);
            }
        });
    }
    fn write_words(&mut self, texture: &Texture, aspect: vk::ImageAspectFlags, words: &[u32]) {
        let buffer = self.buffer(words.len() * 4);
        self.memory(buffer)[..words.len() * 4].copy_from_slice(bytemuck::cast_slice(words));
        self.transfer(texture, aspect, buffer, true);
    }
    fn read(&mut self, texture: &Texture, aspect: vk::ImageAspectFlags, bytes: usize) -> Vec<u8> {
        let size = (texture.size.0 * texture.size.1) as usize * bytes;
        let buffer = self.buffer(size);
        self.transfer(texture, aspect, buffer, false);
        self.gfx.finish();
        self.memory(buffer)[..size].to_vec()
    }
    /// RGBA8 as little-endian words.
    fn colour(&mut self, size: (u32, u32), words: &[u32]) -> Texture {
        let texture = self.texture(RGBA8, size, 1);
        self.write_words(&texture, COLOUR, words);
        texture
    }
    fn colours_of(&mut self, texture: &Texture) -> Vec<u32> {
        bytemuck::pod_collect_to_vec(&self.read(texture, COLOUR, 4))
    }
    /// Depth in the upper 24 bits of a value and stencil in the lowest 8.
    fn depth(&mut self, size: (u32, u32), values: &[u32]) -> Texture {
        let texture = self.texture(D24S8, size, 1);
        let float = self.has_float_depth();
        let depth = |value: &u32| if float { (value >> 8) as f32 / 16777215.0 } else { f32::from_bits(value >> 8) };
        let words: Vec<_> = values.iter().map(|value| depth(value).to_bits()).collect();
        self.write_words(&texture, DEPTH, &words);
        let stencil: Vec<_> = values.iter().map(|value| *value as u8).collect();
        let buffer = self.buffer(stencil.len());
        self.memory(buffer)[..stencil.len()].copy_from_slice(&stencil);
        self.transfer(&texture, STENCIL, buffer, true);
        texture
    }
    fn has_float_depth(&self) -> bool {
        self.device.format(D24S8).native == vk::Format::D32_SFLOAT_S8_UINT
    }
    fn depths_of(&mut self, texture: &Texture) -> Vec<u32> {
        let float = self.has_float_depth();
        let depth: Vec<u32> = bytemuck::pod_collect_to_vec(&self.read(texture, DEPTH, 4));
        let stencil = self.read(texture, STENCIL, 1);
        let bits = |word: u32| match float {
            true => (f64::from(f32::from_bits(word)) * 16777215.0).round() as u32,
            false => word & 0xFF_FFFF,
        };
        depth.into_iter().zip(stencil).map(|(depth, stencil)| bits(depth) << 8 | u32::from(stencil)).collect()
    }
    /// Exact, but for one step of the 24 bits where the driver itself is off by that when it reads such an image.
    fn assert_depths(&self, found: &[u32], wanted: &[u32], what: &str) {
        let slack = (self.device.features.driver == vk::DriverId::MESA_LLVMPIPE) as u32;
        assert_eq!(found.len(), wanted.len());
        for (at, (found, wanted)) in found.iter().zip(wanted).enumerate() {
            let near = (found >> 8).abs_diff(wanted >> 8) <= slack && found & 0xFF == wanted & 0xFF;
            assert!(near, "{what}: {found:08X} instead of {wanted:08X} at {at}");
        }
    }
    /// `bytes`: the stencil goes by way of the buffer.
    fn source(&mut self, texture: &Texture, bytes: bool) -> Source {
        let stencil = texture.stencil.map(|view| match bytes {
            true => Stencil::Bytes(self.blits.copy_stencil(&mut self.gfx, texture.picture, texture.size).unwrap()),
            false => Stencil::Sampled(view),
        });
        Source { picture: texture.picture, view: texture.view, stencil }
    }
    fn target(&self, texture: &Texture) -> Target {
        target(&self.gfx, texture.picture, texture.framebuffer.unwrap(), texture.format, texture.size)
    }
}
impl Drop for Lab {
    fn drop(&mut self) {
        self.gfx.finish();
        for (image, views, framebuffer) in self.textures.drain(..) {
            // SAFETY: the GPU is done with all of it.
            unsafe {
                self.device.raw.destroy_framebuffer(framebuffer.unwrap_or_default(), None);
                views.into_iter().for_each(|view| self.device.raw.destroy_image_view(view, None));
            }
            self.device.destroy_image(image);
        }
        self.buffers.drain(..).for_each(|buffer| self.device.destroy_buffer(buffer));
    }
}
fn stored(texture: &Texture) -> Stored {
    Stored { picture: texture.picture, view: texture.view }
}

/// Values that are all different in every byte they can be.
fn noise(count: u32, seed: u32) -> Vec<u32> {
    let mix = |at: u32| (at ^ at >> 15).wrapping_mul(0x2C1B_3C6D);
    (0..count).map(|at| mix(mix(at.wrapping_mul(0x9E37_79B9) ^ seed)) ^ at).collect()
}
/// Noise, with the farthest depth there is all over it, as a cleared depth buffer holds it, and the one before that.
fn depths(count: u32, seed: u32) -> Vec<u32> {
    let mut values = noise(count, seed);
    values.iter_mut().step_by(7).for_each(|value| *value |= 0xFFFF_FF00);
    values.iter_mut().skip(3).step_by(7).for_each(|value| *value = *value & 0xFF | 0xFFFF_FE00);
    values
}
/// D24S8 as RGBA8: the last byte of the console's word first.
fn as_colour(value: u32) -> u32 {
    value.rotate_right(8).swap_bytes()
}
fn copy(src_offset: (u32, u32), dst_offset: (u32, u32), extent: (u32, u32)) -> TextureCopy {
    TextureCopy { src_offset, dst_offset, extent, ..Default::default() }
}
/// What a copy of pixels does to `to`.
fn copied(from: &[u32], from_width: u32, to: &[u32], to_width: u32, copy: &TextureCopy) -> Vec<u32> {
    let mut to = to.to_vec();
    for (x, y) in (0..copy.extent.1).flat_map(|y| (0..copy.extent.0).map(move |x| (x, y))) {
        let source = (copy.src_offset.1 + y) * from_width + copy.src_offset.0 + x;
        to[((copy.dst_offset.1 + y) * to_width + copy.dst_offset.0 + x) as usize] = from[source as usize];
    }
    to
}
const MARK: u32 = 0x1234_5678;

#[test]
fn bytes_of_a_colour() {
    // Stencil in red, then the depth from its highest byte on.
    assert_eq!(as_colour(0xAABB_CCDD).to_le_bytes(), [0xDD, 0xAA, 0xBB, 0xCC]);
}

#[test]
fn depth_and_stencil_to_colour_and_back() {
    let Some(mut lab) = Lab::new() else { return };
    let (from_size, to_size) = ((37, 29), (40, 32));
    let values = depths(37 * 29, 1);
    // Not a multiple of the groups of eight.
    let part = copy((3, 5), (6, 2), (27, 21));
    for bytes in [true, false] {
        let from = lab.depth(from_size, &values);
        let to = lab.colour(to_size, &[as_colour(MARK); 40 * 32]);
        let source = lab.source(&from, bytes);
        lab.blits.depth_to_colour(&mut lab.gfx, false, source, stored(&to), &part);
        let found: Vec<_> = lab.colours_of(&to).into_iter().map(|c| c.swap_bytes().rotate_left(8)).collect();
        let wanted = copied(&values, 37, &[MARK; 40 * 32], 40, &part);
        lab.assert_depths(&found, &wanted, if bytes { "bytes" } else { "sampled" });
        // The source is as it was.
        assert_eq!(lab.depths_of(&from), values);
    }

    if lab.device.features.shader_stencil_export {
        let colours: Vec<_> = values.iter().map(|value| as_colour(*value)).collect();
        let from = lab.colour(from_size, &colours);
        let to = lab.depth(to_size, &[MARK; 40 * 32]);
        let (source, target) = (lab.source(&from, false), lab.target(&to));
        lab.blits.draw_converted(&mut lab.gfx, Fragment::Rgba8ToD24S8, source, &target, &part);
        let found = lab.depths_of(&to);
        lab.assert_depths(&found, &copied(&values, 37, &[MARK; 40 * 32], 40, &part), "back");
    } else {
        eprintln!("not tested, shaders export no stencil here");
    }
    assert_no_misuse();
}

#[test]
fn sixteen_bit_depth_to_two_bytes_and_back() {
    let Some(mut lab) = Lab::new() else { return };
    if lab.device.format(PixelFormat::D16).native != vk::Format::D16_UNORM {
        eprintln!("not tested, there is no 16-bit depth here");
        return;
    }
    // All values there are.
    let size = (256, 256);
    let whole = copy((0, 0), (0, 0), size);
    let colours: Vec<u32> = (0..=0xFFFF_u16).map(|depth| u32::from(depth.swap_bytes()) | 0xFF00_0000).collect();
    let from = lab.colour(size, &colours);
    let depth = lab.texture(PixelFormat::D16, size, 1);
    let (source, target) = (lab.source(&from, false), lab.target(&depth));
    lab.blits.draw_converted(&mut lab.gfx, Fragment::Rg8ToD16, source, &target, &whole);
    let found: Vec<u16> = bytemuck::pod_collect_to_vec(&lab.read(&depth, DEPTH, 2));
    assert!(found.into_iter().eq(0..=0xFFFF));

    let part = copy((13, 100), (50, 7), (101, 67));
    let to = lab.colour(size, &[MARK; 1 << 16]);
    let source = lab.source(&depth, false);
    lab.blits.compute(&mut lab.gfx, Compute::D16ToRg8, source, stored(&to), part.extent, compute_info(&part, [0; 2]));
    assert_eq!(lab.colours_of(&to), copied(&colours, 256, &[MARK; 1 << 16], 256, &part));
    assert_no_misuse();
}

#[test]
fn sixteen_bit_colours() {
    let Some(mut lab) = Lab::new() else { return };
    let native = lab.device.format(PixelFormat::Rgb5A1).native;
    let size = (256, 256);
    // As four channels of the full range.
    let colours: Vec<u32> = (0..=0xFFFF_u32)
        .map(|value| u32::from_le_bytes([12, 8, 4, 0].map(|shift| (value >> shift & 0xF) as u8 * 17)))
        .collect();
    let from = lab.colour(size, &colours);
    let to = lab.texture(PixelFormat::Rgb5A1, size, 1);
    let (source, target) = (lab.source(&from, false), lab.target(&to));
    let whole = copy((0, 0), (0, 0), size);
    lab.blits.draw_converted(&mut lab.gfx, Fragment::Rgba4ToRgb5A1, source, &target, &whole);
    if native == vk::Format::R5G5B5A1_UNORM_PACK16 {
        // The same bits.
        let found: Vec<u16> = bytemuck::pod_collect_to_vec(&lab.read(&to, COLOUR, 2));
        assert!(found.into_iter().eq(0..=0xFFFF));
    } else {
        for (value, found) in lab.colours_of(&to).into_iter().enumerate() {
            let five = |shift: u32| ((value as u32 >> shift & 0x1F) as f32 / 31.0 * 255.0).round() as u8;
            let wanted = [five(11), five(6), five(1), (value as u8 & 1) * 255];
            let near = found.to_le_bytes().into_iter().zip(wanted).all(|(found, wanted)| found.abs_diff(wanted) <= 1);
            assert!(near, "{value:04X}: {found:08X}");
        }
    }
    assert_no_misuse();
}

/// Where a pixel of a surface lies in guest memory, by going through the memory in its order.
fn places(width: u32, height: u32, tiled: bool) -> Vec<(u32, u32)> {
    if !tiled {
        return (0..height).flat_map(|y| (0..width).map(move |x| (x, y))).collect();
    }
    let mut all = Vec::new();
    for (row, column) in (0..height / 8).flat_map(|row| (0..width / 8).map(move |column| (row, column))) {
        for at in 0..64_u32 {
            let bits = |first: u32| (0..3).map(|bit| (at >> (first + 2 * bit) & 1) << bit).sum::<u32>();
            all.push((column * 8 + bits(0), height - 1 - (row * 8 + bits(1))));
        }
    }
    all
}
#[derive(Clone, Copy)]
struct Side {
    size: (u32, u32),
    tiled: bool,
    /// Pixels of the host for one of the guest.
    scale: (u32, u32),
}
impl Side {
    fn host_size(&self) -> (u32, u32) {
        (self.size.0 * self.scale.0, self.size.1 * self.scale.1)
    }
    fn count(&self) -> u32 {
        self.host_size().0 * self.host_size().1
    }
}

/// Guest memory is filled from the source pixel by pixel, and the target is read from it.
#[test]
fn other_layouts_of_the_same_bytes() {
    let Some(mut lab) = Lab::new() else { return };
    let side = |size, tiled, scale| Side { size, tiled, scale };
    // Source, target, the first pixel of the target as one of the source, pixels to fill.
    let cases = [
        (side((64, 32), true, (1, 1)), side((32, 64), true, (1, 1)), 0, 0..2048),
        (side((64, 32), true, (2, 2)), side((32, 32), false, (2, 2)), 700, 5..1000),
        (side((40, 24), false, (3, 3)), side((64, 16), true, (3, 3)), -64, 64..1024),
        // Half the scale of the target along one axis.
        (side((64, 32), true, (1, 2)), side((32, 64), true, (2, 2)), 128, 0..1900),
        // More than the source has.
        (side((16, 16), true, (1, 1)), side((32, 32), true, (2, 2)), -100, 0..1024),
    ];
    for (number, (from, to, delta, pixels)) in cases.into_iter().enumerate() {
        for (compute, bytes) in [
            (Compute::RelayoutColour, false),
            (Compute::RelayoutDepth, false),
            (Compute::RelayoutDepthBytes, true),
            (Compute::RelayoutRgb, false),
        ] {
            let rgb = compute == Compute::RelayoutRgb;
            let depth = matches!(compute, Compute::RelayoutDepth | Compute::RelayoutDepthBytes);
            let texels = depths(from.count(), number as u32);
            let colours: Vec<_> = texels.iter().map(|value| as_colour(*value)).collect();
            let source =
                if depth { lab.depth(from.host_size(), &texels) } else { lab.colour(from.host_size(), &colours) };
            let old = noise(to.count(), 99);
            let target = lab.colour(to.host_size(), &old);
            // With three bytes to a pixel the distance is one of bytes.
            let delta = if rgb { delta * 3 + 1 } else { delta };
            // All but the first host pixels.
            let first = (3, 1);
            let (width, height) = to.host_size();
            let extent = (width - first.0, height - first.1);

            let from_places = places(from.size.0, from.size.1, from.tiled);
            let texel = |pixel: usize, inside: (u32, u32)| {
                let (x, y) = from_places[pixel];
                // The host pixel at the same place in the guest's.
                let at = |inside: u32, from: u32, to: u32| inside * from / to;
                let (x, y) = (
                    x * from.scale.0 + at(inside.0, from.scale.0, to.scale.0),
                    y * from.scale.1 + at(inside.1, from.scale.1, to.scale.1),
                );
                colours[(y * from.host_size().0 + x) as usize].to_le_bytes()
            };
            let mut wanted = old;
            for (index, (x, y)) in places(to.size.0, to.size.1, to.tiled).into_iter().enumerate() {
                if !pixels.contains(&(index as i32)) {
                    continue;
                }
                for inside in (0..to.scale.1).flat_map(|y| (0..to.scale.0).map(move |x| (x, y))) {
                    let (x, y) = (x * to.scale.0 + inside.0, y * to.scale.1 + inside.1);
                    if x < first.0 || y < first.1 {
                        continue;
                    }
                    // Alpha, blue, green, red in guest memory.
                    let guest_bytes: Option<[u8; 4]> = if rgb {
                        let start = index as i32 * 4 + delta;
                        // The shader wants both pixels that the four bytes can come from.
                        let inside_source = start >= 0 && start / 3 + 1 < from_places.len() as i32;
                        let byte = |at: i32| texel(at as usize / 3, inside)[2 - at as usize % 3];
                        inside_source.then(|| [0, 1, 2, 3].map(|at| byte(start + at)))
                    } else {
                        let pixel = usize::try_from(index as i32 + delta).ok();
                        pixel.filter(|pixel| *pixel < from_places.len()).map(|pixel| {
                            let mut bytes = texel(pixel, inside);
                            bytes.reverse();
                            bytes
                        })
                    };
                    if let Some(mut bytes) = guest_bytes {
                        bytes.reverse();
                        wanted[(y * width + x) as usize] = u32::from_le_bytes(bytes);
                    }
                }
            }

            let source = lab.source(&source, bytes);
            let [start, row] = source.stencil.map_or([0; 2], Stencil::at);
            let info = [
                first.0 as i32,
                first.1 as i32,
                extent.0 as i32,
                extent.1 as i32,
                to.scale.0 as i32 * 8,
                from.scale.0 as i32 * 8,
                from.scale.1 as i32 * 8,
                to.size.0 as i32,
                to.size.1 as i32,
                to.tiled as i32,
                from.size.0 as i32,
                from.size.1 as i32,
                from.tiled as i32,
                delta,
                pixels.start,
                pixels.end,
                start,
                row,
            ];
            lab.blits.compute(&mut lab.gfx, compute, source, stored(&target), extent, info);
            let found = lab.colours_of(&target);
            if depth {
                let values = |colours: Vec<u32>| -> Vec<u32> {
                    colours.into_iter().map(|colour| colour.swap_bytes().rotate_left(8)).collect()
                };
                lab.assert_depths(&values(found), &values(wanted), &format!("case {number} {compute:?}"));
            } else {
                assert!(found == wanted, "case {number} {compute:?}");
            }
        }
    }
    assert_no_misuse();
}

#[test]
fn depth_at_the_scale_of_the_console() {
    let Some(mut lab) = Lab::new() else { return };
    let (width, height) = (48, 40);
    let values = depths(width * height * 9, 7);
    let from = lab.depth((width * 3, height * 3), &values);
    let rect = Rect { left: 8, bottom: 16, right: 40, top: 32 };
    let buffer_copy = BufferTextureCopy { buffer_offset: 256, buffer_size: 32 * 16 * 4, rect, level: 0 };
    let buffer = lab.buffer(4096);
    lab.memory(buffer)[..4096].fill(0xEE);
    let handle = lab.buffers[buffer].handle;
    let source = lab.source(&from, true);
    lab.blits.depth_into(&mut lab.gfx, source, (width, height), handle, &buffer_copy);
    lab.gfx.finish();
    let found: Vec<u32> = bytemuck::pod_collect_to_vec(&lab.memory(buffer)[256..][..32 * 16 * 4]);
    // The first of the host's pixels of each.
    let wanted: Vec<_> = (16..32)
        .flat_map(|y| (8..40).map(move |x| (x, y)))
        .map(|(x, y)| values[(y * 3 * width * 3 + x * 3) as usize])
        .collect();
    lab.assert_depths(&found, &wanted, "bytes");
    let memory = &lab.memory(buffer)[..4096];
    assert!(memory[..256].iter().chain(&memory[256 + 2048..]).all(|byte| *byte == 0xEE));

    // Sampled at the corner of a pixel, which may give either side of it: one colour for each shows the part is right.
    let values: Vec<_> =
        (0..width * height).map(|at| if at / width < 24 { 0x4000_0011 } else { 0x8000_0022 }).collect();
    let from = lab.depth((width, height), &values);
    let source = lab.source(&from, false);
    lab.blits.depth_into(&mut lab.gfx, source, (width, height), handle, &buffer_copy);
    lab.gfx.finish();
    let found: Vec<u32> = bytemuck::pod_collect_to_vec(&lab.memory(buffer)[256..][..2048]);
    lab.assert_depths(&found[..7 * 32], &[0x4000_0011; 7 * 32], "sampled");
    lab.assert_depths(&found[9 * 32..], &[0x8000_0022; 7 * 32], "sampled");
    assert_no_misuse();
}

#[test]
fn depth_blits_scale_depth_and_stencil() {
    let Some(mut lab) = Lab::new() else { return };
    if !lab.device.features.shader_stencil_export {
        eprintln!("not tested, shaders export no stencil here");
        return;
    }
    let values = depths(32 * 24, 3);
    for bytes in [true, false] {
        let from = lab.depth((32, 24), &values);
        let to = lab.depth((64, 64), &[MARK; 64 * 64]);
        let blit = TextureBlit {
            src_rect: Rect { left: 4, bottom: 2, right: 20, top: 18 },
            dst_rect: Rect { left: 10, bottom: 20, right: 42, top: 52 },
            ..Default::default()
        };
        let (source, target) = (lab.source(&from, bytes), lab.target(&to));
        lab.blits.draw_depth(&mut lab.gfx, source, (32, 24), &target, &blit);
        let mut wanted = vec![MARK; 64 * 64];
        for (x, y) in (0..32).flat_map(|y| (0..32).map(move |x| (x, y))) {
            wanted[(y + 20) * 64 + x + 10] = values[(y / 2 + 2) * 32 + x / 2 + 4];
        }
        let found = lab.depths_of(&to);
        lab.assert_depths(&found, &wanted, if bytes { "bytes" } else { "sampled" });
    }
    assert_no_misuse();
}

#[test]
fn filters_scale_the_part_they_are_given() {
    let Some(mut lab) = Lab::new() else { return };
    let filters = [Fragment::Bicubic, Fragment::ScaleForce, Fragment::Xbrz, Fragment::Mmpx, Fragment::Refine];
    // Four fields, opaque.
    let field = |x: u32, y: u32| {
        [0xFF20_4060, 0xFFE0_1010, 0xFF10_D030, 0xFFF0_F0F0][((x >= 16) as usize) + 2 * (y >= 16) as usize]
    };
    let base: Vec<_> = (0..32).flat_map(|y| (0..32).map(move |x| (x, y))).map(|(x, y)| field(x, y)).collect();
    let blit = TextureBlit {
        src_rect: Rect { left: 8, bottom: 4, right: 32, top: 28 },
        dst_rect: Rect { left: 24, bottom: 12, right: 96, top: 84 },
        ..Default::default()
    };
    let mut pictures = HashMap::new();
    for fragment in filters {
        let from = lab.colour((32, 32), &base);
        let to = lab.colour((96, 96), &[MARK; 96 * 96]);
        let (source, target) = (lab.source(&from, false), lab.target(&to));
        lab.blits.draw_filtered(&mut lab.gfx, fragment, RGBA8, source, (32, 32), &target, &blit, 3.0);
        for (at, found) in lab.colours_of(&to).into_iter().enumerate() {
            let (x, y) = (at as u32 % 96, at as u32 / 96);
            if x < 24 || !(12..84).contains(&y) {
                assert_eq!(found, MARK, "{fragment:?} outside at {x},{y}");
            } else if x.abs_diff(48) > 9 && y.abs_diff(48) > 9 && x < 90 {
                let wanted = field(x / 3, y / 3).to_le_bytes();
                let near = found.to_le_bytes().into_iter().zip(wanted).all(|(a, b)| a.abs_diff(b) <= 1);
                assert!(near, "{fragment:?} at {x},{y}: {found:08X}");
            }
        }

        // Each is a filter of its own.
        let from = lab.colour((32, 32), &noise(1024, 5).iter().map(|value| value | 0xFF00_0000).collect::<Vec<_>>());
        let source = lab.source(&from, false);
        let target = lab.target(&to);
        lab.blits.draw_filtered(&mut lab.gfx, fragment, RGBA8, source, (32, 32), &target, &blit, 3.0);
        let same = pictures.insert(lab.colours_of(&to), fragment);
        assert_eq!(same, None, "{fragment:?}");
    }
    assert_no_misuse();
}

/// The curve of the shader, on the CPU.
#[test]
fn bicubic_is_the_b_spline() {
    let Some(mut lab) = Lab::new() else { return };
    let base: Vec<_> = noise(64, 11).iter().map(|value| value | 0xFF00_0000).collect();
    let from = lab.colour((8, 8), &base);
    let to = lab.colour((32, 32), &[0; 1024]);
    let whole = |size| Rect { left: 0, bottom: 0, right: size, top: size };
    let blit = TextureBlit { src_rect: whole(8), dst_rect: whole(32), ..Default::default() };
    let (source, target) = (lab.source(&from, false), lab.target(&to));
    lab.blits.draw_filtered(&mut lab.gfx, Fragment::Bicubic, RGBA8, source, (8, 8), &target, &blit, 4.0);
    let weights = |t: f32| {
        let u = 1.0 - t;
        [u * u * u, 3.0 * t * t * t - 6.0 * t * t + 4.0, 3.0 * u * u * u - 6.0 * u * u + 4.0, t * t * t]
            .map(|w| w / 6.0)
    };
    for (at, found) in lab.colours_of(&to).into_iter().enumerate() {
        let place = |at: usize| (at as f32 + 0.5) / 4.0 - 0.5;
        let (x, y) = (place(at % 32), place(at / 32));
        let mut sum = [0.0; 4];
        for (row, down) in weights(y - y.floor()).into_iter().enumerate() {
            for (column, across) in weights(x - x.floor()).into_iter().enumerate() {
                let texel = |place: f32, step: usize| (place.floor() as i32 - 1 + step as i32).clamp(0, 7) as usize;
                let colour = base[texel(y, row) * 8 + texel(x, column)].to_le_bytes();
                sum.iter_mut().zip(colour).for_each(|(sum, channel)| *sum += down * across * f32::from(channel));
            }
        }
        // The GPU places samples in steps of 1/256 of a texel.
        let near = found.to_le_bytes().into_iter().zip(sum).all(|(a, b)| (f32::from(a) - b).abs() < 4.0);
        assert!(near, "at {at}: {:?} instead of {sum:?}", found.to_le_bytes());
    }
    assert_no_misuse();
}

#[test]
fn all_samples_are_converted_and_averaged() {
    let Some(mut lab) = Lab::new() else { return };
    if !lab.device.features.multisample {
        eprintln!("not tested, there is no multisampling here");
        return;
    }
    let size = (24, 16);
    let depth = lab.texture(D24S8, size, 4);
    let colours = lab.texture(RGBA8, size, 4);
    let resolved = lab.colour(size, &[MARK; 24 * 16]);
    let (depth_image, colour_image) = (depth.picture, colours.picture);
    lab.gfx.scheduler.record(move |device, commands| {
        let range = |aspect_mask| {
            [vk::ImageSubresourceRange { aspect_mask, level_count: 1, layer_count: 1, ..Default::default() }]
        };
        let value = vk::ClearDepthStencilValue { depth: 0.25, stencil: 0x5A };
        let grey = vk::ClearColorValue { float32: [0.2; 4] };
        let all =
            [vk::MemoryBarrier::default().src_access_mask(depth_image.access).dst_access_mask(depth_image.access)];
        let (any, none) = (Stages::ALL_COMMANDS, vk::DependencyFlags::empty());
        // SAFETY: as above.
        unsafe {
            let image = depth_image.image;
            device.cmd_clear_depth_stencil_image(commands, image, Layout::GENERAL, &value, &range(depth_image.aspect));
            device.cmd_clear_color_image(commands, colour_image.image, Layout::GENERAL, &grey, &range(COLOUR));
            device.cmd_pipeline_barrier(commands, any, any, none, &all, &[], &[]);
        }
    });
    let source = lab.source(&depth, false);
    let part = copy((0, 0), (8, 0), (16, 16));
    lab.blits.depth_to_colour(&mut lab.gfx, true, source, stored(&colours), &part);
    resolve(&mut lab.gfx, colours.picture, resolved.picture, size);
    for (at, found) in lab.colours_of(&resolved).into_iter().enumerate() {
        if at % 24 < 8 {
            assert_eq!(found, 0x3333_3333, "at {at}");
        } else {
            // 0.25 is one of two values next to it with 24 bits.
            lab.assert_depths(&[found.swap_bytes().rotate_left(8)], &[0x4000_005A], "resolved");
        }
    }
    assert_no_misuse();
}

#[test]
fn stencil_that_does_not_fit_is_sampled() {
    let Some(mut lab) = Lab::new() else { return };
    let size = (512, 512);
    let capacity = lab.blits.stencil.size();
    let from = lab.depth(size, &depths(512 * 512, 2));
    let mut copy_of = |size| lab.blits.copy_stencil(&mut lab.gfx, from.picture, size);
    let half = (capacity / 2) as u32;
    assert_eq!(copy_of((half / 2 + 1, 2)), None);
    assert_eq!(copy_of((0, 4)), None);
    // Round and round, without two copies in one place before the GPU is done.
    let mut used = 0;
    let mut last = 0;
    let mut began_again = 0;
    while used < 3 * capacity {
        let [first, row] = copy_of(size).unwrap();
        assert!(row == 512 && first % 4 == 0 && first as u64 + 512 * 512 <= capacity);
        began_again += (first < last) as u32;
        last = first;
        used += 512 * 512;
    }
    assert!(began_again >= 2);
    lab.gfx.finish();
    assert_no_misuse();
}

#[test]
fn rectangles() {
    let rect = Rect { left: 10_u32, top: 40, right: 30, bottom: 20 };
    assert_eq!(part_of(&rect, (40, 80)), [0.5, 0.25, 0.25, 0.25]);
    // Upside down it is the same area.
    let turned = Rect { left: 30, top: 20, right: 10, bottom: 40 };
    let area = area_of(&rect);
    assert_eq!((area.offset.x, area.offset.y, area.extent.width, area.extent.height), (10, 20, 20, 20));
    assert_eq!(area_of(&turned), area);
}
