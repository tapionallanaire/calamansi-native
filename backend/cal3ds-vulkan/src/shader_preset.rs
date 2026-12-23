// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-shader-preset`: RetroArch shader presets through librashader.
//!
//! Runs RetroArch shader presets (`.slangp`, as libretro's shader packs have them) over the screens. librashader is an
//! optional addition to the app and loaded at run time: without it no preset loads. Each screen has a filter chain of its
//! own, as presets keep frames of their own.
//!
//! A preset reads a screen the way it is shown (upright, where the console's own image of it lies on its side): the
//! renderer draws it so into [`ShaderPreset::source`] first.

mod librashader;

use crate::Gfx;
use crate::device::{Device, Image};
use crate::present::COLOUR;
use crate::scheduler::fatal;
use ash::vk;
use librashader::{ChainOptions, DeviceHandles, FrameOptions, Handle, ImageHandle, Library, VERSION};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, mpsc};
use vk::{AccessFlags as Access, ImageLayout as Layout, PipelineStageFlags as Stage};

const LOG: &str = "Render.Vulkan";
const OUTPUT_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;

/// Whether the app can run presets at all.
pub fn is_supported() -> bool {
    Library::get().is_ok()
}

/// An image that a preset reads or draws.
struct Picture {
    image: Image,
    view: vk::ImageView,
    /// Null for what a preset draws: librashader makes its own.
    framebuffer: vk::Framebuffer,
    width: u32,
    height: u32,
}

/// The owner waits for the GPU before it drops this.
pub struct ShaderPreset {
    library: &'static Library,
    device: Arc<Device>,
    /// Of what the presets read: the pictures are drawn with the pipelines for the windows, so they have the format of the
    /// windows' images.
    format: vk::Format,
    pass: vk::RenderPass,
    /// Top and bottom screen, as in the two below.
    chains: [Handle; 2],
    sources: [Option<Picture>; 2],
    outputs: [Option<Picture>; 2],
    /// For the presets that change with time.
    frame: usize,
}

impl ShaderPreset {
    /// Waits for the GPU.
    pub fn load(gfx: &mut Gfx, preset: &Path, format: vk::Format) -> Result<Self, String> {
        Self::with_library(Library::get()?, gfx, preset, format)
    }
    fn with_library(library: &'static Library, gfx: &mut Gfx, path: &Path, format: vk::Format) -> Result<Self, String> {
        // A preset is used up by making a chain, so each screen needs one.
        let mut first = library.read_preset(path)?;
        let second = library.read_preset(path).inspect_err(|_| {
            // SAFETY: made above, and given up. There is nothing to do about an error.
            let _ = library.check(unsafe { (library.free_preset)(&mut first) });
        })?;

        let device = gfx.device.clone();
        let handles = DeviceHandles {
            physical: device.physical,
            instance: device.instance.handle(),
            device: device.raw.handle(),
            queue: device.graphics.1,
            entry: device.entry.static_fn().get_instance_proc_addr,
        };
        let options = ChainOptions {
            version: VERSION,
            // Frames whose work may still be on the GPU while the next ones are recorded.
            frames_in_flight: 6,
            disable_cache: true,
            ..Default::default()
        };
        // The first work of the chains goes into a command buffer of its own, which the GPU carries out before they are
        // used. librashader asks for both.
        gfx.finish();
        let (sender, made) = mpsc::channel();
        gfx.scheduler.record(move |_, commands| {
            let made = [first, second].map(|mut preset| {
                let mut chain = Handle::NULL;
                // SAFETY: handles of a device that outlives the chain, and a command buffer that is being recorded.
                let error = unsafe { (library.create_chain)(&mut preset, handles, commands, &options, &mut chain) };
                library.check(error).map(|()| chain)
            });
            let _ = sender.send(made);
        });
        gfx.finish();
        let made = made.recv().expect("the command was carried out");
        let pass = create_pass(&device, format).unwrap_or_else(|error| fatal("Shader preset: no render pass", error));
        // From here on `drop` cleans up.
        let new = Self {
            library,
            device,
            format,
            pass,
            chains: made.each_ref().map(|chain| *chain.as_ref().unwrap_or(&Handle::NULL)),
            sources: [None, None],
            outputs: [None, None],
            frame: 0,
        };
        for chain in made {
            chain?;
        }
        log::info!(target: LOG, "Shader preset {} loaded", path.display());
        Ok(new)
    }

