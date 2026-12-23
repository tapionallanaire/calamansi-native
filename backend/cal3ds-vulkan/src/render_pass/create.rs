// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-render-pass`: makes the render passes.

use super::PassKey;
use crate::Device;
use ash::vk;

const KEPT: vk::ImageLayout = vk::ImageLayout::GENERAL;

pub(super) fn render_pass(device: &Device, key: &PassKey) -> Result<vk::RenderPass, vk::Result> {
    let formats = [key.colour, key.depth].map(|format| device.format(format).native);
    if key.samples > 1 { several_samples(device, key, formats) } else { one_sample(device, key, formats) }
}

fn one_sample(device: &Device, key: &PassKey, formats: [vk::Format; 2]) -> Result<vk::RenderPass, vk::Result> {
    let [colour, depth] = formats.map(|format| format != vk::Format::UNDEFINED);
    let depth_store = if key.store_depth { vk::AttachmentStoreOp::STORE } else { vk::AttachmentStoreOp::DONT_CARE };
    let kept = vk::AttachmentDescription::default()
        .samples(vk::SampleCountFlags::TYPE_1)
        .initial_layout(KEPT)
        .final_layout(KEPT);
    let mut attachments = Vec::with_capacity(2);
    if colour {
        attachments.push(
            kept.format(formats[0])
                .load_op(key.colour_load)
                .store_op(vk::AttachmentStoreOp::STORE)
                .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE),
        );
    }
    if depth {
        attachments.push(
            kept.format(formats[1])
                .load_op(key.depth_load)
                .store_op(depth_store)
                .stencil_load_op(key.depth_load)
                .stencil_store_op(depth_store),
        );
    }
    let colour_ref = [vk::AttachmentReference { attachment: 0, layout: KEPT }];
    let depth_ref = vk::AttachmentReference { attachment: colour as u32, layout: KEPT };

    let mut subpass = vk::SubpassDescription::default().pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS);
    // An empty slice of references would still be a pointer.
    if colour {
        subpass = subpass.color_attachments(&colour_ref);
    }
    if depth {
        subpass = subpass.depth_stencil_attachment(&depth_ref);
    }
    // A shader reads the pixel it is about to write from where the GPU has it at hand (the tile buffer), with no second
    // image to sample and no pass ended for that. What was drawn before has to be there for the read: that is the
    // dependency of the subpass on itself, and the barrier before such a draw (`Gfx::color_input_barrier`).
    let reads_colour = key.colour_input && colour;
    let on_itself = [vk::SubpassDependency {
        src_subpass: 0,
        dst_subpass: 0,
        src_stage_mask: vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
        dst_stage_mask: vk::PipelineStageFlags::FRAGMENT_SHADER,
        src_access_mask: vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
        dst_access_mask: vk::AccessFlags::INPUT_ATTACHMENT_READ,
        dependency_flags: vk::DependencyFlags::BY_REGION,
    }];
    if reads_colour {
        subpass = subpass.input_attachments(&colour_ref);
    }
    let subpasses = [subpass];
    let mut info = vk::RenderPassCreateInfo::default().attachments(&attachments).subpasses(&subpasses);
    if reads_colour {
        info = info.dependencies(&on_itself);
    }
    // SAFETY: the description is complete, and what it points to lives until the call is over.
    unsafe { device.raw.create_render_pass(&info, None) }
}

/// Each attachment gets one with several samples, which is what is drawn to. The first ones are what those are averaged
/// into as the pass ends. The order in a framebuffer: colour, depth, colour and depth with several samples.
fn several_samples(device: &Device, key: &PassKey, formats: [vk::Format; 2]) -> Result<vk::RenderPass, vk::Result> {
    let samples = vk::SampleCountFlags::from_raw(key.samples.into());
    let loads = [key.colour_load, key.depth_load];
    let aspects = [vk::ImageAspectFlags::COLOR, vk::ImageAspectFlags::DEPTH];
    let reference = |attachment: u32, aspect| {
        vk::AttachmentReference2::default().attachment(attachment).layout(KEPT).aspect_mask(aspect)
    };
    let mut attachments = Vec::with_capacity(4);
    // By what they are for: colour, depth.
    let mut resolved = [vk::ATTACHMENT_UNUSED; 2];
    let mut drawn = [vk::ATTACHMENT_UNUSED; 2];
    for (places, several) in [(&mut resolved, false), (&mut drawn, true)] {
        for index in 0..2 {
            if formats[index] == vk::Format::UNDEFINED {
                continue;
            }
            // The ones with one sample are only written, as the pass ends. Not to load them saves a GPU that renders in
            // tiles a whole screen at every pass.
            let load = if several { loads[index] } else { vk::AttachmentLoadOp::DONT_CARE };
            let (stencil_load, stencil_store) = match index {
                0 => (vk::AttachmentLoadOp::DONT_CARE, vk::AttachmentStoreOp::DONT_CARE),
                _ => (load, vk::AttachmentStoreOp::STORE),
            };
            places[index] = attachments.len() as u32;
            attachments.push(
                vk::AttachmentDescription2::default()
                    .format(formats[index])
                    .samples(if several { samples } else { vk::SampleCountFlags::TYPE_1 })
                    .load_op(load)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .stencil_load_op(stencil_load)
                    .stencil_store_op(stencil_store)
                    .initial_layout(KEPT)
                    .final_layout(KEPT),
            );
        }
    }
    let [colour, depth] = drawn.map(|attachment| attachment != vk::ATTACHMENT_UNUSED);
    let colour_ref = [reference(drawn[0], aspects[0])];
    let colour_resolve = [reference(resolved[0], aspects[0])];
    let depth_ref = reference(drawn[1], aspects[1]);
    let depth_resolve = reference(resolved[1], aspects[1]);
    let mut resolve = vk::SubpassDescriptionDepthStencilResolve::default()
        .depth_resolve_mode(vk::ResolveModeFlags::SAMPLE_ZERO)
        .stencil_resolve_mode(vk::ResolveModeFlags::SAMPLE_ZERO)
        .depth_stencil_resolve_attachment(&depth_resolve);
    let mut subpass = vk::SubpassDescription2::default().pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS);
    if colour {
        subpass = subpass.color_attachments(&colour_ref).resolve_attachments(&colour_resolve);
    }
    if depth {
        subpass = subpass.depth_stencil_attachment(&depth_ref).push_next(&mut resolve);
    }
    let subpasses = [subpass];
    let info = vk::RenderPassCreateInfo2::default().attachments(&attachments).subpasses(&subpasses);
    // SAFETY: as above. There are only surfaces with several samples where the device has the extension
    // (`Features::multisample`).
    unsafe { ash::khr::create_renderpass2::Device::new(&device.instance, &device.raw).create_render_pass2(&info, None) }
}
