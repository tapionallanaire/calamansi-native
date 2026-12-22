// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-device`: Vulkan instance, device, feature and format negotiation, allocator, image memory blocks.
//!
//! PICA enums to Vulkan ones (`pica_to_vk`).

use ash::vk;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Format {
    pub transfer: bool,
    pub blit: bool,
    pub attachment: bool,
    pub storage: bool,
    /// Pixels are converted on the CPU at upload and download.
    pub needs_conversion: bool,
    /// Vertex data has another number of components.
    pub needs_emulation: bool,
    pub usage: vk::ImageUsageFlags,
    pub aspect: vk::ImageAspectFlags,
    pub native: vk::Format,
}

// Arguments are the values of the registers.
pub fn filter(filter: u32) -> vk::Filter {
    todo!("vulkan-device")
}
pub fn mipmap_mode(filter: u32) -> vk::SamplerMipmapMode {
    todo!("vulkan-device")
}
pub fn wrap(mode: u32) -> vk::SamplerAddressMode {
    todo!("vulkan-device")
}
pub fn blend_equation(equation: u32) -> vk::BlendOp {
    todo!("vulkan-device")
}
pub fn blend_factor(factor: u32) -> vk::BlendFactor {
    todo!("vulkan-device")
}
pub fn logic_op(op: u32) -> vk::LogicOp {
    todo!("vulkan-device")
}
pub fn compare(func: u32) -> vk::CompareOp {
    todo!("vulkan-device")
}
pub fn stencil_op(action: u32) -> vk::StencilOp {
    todo!("vulkan-device")
}
pub fn topology(topology: u32) -> vk::PrimitiveTopology {
    todo!("vulkan-device")
}
pub fn cull(mode: u32, flip: bool) -> (vk::CullModeFlags, vk::FrontFace) {
    todo!("vulkan-device")
}
pub fn color_mask(mask: u32) -> vk::ColorComponentFlags {
    todo!("vulkan-device")
}
