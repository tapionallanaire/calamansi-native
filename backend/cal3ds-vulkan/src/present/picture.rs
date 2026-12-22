// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-present`: the render passes of a window, and images to draw into.

use super::Frame;
use super::pipe::{Picture, Target};
use crate::Device;
use crate::device::Image;
use crate::scheduler::fatal;
use ash::vk;
use std::sync::Arc;

/// A pass that clears all of the picture first, and one that does not care what it held.
#[derive(Clone, Copy)]
pub(super) struct Passes {
    pub cleared: vk::RenderPass,
    pub uncleared: vk::RenderPass,
}
impl Passes {
    /// `shown`: the picture goes to the display from there, and is not copied.
    pub fn new(device: &Device, format: vk::Format, shown: bool) -> Result<Self, vk::Result> {
        let cleared = create_pass(device, format, vk::AttachmentLoadOp::CLEAR, shown)?;
        let uncleared = create_pass(device, format, vk::AttachmentLoadOp::DONT_CARE, shown);
        // SAFETY: just made.
        let uncleared = uncleared.inspect_err(|_| unsafe { device.raw.destroy_render_pass(cleared, None) })?;
        Ok(Self { cleared, uncleared })
    }
    /// # Safety
    /// The GPU is done with them, and nobody uses them any more.
    pub unsafe fn destroy(self, device: &Device) {
        // SAFETY: promised by the caller.
        unsafe {
            device.raw.destroy_render_pass(self.cleared, None);
            device.raw.destroy_render_pass(self.uncleared, None);
        }
    }
}

fn create_pass(
    device: &Device,
    format: vk::Format,
    load: vk::AttachmentLoadOp,
    shown: bool,
) -> Result<vk::RenderPass, vk::Result> {
    let (drawn, after) = match shown {
        true => (vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, vk::ImageLayout::PRESENT_SRC_KHR),
        false => (vk::ImageLayout::GENERAL, vk::ImageLayout::TRANSFER_SRC_OPTIMAL),
    };
    let colour = [vk::AttachmentReference { attachment: 0, layout: drawn }];
    let subpass = [vk::SubpassDescription::default()
        .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
        .color_attachments(&colour)];
    let attachment = [vk::AttachmentDescription::default()
        .format(format)
        .samples(vk::SampleCountFlags::TYPE_1)
        .load_op(load)
        .store_op(vk::AttachmentStoreOp::STORE)
        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .final_layout(after)];
    // An image of the swapchain is the one to draw into from when its semaphore was waited for, which is at this stage.
    // Images of our own do not need this. They have it so that one pipeline does for all of these passes: passes that
    // differ in their dependencies are not compatible.
    let stage = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
    let from_acquire = [vk::SubpassDependency::default()
        .src_subpass(vk::SUBPASS_EXTERNAL)
        .src_stage_mask(stage)
        .dst_stage_mask(stage)
        .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE | vk::AccessFlags::COLOR_ATTACHMENT_READ)];
    let info =
        vk::RenderPassCreateInfo::default().attachments(&attachment).subpasses(&subpass).dependencies(&from_acquire);
    // SAFETY: a valid description.
    unsafe { device.raw.create_render_pass(&info, None) }
}

/// A view of the image and a framebuffer with it.
pub(super) fn frame_image(
    device: &Device,
    image: vk::Image,
    format: vk::Format,
    extent: vk::Extent2D,
    pass: vk::RenderPass,
) -> Result<(vk::ImageView, vk::Framebuffer), vk::Result> {
    let whole =
        vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
    let info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(format)
        .subresource_range(whole);
    // SAFETY: an image with this format and one level, and a pass with one attachment of that format.
    unsafe {
        let view = device.raw.create_image_view(&info, None)?;
        let views = [view];
        let info = vk::FramebufferCreateInfo::default()
            .render_pass(pass)
            .attachments(&views)
            .width(extent.width)
            .height(extent.height)
            .layers(1);
        let framebuffer = device.raw.create_framebuffer(&info, None);
        let framebuffer = framebuffer.inspect_err(|_| device.raw.destroy_image_view(view, None))?;
        Ok((view, framebuffer))
    }
}