    /// Pass and framebuffer that a screen (0 top, 1 bottom) is drawn to before each [`Self::run`].
    pub fn source(
        &mut self,
        gfx: &mut Gfx,
        screen: usize,
        width: u32,
        height: u32,
    ) -> (vk::RenderPass, vk::Framebuffer) {
        ensure(&mut self.sources[screen], gfx, (width, height), self.format, Some(self.pass));
        // The preset may still read the picture before. The C++ has this, and the barrier behind the pass, as
        // dependencies of the pass, which then is not compatible with the one that the pipelines were made for.
        gfx.end_pass();
        gfx.scheduler.record(|raw, commands| {
            let none = vk::DependencyFlags::empty();
            // SAFETY: outside of a pass.
            unsafe {
                raw.cmd_pipeline_barrier(
                    commands,
                    Stage::FRAGMENT_SHADER,
                    Stage::COLOR_ATTACHMENT_OUTPUT,
                    none,
                    &[],
                    &[],
                    &[],
                )
            };
        });
        let source = self.sources[screen].as_ref().expect("just made");
        (self.pass, source.framebuffer)
    }

    /// Records running the preset of a screen over its source, into an image of that size, which is in the general layout
    /// afterwards. `None` where the preset cannot run.
    pub fn run(&mut self, gfx: &mut Gfx, screen: usize, width: u32, height: u32) -> Option<vk::ImageView> {
        let source = self.sources.get(screen)?.as_ref()?;
        if width == 0 || height == 0 {
            return None;
        }
        let input = source.as_handle(self.format);
        ensure(&mut self.outputs[screen], gfx, (width, height), OUTPUT_FORMAT, None);
        let output = self.outputs[screen].as_ref().expect("just made");
        let target = output.as_handle(OUTPUT_FORMAT);

        let options = FrameOptions {
            version: VERSION,
            frame_direction: 1,
            total_subframes: 1,
            current_subframe: 1,
            frames_per_second: 60.0,
            frametime_delta: 17,
            ..Default::default()
        };
        let (library, mut chain, frame) = (self.library, self.chains[screen], self.frame);
        gfx.end_pass();
        gfx.scheduler.record(move |raw, commands| {
            let barrier = |image: ImageHandle, from: (Stage, Access, Layout), to: (Stage, Access, Layout)| {
                let change = vk::ImageMemoryBarrier::default()
                    .src_access_mask(from.1)
                    .old_layout(from.2)
                    .dst_access_mask(to.1)
                    .new_layout(to.2)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(image.handle)
                    .subresource_range(COLOUR);
                let none = vk::DependencyFlags::empty();
                // SAFETY: an image in that layout, outside of a pass.
                unsafe { raw.cmd_pipeline_barrier(commands, from.0, to.0, none, &[], &[], &[change]) };
            };
            let drawn =
                (Stage::COLOR_ATTACHMENT_OUTPUT, Access::COLOR_ATTACHMENT_WRITE, Layout::COLOR_ATTACHMENT_OPTIMAL);
            let read = |layout| (Stage::FRAGMENT_SHADER, Access::SHADER_READ, layout);
            barrier(input, drawn, read(Layout::SHADER_READ_ONLY_OPTIMAL));
            barrier(target, read(Layout::UNDEFINED), drawn);
            let (viewport, mvp) = (std::ptr::null(), std::ptr::null());
            // SAFETY: images in the layouts that it asks for, outside of a pass. Nobody else uses the chain meanwhile.
            let error = unsafe { (library.frame)(&mut chain, commands, frame, input, target, viewport, mvp, &options) };
            if let Err(error) = library.check(error) {
                static TOLD: AtomicBool = AtomicBool::new(false);
                if !TOLD.swap(true, Relaxed) {
                    log::error!(target: LOG, "Shader preset: a frame failed: {error}");
                }
            }
            // Read by the drawing of the screens, as the game's own images are.
            barrier(target, drawn, read(Layout::GENERAL));
        });
        Some(output.view)
    }

    /// Counts a frame.
    pub fn end_frame(&mut self) {
        self.frame += 1;
    }
}

