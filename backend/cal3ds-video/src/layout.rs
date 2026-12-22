// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-frontend-surface`: Screen layouts, touch mapping, camera interface and image interface.
//!
//! Where the two screens are in a window, and where a touch lands.

use cal3ds_api::Settings;
use cal3ds_api::host::Display;
use cal3ds_api::settings::StereoRenderOption;
use cal3ds_common::math::{Rect, ResolutionScale};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cardboard {
    pub top_right_eye: u32,
    pub bottom_right_eye: u32,
    pub x_shift: i32,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FramebufferLayout {
    pub width: u32,
    pub height: u32,
    pub top: Option<Rect<u32>>,
    pub bottom: Option<Rect<u32>>,
    /// A second copy of one screen: `true` for the bottom one.
    pub additional: Option<(Rect<u32>, bool)>,
    /// The panel is turned against the window, as on a phone held upright.
    pub is_rotated: bool,
    pub top_opacity: f32,
    pub bottom_opacity: f32,
    pub cardboard: Cardboard,
    pub render_3d: StereoRenderOption,
}
impl FramebufferLayout {
    /// The layout the settings ask for on this display.
    pub fn from_settings(display: Display, width: u32, height: u32, portrait: bool, settings: &Settings) -> Self {
        todo!("applets-misc-frontend-surface")
    }
    /// For screenshots and videos: no window, a multiple of the console's size.
    pub fn from_scale(scale: u32, secondary: bool, portrait: bool, settings: &Settings) -> Self {
        todo!("applets-misc-frontend-surface")
    }
    pub fn scaling_ratio(&self) -> ResolutionScale {
        todo!("applets-misc-frontend-surface")
    }
    /// Pixel of the touch screen. With `clamp` a point outside goes to the nearest edge, as in a drag.
    pub fn touch(&self, x: u32, y: u32, clamp: bool) -> Option<[u16; 2]> {
        todo!("applets-misc-frontend-surface")
    }
    /// Smallest window that shows both screens at their own size.
    pub fn minimum_size(settings: &Settings, portrait: bool) -> (u32, u32) {
        todo!("applets-misc-frontend-surface")
    }
}
