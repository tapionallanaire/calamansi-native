// SPDX-License-Identifier: GPL-3.0-or-later
//! The Vulkan renderer.
//!
//! [`Gfx`] has what nearly every part needs. The texture runtime owns it, because the surface cache
//! calls the runtime in the middle of its own work; the rasterizer reaches it as `runtime.gfx`.
//! Nothing keeps a reference to a part that owns it, as the C++ does: pass `&mut Gfx`.
#![cfg_attr(not(target_os = "android"), allow(unused_variables, dead_code))] // What only the handheld uses.

pub mod blit_helper;
pub mod buffers;
pub mod clear_substitution;
pub mod depth_first;
pub mod descriptors;
pub mod device;
pub mod disk_cache;
pub mod formats;
pub mod front_buffer;
pub mod list_results;
pub mod pipelines;
pub mod present;
pub mod rasterizer;
pub mod render_pass;
pub mod renderer;
pub mod scheduler;
pub mod shader_pack;
pub mod shader_preset;
pub mod stand_in;
pub mod texture_runtime;

pub use device::Device;
pub use renderer::VulkanRenderer;
pub use texture_runtime::TextureRuntime;

use std::sync::Arc;

/// Contract of wave 0. The order of the fields is the order they are dropped in.
pub struct Gfx {
    /// Draws held back so that their depth comes first. They must be recorded before a pass ends, and
    /// passes end in many places, so they are here and not in the rasterizer.
    pub depth_first: depth_first::DepthFirst,
    pub bound: pipelines::BoundPipeline,
    pub passes: render_pass::RenderPasses,
    pub updates: descriptors::DescriptorUpdates,
    pub scheduler: scheduler::Scheduler,
    pub device: Arc<Device>,
}