impl Drop for ShaderPreset {
    fn drop(&mut self) {
        for chain in self.chains.iter_mut().filter(|chain| !chain.is_null()) {
            // SAFETY: a chain that is given up, and the owner has waited for the GPU. An error helps nobody here.
            let _ = self.library.check(unsafe { (self.library.free_chain)(chain) });
        }
        for picture in self.sources.iter_mut().chain(&mut self.outputs).filter_map(Option::take) {
            picture.destroy(&self.device);
        }
        // SAFETY: as above.
        unsafe { self.device.raw.destroy_render_pass(self.pass, None) };
    }
}

impl Picture {
    /// `pass` for one that is drawn to in that pass.
    fn new(
        device: &Device,
        (width, height): (u32, u32),
        format: vk::Format,
        pass: Option<vk::RenderPass>,
    ) -> Result<Self, vk::Result> {
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D { width, height, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED);
        let image = device.create_image(&info)?;
        let info = vk::ImageViewCreateInfo::default()
            .image(image.handle)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(COLOUR);
        // An error ends the program, so nothing is cleaned up.
        // SAFETY: an image with this format, and a pass with one attachment of it.
        unsafe {
            let view = device.raw.create_image_view(&info, None)?;
            let framebuffer = match pass {
                Some(pass) => {
                    let views = [view];
                    let info = vk::FramebufferCreateInfo::default()
                        .render_pass(pass)
                        .attachments(&views)
                        .width(width)
                        .height(height)
                        .layers(1);
                    device.raw.create_framebuffer(&info, None)?
                }
                None => vk::Framebuffer::null(),
            };
            Ok(Self { image, view, framebuffer, width, height })
        }
    }
    fn as_handle(&self, format: vk::Format) -> ImageHandle {
        ImageHandle { handle: self.image.handle, format, width: self.width, height: self.height }
    }
    /// The GPU must be done with it.
    fn destroy(self, device: &Device) {
        // SAFETY: promised by the caller. Null is allowed.
        unsafe {
            device.raw.destroy_framebuffer(self.framebuffer, None);
            device.raw.destroy_image_view(self.view, None);
        }
        device.destroy_image(self.image);
    }
}

/// Makes the picture anew where it has another size.
fn ensure(
    picture: &mut Option<Picture>,
    gfx: &mut Gfx,
    size: (u32, u32),
    format: vk::Format,
    pass: Option<vk::RenderPass>,
) {
    if picture.as_ref().is_some_and(|picture| (picture.width, picture.height) == size) {
        return;
    }
    if let Some(old) = picture.take() {
        // Only when the screens are shown at another size.
        gfx.finish();
        old.destroy(&gfx.device);
    }
    let new = Picture::new(&gfx.device, size, format, pass);
    *picture = Some(new.unwrap_or_else(|error| fatal(&format!("Shader preset: no image of {size:?}"), error)));
}

/// The screen's picture is drawn whole. The dependency is that of the passes that the pipelines were made for
/// (`renderer::painter`): one with others would not be compatible.
fn create_pass(device: &Device, format: vk::Format) -> Result<vk::RenderPass, vk::Result> {
    let attachment = [vk::AttachmentDescription::default()
        .format(format)
        .samples(vk::SampleCountFlags::TYPE_1)
        .load_op(vk::AttachmentLoadOp::DONT_CARE)
        .store_op(vk::AttachmentStoreOp::STORE)
        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
        .initial_layout(Layout::UNDEFINED)
        .final_layout(Layout::COLOR_ATTACHMENT_OPTIMAL)];
    let colour = [vk::AttachmentReference { attachment: 0, layout: Layout::COLOR_ATTACHMENT_OPTIMAL }];
    let subpass = [vk::SubpassDescription::default()
        .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
        .color_attachments(&colour)];
    let dependency = [vk::SubpassDependency::default()
        .src_subpass(vk::SUBPASS_EXTERNAL)
        .src_stage_mask(Stage::COLOR_ATTACHMENT_OUTPUT)
        .dst_stage_mask(Stage::COLOR_ATTACHMENT_OUTPUT)
        .dst_access_mask(Access::COLOR_ATTACHMENT_WRITE | Access::COLOR_ATTACHMENT_READ)];
    let info =
        vk::RenderPassCreateInfo::default().attachments(&attachment).subpasses(&subpass).dependencies(&dependency);
    // SAFETY: a valid description.
    unsafe { device.raw.create_render_pass(&info, None) }
}

#[cfg(test)]
mod tests;