/// An image of our own that a frame can be drawn into, as large as one likes: for a copy to the window, or a screenshot.
/// After the pass it is in the layout `TRANSFER_SRC_OPTIMAL`. The GPU must be done with it when it is dropped.
pub struct Offscreen {
    device: Arc<Device>,
    image: Image,
    passes: Passes,
    pub(super) picture: Picture,
}
impl Offscreen {
    pub(super) fn new(
        device: &Arc<Device>,
        format: vk::Format,
        extent: vk::Extent2D,
        passes: Passes,
    ) -> Result<Self, vk::Result> {
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(extent.into())
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC);
        let image = device.create_image(&info)?;
        match frame_image(device, image.handle, format, extent, passes.cleared) {
            Ok((view, framebuffer)) => {
                let picture = Picture { image: image.handle, view, framebuffer, extent, ..Default::default() };
                Ok(Self { device: device.clone(), image, passes, picture })
            }
            Err(error) => {
                device.destroy_image(image);
                Err(error)
            }
        }
    }
    /// Upright. Not one for [`PresentWindow::present`](super::PresentWindow::present).
    pub fn frame(&self) -> Frame {
        Frame::new(Target::of(self.picture), self.passes, self.picture.extent, 0, None)
    }
}
impl Drop for Offscreen {
    fn drop(&mut self) {
        // SAFETY: the owner has waited for the GPU.
        unsafe {
            self.device.raw.destroy_framebuffer(self.picture.framebuffer, None);
            self.device.raw.destroy_image_view(self.picture.view, None);
        }
        self.device.destroy_image(std::mem::take(&mut self.image));
    }
}

/// Images of our own that are copied into those of the swapchain, by index of their [`Picture`].
pub(super) struct Copies {
    device: Arc<Device>,
    pool: vk::CommandPool,
    format: vk::Format,
    passes: Passes,
    /// The image comes with the first frame.
    images: Vec<(Picture, Option<Offscreen>)>,
}
impl Copies {
    pub fn new(device: &Arc<Device>, format: vk::Format, passes: Passes, count: u32) -> Result<Self, vk::Result> {
        let info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER | vk::CommandPoolCreateFlags::TRANSIENT)
            .queue_family_index(device.graphics.0);
        // SAFETY: a queue family of the device.
        let pool = unsafe { device.raw.create_command_pool(&info, None) }?;
        // From here on `drop` cleans up.
        let mut copies = Self { device: device.clone(), pool, format, passes, images: Vec::new() };
        let info = vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(count);
        // SAFETY: a new pool.
        let commands = unsafe { device.raw.allocate_command_buffers(&info) }?;
        for (index, commands) in commands.into_iter().enumerate() {
            let signalled = vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED);
            // SAFETY: a plain fence.
            let present_done = unsafe { device.raw.create_fence(&signalled, None) }?;
            let render_ready =
                super::surface::new_semaphore(device, &format!("Swapchain Semaphore: render_ready {index}"));
            device.set_name(commands, &format!("Swapchain Command Buffer {index}"));
            device.set_name(present_done, &format!("Swapchain Fence: present_done {index}"));
            let picture = Picture { index, render_ready, commands, present_done, ..Default::default() };
            copies.images.push((picture, None));
        }
        Ok(copies)
    }
    pub fn pictures(&self) -> impl Iterator<Item = Picture> {
        self.images.iter().map(|(picture, _)| *picture)
    }
    /// Waits until the copy of the frame before is done, and gives the picture that size.
    pub fn prepare(&mut self, picture: Picture, extent: vk::Extent2D) -> Picture {
        let fences = [picture.present_done];
        // SAFETY: a fence that was signalled when it was made or belongs to a copy that was submitted.
        unsafe {
            loop {
                match self.device.raw.wait_for_fences(&fences, false, u64::MAX) {
                    Ok(()) => break,
                    // The second comes from the drivers of Mali GPUs: they use `ppoll`, which is not started again as it
                    // should be after a signal.
                    Err(vk::Result::TIMEOUT | vk::Result::ERROR_INITIALIZATION_FAILED) => {}
                    Err(error) => fatal("Waiting for a frame to be shown failed", error),
                }
            }
            if let Err(error) = self.device.raw.reset_fences(&fences) {
                fatal("A fence cannot be used again", error);
            }
        }
        let (kept, image) = &mut self.images[picture.index];
        if kept.extent != extent || image.is_none() {
            // Drawing and copying it are over, so nothing uses the old image any more.
            *image = None;
            let new = Offscreen::new(&self.device, self.format, extent, self.passes);
            let new = new.unwrap_or_else(|error| fatal("Failed allocating an image for the window", error));
            let Picture { image: handle, view, framebuffer, .. } = new.picture;
            *kept = Picture { image: handle, view, framebuffer, extent, ..*kept };
            *image = Some(new);
        }
        *kept
    }
}
impl Drop for Copies {
    fn drop(&mut self) {
        // SAFETY: the owner has waited for the queues. The pool takes its command buffers along.
        unsafe {
            for (picture, _) in &self.images {
                self.device.raw.destroy_semaphore(picture.render_ready, None);
                self.device.raw.destroy_fence(picture.present_done, None);
            }
            self.device.raw.destroy_command_pool(self.pool, None);
        }
    }
}
