// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-frame-output`: Frame pacer, renderer base, renderer factory and user shader lookup.
//!
//! What all renderers share: when an image is shown, what happens at the end of a frame, and which shaders the user has.

mod pacer;
mod post_shaders;
mod software;
mod state;

pub use pacer::{FramePacer, PacerStatus, monotonic_ns};
pub use post_shaders::{post_shader_list, post_shader_source, set_shader_preset_folder, shader_preset_folder};
pub use software::software_renderer;
pub use state::{EmulationTimes, FrameFigures, FrameRequests, FrameState, HostGpu, ScreenshotRequest};

use crate::renderer::Renderer;
use cal3ds_api::Settings;
use cal3ds_api::settings::GraphicsApi;
use cal3ds_mem::GuestMemory;
use std::sync::Arc;

/// The renderer of the settings. `cal3ds-vulkan` is above this crate, so the caller says how to make that one. There is no
/// falling back from it, as in the C++: the caller tells the user.
pub fn create_renderer(
    memory: &Arc<GuestMemory>,
    settings: &Arc<Settings>,
    vulkan: impl FnOnce() -> Result<Box<dyn Renderer>, String>,
) -> Result<Box<dyn Renderer>, String> {
    match settings.graphics_api {
        GraphicsApi::Software => Ok(software_renderer(memory.clone(), settings)),
        GraphicsApi::Vulkan => vulkan(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_choose_the_renderer() {
        let memory = GuestMemory::new(false).unwrap();
        let make = |graphics_api| {
            let settings = Arc::new(Settings { graphics_api, ..Settings::default() });
            create_renderer(&memory, &settings, || Err("no Vulkan".into())).err()
        };
        assert_eq!(make(GraphicsApi::Software), None);
        assert_eq!(make(GraphicsApi::Vulkan).as_deref(), Some("no Vulkan"));
    }
}
