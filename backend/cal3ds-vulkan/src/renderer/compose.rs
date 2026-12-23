// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-renderer`: what is drawn into a frame, and where. Nothing here calls Vulkan.

use crate::rasterizer::ScreenImage;
use ash::vk;
use bytemuck::{Pod, Zeroable};
use cal3ds_api::Settings;
use cal3ds_api::settings::{ScreenUpscaling, StereoRenderOption};
use cal3ds_common::logging::{Experiment, diagnostics};
use cal3ds_common::math::Rect;
use cal3ds_video::layout::FramebufferLayout;

/// The numbers of the pipelines that draw screens.
pub(super) mod pipeline {
    pub const PLAIN: usize = 0;
    pub const ANAGLYPH: usize = 1;
    pub const INTERLACED: usize = 2;
    /// Snapdragon Game Super Resolution, which enlarges a screen.
    pub const SGSR: usize = 3;
    pub const SGSR_EDGE: usize = 4;
    /// Lighter ones for the same.
    pub const LIGHT: usize = 5;
    pub const CUBIC: usize = 6;
    /// For a screen shown smaller than its image: every pixel of the display is the average of the image's pixels it
    /// covers (`Settings::screen_supersampling`).
    pub const AREA: usize = 7;
    /// The post-processing shader of the user's choice, and the one for anaglyph 3D.
    pub const CUSTOM: usize = 8;
    pub const CUSTOM_ANAGLYPH: usize = 9;
    pub const COUNT: usize = 10;
}

/// The push constants of every shader that draws a screen. Those may use the first part of it only.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(super) struct DrawInfo {
    pub modelview: [f32; 16],
    /// The part of the image that is the screen: its lowest and highest coordinates.
    pub screen_area: [f32; 4],
    /// Its size in pixels, and that of a pixel.
    pub image_size: [f32; 4],
    pub screen_left: i32,
    pub screen_right: i32,
    /// The pixels of the frame that the screen is drawn on, along its 240. `output_columns` is along its length.
    pub output_rows: f32,
    pub reverse_interlaced: i32,
    /// Of the upscalers, from 0 to 2.
    pub edge_sharpness: f32,
    pub output_columns: f32,
    /// For a post-processing shader: 1 for the second of the two pictures of a side by side mode, 0 otherwise.
    pub layer: i32,
}
const _: () = assert!(size_of::<DrawInfo>() == 124);

/// Position and texture coordinates.
pub(super) type Vertex = [f32; 4];

#[derive(Clone, Copy, Debug)]
pub(super) struct ScreenDraw {
    pub vertices: [Vertex; 4],
    pub pipeline: usize,
    pub info: DrawInfo,
    /// The image is read through the linear filter.
    pub filtered: bool,
    /// Lets through what is below it if it is under 1.
    pub opacity: f32,
}
#[derive(Clone, Debug, Default)]
pub(super) struct Plan {
    /// The parts of the frame that no screen covers. `None` clears all of it.
    pub clears: Option<Vec<vk::Rect2D>>,
    pub draws: Vec<ScreenDraw>,
    /// Four triangles.
    pub cursor: Option<[[f32; 2]; 12]>,
}

pub(super) struct Scene<'a> {
    pub settings: &'a Settings,
    pub layout: &'a FramebufferLayout,
    /// Left and right eye of the top screen, and the bottom screen.
    pub screens: &'a [ScreenImage; 3],
    /// Of the frame: as large as the layout, or smaller where the display enlarges it, or lying on its side.
    pub extent: vk::Extent2D,
    /// Quarters that the frame is turned by, clockwise as seen on it.
    pub rotation: u32,
    /// Whether there is a post-processing shader, and one for anaglyph 3D.
    pub custom: [bool; 2],
    /// A shader preset has been over the screens.
    pub presets: bool,
    /// Where the pointer is on the bottom screen, in pixels of the layout from its corner.
    pub cursor: Option<[f32; 2]>,
}

/// The pipeline that the screens are drawn with in that 3D mode, where nothing enlarges them.
pub(super) fn pipeline_for(mode: StereoRenderOption, custom: [bool; 2]) -> usize {
    match mode {
        StereoRenderOption::Anaglyph if custom[1] => pipeline::CUSTOM_ANAGLYPH,
        StereoRenderOption::Anaglyph => pipeline::ANAGLYPH,
        StereoRenderOption::Interlaced | StereoRenderOption::ReverseInterlaced => pipeline::INTERLACED,
        // Also for the two pictures of the side by side modes, as with OpenGL.
        _ if custom[0] => pipeline::CUSTOM,
        _ => pipeline::PLAIN,
    }
}

/// Rows of the matrix, for a frame that is drawn turned by so many quarters: a point at (x, y) of the upright picture
/// goes to (-y, x), (-x, -y) or (y, -x).
pub(super) fn orthographic(width: u32, height: u32, rotation: u32) -> [f32; 16] {
    let (w, h) = (2.0 / width as f32, 2.0 / height as f32);
    let [x, y] = match rotation {
        1 => [[0.0, -h, 0.0, 1.0], [w, 0.0, 0.0, -1.0]],
        2 => [[-w, 0.0, 0.0, 1.0], [0.0, -h, 0.0, 1.0]],
        3 => [[0.0, h, 0.0, -1.0], [-w, 0.0, 0.0, 1.0]],
        _ => [[w, 0.0, 0.0, -1.0], [0.0, h, 0.0, -1.0]],
    };
    bytemuck::cast([x, y, [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]])
}

/// The corners of a screen, with the texture coordinates that turn the console's image of it, which lies on its side, the
/// way it is shown: the usual one, or with the console held upright.
pub(super) fn screen_vertices(at: &Rect<f32>, [x, y, w, h]: [f32; 4], usual: bool) -> [Vertex; 4] {
    let texels = match usual {
        true => [[at.bottom, at.left], [at.bottom, at.right], [at.top, at.left], [at.top, at.right]],
        false => [[at.bottom, at.right], [at.top, at.right], [at.bottom, at.left], [at.top, at.left]],
    };
    corners([x, y, w, h], texels)
}
fn corners([x, y, w, h]: [f32; 4], [a, b, c, d]: [[f32; 2]; 4]) -> [Vertex; 4] {
    [[x, y, a[0], a[1]], [x + w, y, b[0], b[1]], [x, y + h, c[0], c[1]], [x + w, y + h, d[0], d[1]]]
}

/// The screen's pixels in the image it is in, along its 240 and along its length. The console's image lies on its side:
/// left and right are along the image's height.
pub(super) fn own_pixels(screen: &ScreenImage) -> [f32; 2] {
    let at = &screen.texcoords;
    [(at.bottom - at.top).abs() * screen.width as f32, (at.right - at.left).abs() * screen.height as f32]
}

/// Pixels of the frame for one of the layout.
pub(super) fn output_scale(extent: vk::Extent2D, layout: &FramebufferLayout) -> f32 {
    let frame = extent.width as f32 * extent.height as f32;
    (frame / (layout.width as f32 * layout.height as f32).max(1.0)).sqrt()
}

/// For [`PresentWindow::set_native_scale`](crate::present::PresentWindow::set_native_scale): the screens are drawn as large
/// as they are in the game's own pixels, and the display's hardware enlarges the picture, as the console sends its pictures
/// to its displays. 0 where the enlarging is done here: by an upscaler, in steps of whole pixels, or for a 3D mode. Also
/// with a post-processing shader, which is written for the size that the screens are shown at.
pub(super) fn native_scale(
    settings: &Settings,
    layout: &FramebufferLayout,
    screens: &[ScreenImage; 3],
    custom: [bool; 2],
    presets: bool,
) -> f32 {
    let native = settings.screen_upscaling == ScreenUpscaling::Filter
        && !settings.use_integer_scaling
        && layout.render_3d == StereoRenderOption::Off
        && pipeline_for(layout.render_3d, custom) == pipeline::PLAIN
        && !presets;
    if !native {
        return 0.0;
    }
    // The larger share where the two screens differ.
    let mut scale = 0.0f32;
    for (place, screen) in [(&layout.top, &screens[0]), (&layout.bottom, &screens[2])] {
        let Some(place) = place else { continue };
        let across = place.width().max(place.height()) as f32;
        if across >= 1.0 && screen.width != 0 {
            let [rows, columns] = own_pixels(screen);
            scale = scale.max(rows.max(columns) / across);
        }
    }
    let scale = scale.min(1.0);
    if scale > 0.0 && !settings.filter_mode {
        // Without filtering the pixels are to stay sharp, and the display's hardware can only filter: the screens are
        // enlarged here, unfiltered, by the largest whole multiple that fits, and the display stretches only what is left
        // (less than twice; nothing where the multiple fits exactly, which is the full size again).
        return (scale * (1.0 / scale + 1e-3).floor().max(1.0)).min(1.0);
    }
    scale
}

/// The part of `part` that is not in `covered`, in up to four pieces. Left, top, right, bottom.
fn without(part: [i32; 4], covered: [i32; 4]) -> Vec<[i32; 4]> {
    let [left, top, right, bottom] = part;
    let [l, t, r, b] = [left.max(covered[0]), top.max(covered[1]), right.min(covered[2]), bottom.min(covered[3])];
    if l >= r || t >= b {
        return vec![part];
    }
    let pieces = [[left, top, right, t], [left, b, right, bottom], [left, t, l, b], [r, t, right, b]];
    pieces.into_iter().filter(|piece| piece[0] < piece[2] && piece[1] < piece[3]).collect()
}

impl Scene<'_> {
    pub fn plan(&self) -> Plan {
        let Self { settings, layout, .. } = *self;
        // For each window: the second display may show another 3D mode.
        let base = if self.presets { pipeline::PLAIN } else { pipeline_for(layout.render_3d, self.custom) };
        // Snapdragon Game Super Resolution starts from the filtered picture. A post-processing shader or a 3D mode takes
        // the place of the upscalers.
        let linear =
            settings.filter_mode || (settings.screen_upscaling != ScreenUpscaling::Filter && base == pipeline::PLAIN);
        let mut drawing = Drawing {
            scene: self,
            base,
            linear,
            scale: output_scale(self.extent, layout),
            modelview: orthographic(layout.width, layout.height, self.rotation),
            opacity: 1.0,
            draws: Vec::new(),
        };
        if settings.swap_screen {
            drawing.bottom(&layout.bottom);
            if layout.top_opacity < 1.0 {
                drawing.opacity = layout.top_opacity;
            }
            drawing.top(&layout.top);
        } else {
            drawing.top(&layout.top);
            if layout.bottom_opacity < 1.0 {
                drawing.opacity = layout.bottom_opacity;
            }
            drawing.bottom(&layout.bottom);
        }
        match &layout.additional {
            Some((place, true)) if layout.bottom.is_some() => drawing.bottom(&Some(*place)),
            Some((place, false)) if layout.top.is_some() => drawing.top(&Some(*place)),
            _ => {}
        }
        Plan { clears: self.uncovered(), draws: drawing.draws, cursor: self.cursor.map(|at| self.cross(at)) }
    }

    /// What of the frame the screens leave free. `None` if that is to be taken as not known.
    fn uncovered(&self) -> Option<Vec<vk::Rect2D>> {
        let layout = self.layout;
        if layout.render_3d != StereoRenderOption::Off || layout.width == 0 || layout.height == 0 {
            return None;
        }
        let (width, height) = (self.extent.width as f32, self.extent.height as f32);
        let mut parts = vec![[0, 0, self.extent.width as i32, self.extent.height as i32]];
        // The one below may be seen through the one above.
        let swapped = self.settings.swap_screen;
        let top = layout.top.filter(|_| !swapped || layout.top_opacity >= 1.0);
        let bottom = layout.bottom.filter(|_| swapped || layout.bottom_opacity >= 1.0);
        for screen in [top, bottom].into_iter().flatten() {
            // Where the screen comes to lie in the frame, see `orthographic`.
            let (left, right) = (screen.left as f32 / layout.width as f32, screen.right as f32 / layout.width as f32);
            let (top, bottom) = (screen.top as f32 / layout.height as f32, screen.bottom as f32 / layout.height as f32);
            let [l, t, r, b] = match self.rotation {
                1 => [1.0 - bottom, left, 1.0 - top, right],
                2 => [1.0 - right, 1.0 - bottom, 1.0 - left, 1.0 - top],
                3 => [top, 1.0 - right, bottom, 1.0 - left],
                _ => [left, top, right, bottom],
            };
            // Only the pixels that are covered in full.
            let covered = [
                (l * width - 0.01).ceil() as i32,
                (t * height - 0.01).ceil() as i32,
                (r * width + 0.01).floor() as i32,
                (b * height + 0.01).floor() as i32,
            ];
            parts = parts.into_iter().flat_map(|part| without(part, covered)).collect();
        }
        let rect = |[left, top, right, bottom]: [i32; 4]| vk::Rect2D {
            offset: vk::Offset2D { x: left, y: top },
            extent: vk::Extent2D { width: (right - left) as u32, height: (bottom - top) as u32 },
        };
        Some(parts.into_iter().map(rect).collect())
    }

    /// A cross at the pointer, which stays within the bottom screen. The pipeline inverts what is there.
    fn cross(&self, [x, y]: [f32; 2]) -> [[f32; 2]; 12] {
        let layout = self.layout;
        let screen = layout.bottom.unwrap_or_default();
        let (width, height) = (layout.width as f32, layout.height as f32);
        let across = |x: f32| x / width * 2.0 - 1.0;
        let down = |y: f32| y / height * 2.0 - 1.0;
        let (left, right) = (across(screen.left as f32), across(screen.right as f32));
        let (top, bottom) = (down(screen.top as f32), down(screen.bottom as f32));
        let (x, y) = (across(screen.left as f32 + x), down(screen.top as f32 + y));
        let ratio = screen.height() as f32 / 30.0;
        let (w, h) = (ratio / width, ratio / height);
        let bar = |w: f32, h: f32| {
            let (l, r) = ((x - w).max(left), (x + w).min(right));
            let (t, b) = ((y - h).max(top), (y + h).min(bottom));
            [[l, t], [r, t], [r, b], [l, t], [r, b], [l, b]]
        };
        let bars: [[f32; 2]; 12] = bytemuck::cast([bar(w / 5.0, h), bar(w, h / 5.0)]);
        bars.map(|[x, y]| match self.rotation {
            1 => [-y, x],
            2 => [-x, -y],
            3 => [y, -x],
            _ => [x, y],
        })
    }
}

struct Drawing<'a> {
    scene: &'a Scene<'a>,
    /// Draws a screen that nothing enlarges.
    base: usize,
    linear: bool,
    scale: f32,
    modelview: [f32; 16],
    opacity: f32,
    draws: Vec<ScreenDraw>,
}
impl Drawing<'_> {
    fn top(&mut self, place: &Option<Rect<u32>>) {
        let settings = self.scene.settings;
        let eyes = if settings.swap_eyes_3d { [1, 0] } else { [0, 1] };
        let right_eye = self.scene.layout.cardboard.top_right_eye;
        self.screen(place, eyes, settings.mono_render_option as usize, right_eye);
    }
    fn bottom(&mut self, place: &Option<Rect<u32>>) {
        self.screen(place, [2, 2], 2, self.scene.layout.cardboard.bottom_right_eye);
    }
    /// `left` and `right` are the images for the eyes, `mono` the one without 3D.
    fn screen(&mut self, place: &Option<Rect<u32>>, [left, right]: [usize; 2], mono: usize, right_eye: u32) {
        let Some(place) = place else { return };
        let layout = self.scene.layout;
        let half = layout.width / 2;
        let (x, y) = (place.left as f32, place.top as f32);
        let (w, h) = (place.width() as f32, place.height() as f32);
        match layout.render_3d {
            StereoRenderOption::Off => self.one(mono, [x, y, w, h], 0),
            StereoRenderOption::SideBySide => {
                self.one(left, [x / 2.0, y, w / 2.0, h], 0);
                self.one(right, [x / 2.0 + half as f32, y, w / 2.0, h], 1);
            }
            StereoRenderOption::SideBySideFull => {
                self.one(left, [x, y, w, h], 0);
                self.one(right, [x + half as f32, y, w, h], 1);
            }
            StereoRenderOption::CardboardVr => {
                self.one(left, [x, y, w, h], 0);
                self.one(right, [right_eye.wrapping_add(half) as f32, y, w, h], 1);
            }
            StereoRenderOption::Anaglyph | StereoRenderOption::Interlaced | StereoRenderOption::ReverseInterlaced => {
                self.both(left, right, [x, y, w, h])
            }
        }
    }

    fn info(&self, left: usize, right: usize) -> DrawInfo {
        let Scene { settings, layout, screens, .. } = self.scene;
        let image = &screens[left];
        let at = if image.upright { Rect { left: 0.0, top: 0.0, right: 1.0, bottom: 1.0 } } else { image.texcoords };
        let (width, height) = (image.width.max(1) as f32, image.height.max(1) as f32);
        DrawInfo {
            modelview: self.modelview,
            // The screens lie on their side in memory: left and right are along the image's height.
            screen_area: [at.top.min(at.bottom), at.left.min(at.right), at.top.max(at.bottom), at.left.max(at.right)],
            image_size: [width, height, 1.0 / width, 1.0 / height],
            screen_left: left as i32,
            // A post-processing shader's second layer is the same picture where there is only one.
            screen_right: right as i32,
            reverse_interlaced: i32::from(layout.render_3d == StereoRenderOption::ReverseInterlaced),
            edge_sharpness: settings.screen_upscaling_sharpness as f32 / 100.0,
            ..Default::default()
        }
    }
    fn one(&mut self, screen: usize, place: [f32; 4], layer: i32) {
        let image = &self.scene.screens[screen];
        let usual = self.scene.layout.is_rotated;
        let [_, _, w, h] = place;
        let mut info = DrawInfo { layer, ..self.info(screen, screen) };
        // Along the screen's 240, and along its length.
        let [rows, columns] = if usual || image.upright { [h, w] } else { [w, h] };
        info.output_rows = rows * self.scale;
        info.output_columns = columns * self.scale;
        let (vertices, pipeline) = match image.upright {
            // A shader preset's picture is the way the screen is shown already, and at its size.
            true => (corners(place, [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]]), self.base),
            false => (screen_vertices(&image.texcoords, place, usual), self.choose(screen, [rows, columns])),
        };
        // A screen that is averaged for being shown smaller is read through the filter whatever the setting: its samples
        // lie between two pixels of the image to take both, see vulkan_present_area.frag. The same screen may be shown in
        // another size as well, where the setting holds.
        let filtered = self.linear || pipeline == pipeline::AREA;
        self.draws.push(ScreenDraw { vertices, pipeline, info, filtered, opacity: self.opacity });
    }
    /// One picture for both eyes.
    fn both(&mut self, left: usize, right: usize, place: [f32; 4]) {
        let usual = self.scene.layout.is_rotated;
        let [_, _, w, h] = place;
        let mut info = self.info(left, right);
        let [rows, columns] = if usual { [h, w] } else { [w, h] };
        info.output_rows = rows * self.scale;
        info.output_columns = columns * self.scale;
        let vertices = screen_vertices(&self.scene.screens[left].texcoords, place, usual);
        let (pipeline, filtered) = (self.base, self.linear);
        self.draws.push(ScreenDraw { vertices, pipeline, info, filtered, opacity: self.opacity });
    }

    /// The pipeline for a screen that is shown so many pixels of the layout along its 240 and along its length.
    fn choose(&self, screen: usize, shown: [f32; 2]) -> usize {
        let settings = self.scene.settings;
        if self.supersamples(screen, shown) {
            return pipeline::AREA;
        }
        if self.base != pipeline::PLAIN
            || (screen == 2 && !settings.screen_upscaling_bottom)
            || diagnostics::compares_without_upscaling()
        {
            return self.base;
        }
        // Only for a picture that is made larger: at its size, or smaller, there is nothing to add.
        let own = own_pixels(&self.scene.screens[screen]);
        if !shown.iter().zip(own).any(|(shown, own)| shown * self.scale > own * 1.02) {
            return self.base;
        }
        match settings.screen_upscaling {
            ScreenUpscaling::Filter => self.base,
            ScreenUpscaling::Sgsr1 => pipeline::SGSR,
            ScreenUpscaling::Sgsr1Edge => pipeline::SGSR_EDGE,
            ScreenUpscaling::Light => pipeline::LIGHT,
            ScreenUpscaling::Cubic => pipeline::CUBIC,
        }
    }
    /// Whether the screen is shown smaller than the part of its image that is the screen, and is to be averaged for it.
    fn supersamples(&self, screen: usize, shown: [f32; 2]) -> bool {
        let image = &self.scene.screens[screen];
        // A post-processing shader or a 3D mode draws the screens its own way.
        if self.base != pipeline::PLAIN
            || !self.scene.settings.screen_supersampling
            || diagnostics::compares_without_upscaling()
            || Experiment::NoSupersampling.on()
            || image.width == 0
            || image.height == 0
        {
            return false;
        }
        // The longer sides and the shorter ones: which way round the screen is shown does not matter then.
        let ([a, b], [c, d]) = (own_pixels(image), shown);
        a.max(b) > c.max(d) * self.scale * 1.02 || a.min(b) > c.min(d) * self.scale * 1.02
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::host::Display;
    use cal3ds_api::settings::StereoWhichDisplay;

    fn rect(left: u32, top: u32, right: u32, bottom: u32) -> Rect<u32> {
        Rect { left, top, right, bottom }
    }
    /// Top screen 400x240 and bottom screen 320x240 below it, times `scale`.
    fn layout(settings: &Settings, scale: u32) -> FramebufferLayout {
        FramebufferLayout::from_settings(Display::Primary, 400 * scale, 480 * scale, false, settings)
    }
    /// Of the console's own size, in the upper left of a larger image.
    fn screens() -> [ScreenImage; 3] {
        [400.0, 400.0, 320.0].map(|length: f32| ScreenImage {
            width: 480,
            height: 800,
            texcoords: Rect { left: 0.0, top: 0.5, right: length / 800.0, bottom: 0.0 },
            ..Default::default()
        })
    }
    fn scene<'a>(settings: &'a Settings, layout: &'a FramebufferLayout, screens: &'a [ScreenImage; 3]) -> Scene<'a> {
        let extent = vk::Extent2D { width: layout.width, height: layout.height };
        Scene { settings, layout, screens, extent, rotation: 0, custom: [false; 2], presets: false, cursor: None }
    }
    fn in_3d(mode: StereoRenderOption) -> Settings {
        Settings { render_3d: mode, render_3d_which_display: StereoWhichDisplay::Both, ..Default::default() }
    }
    fn parts(plan: &Plan) -> Vec<[i32; 4]> {
        let part = |r: &vk::Rect2D| [r.offset.x, r.offset.y, r.extent.width as i32, r.extent.height as i32];
        plan.clears.as_ref().unwrap().iter().map(part).collect()
    }

    #[test]
    fn a_turned_frame_has_the_picture_turned() {
        let at = |rotation, x: f32, y: f32| {
            let m = orthographic(400, 200, rotation);
            [m[0] * x + m[1] * y + m[3], m[4] * x + m[5] * y + m[7]]
        };
        assert_eq!((at(0, 0.0, 0.0), at(0, 400.0, 100.0)), ([-1.0, -1.0], [1.0, 0.0]));
        for (x, y) in [(0.0, 0.0), (400.0, 50.0), (100.0, 200.0)] {
            let [u, v] = at(0, x, y);
            assert_eq!([at(1, x, y), at(2, x, y), at(3, x, y)], [[-v, u], [-u, -v], [v, -u]]);
        }
    }

    #[test]
    fn corners_of_the_screens() {
        let image = Rect { left: 0.1, top: 0.2, right: 0.3, bottom: 0.4 };
        let place = [10.0, 20.0, 30.0, 40.0];
        let usual = [[10.0, 20.0, 0.4, 0.1], [40.0, 20.0, 0.4, 0.3], [10.0, 60.0, 0.2, 0.1], [40.0, 60.0, 0.2, 0.3]];
        assert_eq!(screen_vertices(&image, place, true), usual);
        let upright = [[10.0, 20.0, 0.4, 0.3], [40.0, 20.0, 0.2, 0.3], [10.0, 60.0, 0.4, 0.1], [40.0, 60.0, 0.2, 0.1]];
        assert_eq!(screen_vertices(&image, place, false), upright);
    }

    #[test]
    fn what_no_screen_covers() {
        let (settings, screens) = (Settings::default(), screens());
        let at_1x = layout(&settings, 1);
        let mut scene = scene(&settings, &at_1x, &screens);
        // Left and right of the bottom screen.
        assert_eq!(parts(&scene.plan()), [[0, 240, 40, 240], [360, 240, 40, 240]]);
        scene.rotation = 2;
        assert_eq!(parts(&scene.plan()), [[0, 0, 40, 240], [360, 0, 40, 240]]);
        scene.extent = vk::Extent2D { width: 480, height: 400 };
        scene.rotation = 1;
        assert_eq!(parts(&scene.plan()), [[0, 0, 240, 40], [0, 360, 240, 40]]);
        scene.rotation = 3;
        assert_eq!(parts(&scene.plan()), [[240, 0, 240, 40], [240, 360, 240, 40]]);

        // Through a screen that is not opaque what is below may be seen.
        let mut see_through = at_1x;
        see_through.bottom_opacity = 0.5;
        let clear = Scene { layout: &see_through, ..super::tests::scene(&settings, &see_through, &screens) };
        assert_eq!(parts(&clear.plan()), [[0, 240, 400, 240]]);
        // A pixel that is covered in part only is cleared.
        let part = Scene {
            extent: vk::Extent2D { width: 201, height: 240 },
            ..super::tests::scene(&settings, &at_1x, &screens)
        };
        assert_eq!(parts(&part.plan()), [[0, 120, 21, 120], [180, 120, 21, 120]]);
        // With 3D it is all cleared.
        let settings = in_3d(StereoRenderOption::SideBySide);
        assert!(super::tests::scene(&settings, &layout(&settings, 1), &screens).plan().clears.is_none());
    }

    #[test]
    fn pipelines_for_sizes() {
        let screens = screens();
        // At 3x, at its own size, and at half of it.
        let of = |settings: &Settings, scale: f32| {
            let at_1x = layout(settings, 1);
            let side = |side: u32| (side as f32 * scale) as u32;
            let extent = vk::Extent2D { width: side(400), height: side(480) };
            let plan = Scene { extent, ..scene(settings, &at_1x, &screens) }.plan();
            let filtered: Vec<_> = plan.draws.iter().map(|draw| draw.filtered).collect();
            (plan.draws.iter().map(|draw| draw.pipeline).collect::<Vec<_>>(), filtered)
        };
        let base = Settings { filter_mode: false, screen_supersampling: true, ..Default::default() };
        assert_eq!(of(&base, 1.0), (vec![pipeline::PLAIN; 2], vec![false; 2]));
        assert_eq!(of(&base, 3.0), (vec![pipeline::PLAIN; 2], vec![false; 2]));
        assert_eq!(of(&base, 0.5), (vec![pipeline::AREA; 2], vec![true; 2]));
        for (upscaling, number) in [
            (ScreenUpscaling::Sgsr1, pipeline::SGSR),
            (ScreenUpscaling::Sgsr1Edge, pipeline::SGSR_EDGE),
            (ScreenUpscaling::Light, pipeline::LIGHT),
            (ScreenUpscaling::Cubic, pipeline::CUBIC),
        ] {
            let mut settings = Settings { screen_upscaling: upscaling, ..base.clone() };
            assert_eq!(of(&settings, 3.0), (vec![number, pipeline::PLAIN], vec![true; 2]));
            assert_eq!(of(&settings, 1.0).0, [pipeline::PLAIN; 2]);
            settings.screen_upscaling_bottom = true;
            assert_eq!(of(&settings, 3.0).0, [number; 2]);
        }

        use StereoRenderOption::*;
        let chosen = |mode| [pipeline_for(mode, [false; 2]), pipeline_for(mode, [true; 2])];
        assert_eq!(chosen(Off), [0, 8]);
        assert_eq!(chosen(SideBySide), [0, 8]);
        assert_eq!(chosen(Anaglyph), [1, 9]);
        assert_eq!((chosen(Interlaced), chosen(ReverseInterlaced)), ([2; 2], [2; 2]));
    }

    #[test]
    fn two_eyes() {
        let screens = screens();
        let of = |settings: &Settings, layout: &FramebufferLayout| {
            let draws = scene(settings, layout, &screens).plan().draws.into_iter();
            draws
                .map(|draw| {
                    let ([x, ..], [end, ..]) = (draw.vertices[0], draw.vertices[1]);
                    (draw.info.screen_left, draw.info.screen_right, draw.info.layer, x, end - x)
                })
                .collect::<Vec<_>>()
        };
        let placed = |mode, width| {
            let mut settings = in_3d(mode);
            let mut layout = layout(&settings, 1);
            (layout.width, layout.top, layout.bottom) = (width, Some(rect(100, 0, 500, 240)), None);
            layout.cardboard.top_right_eye = 120;
            let usual = of(&settings, &layout);
            settings.swap_eyes_3d = true;
            let swapped = of(&settings, &layout);
            assert!(usual.iter().zip(&swapped).all(|(a, b)| (a.0 ^ 1, a.1 ^ 1, a.2, a.3) == (b.0, b.1, b.2, b.3)));
            usual
        };
        use StereoRenderOption::*;
        assert_eq!(placed(SideBySide, 801), [(0, 0, 0, 50.0, 200.0), (1, 1, 1, 450.0, 200.0)]);
        assert_eq!(placed(SideBySideFull, 1200), [(0, 0, 0, 100.0, 400.0), (1, 1, 1, 700.0, 400.0)]);
        assert_eq!(placed(CardboardVr, 1200), [(0, 0, 0, 100.0, 400.0), (1, 1, 1, 720.0, 400.0)]);
        assert_eq!(placed(Anaglyph, 1200), [(0, 1, 0, 100.0, 400.0)]);
        assert_eq!(placed(ReverseInterlaced, 1200), [(0, 1, 0, 100.0, 400.0)]);
    }

    #[test]
    fn order_and_opacity() {
        let screens = screens();
        let of = |swap_screen, additional| {
            let settings = Settings { swap_screen, ..Default::default() };
            let mut layout = layout(&settings, 1);
            (layout.top_opacity, layout.bottom_opacity, layout.additional) = (0.25, 0.75, additional);
            let draws = scene(&settings, &layout, &screens).plan().draws.into_iter();
            draws.map(|draw| (draw.info.screen_left, draw.opacity)).collect::<Vec<_>>()
        };
        assert_eq!(of(false, None), [(0, 1.0), (2, 0.75)]);
        assert_eq!(of(true, None), [(2, 1.0), (0, 0.25)]);
        // The last opacity stays for the additional one.
        assert_eq!(of(false, Some((rect(0, 0, 40, 24), false))), [(0, 1.0), (2, 0.75), (0, 0.75)]);
        assert_eq!(of(true, Some((rect(0, 0, 40, 24), true))), [(2, 1.0), (0, 0.25), (2, 0.25)]);
    }

    #[test]
    fn numbers_for_the_shaders() {
        let screens = screens();
        let settings = Settings { screen_upscaling_sharpness: 150, ..Default::default() };
        let at_2x = layout(&settings, 2);
        let info = scene(&settings, &at_2x, &screens).plan().draws[1].info;
        assert_eq!(info.screen_area, [0.0, 0.0, 0.5, 0.4]);
        assert_eq!(info.image_size, [480.0, 800.0, 1.0 / 480.0, 1.0 / 800.0]);
        assert_eq!((info.output_rows, info.output_columns, info.edge_sharpness), (480.0, 640.0, 1.5));

        // A picture of a preset is upright already.
        let mut upright = screens;
        upright[0] = ScreenImage { width: 800, height: 480, upright: true, ..Default::default() };
        let draw = scene(&settings, &at_2x, &upright).plan().draws[0];
        assert_eq!((draw.info.output_rows, draw.info.output_columns), (480.0, 800.0));
        assert_eq!(draw.info.screen_area, [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(draw.vertices.map(|[_, _, u, v]| [u, v]), [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]]);
    }

    #[test]
    fn the_display_enlarges_plain_pictures() {
        let screens = screens();
        let of =
            |settings: &Settings, scale| native_scale(settings, &layout(settings, scale), &screens, [false; 2], false);
        let filtered = Settings::default();
        assert_eq!((of(&filtered, 1), of(&filtered, 4)), (1.0, 0.25));
        // By whole pixels here, and the rest by the display.
        let sharp = Settings { filter_mode: false, ..Default::default() };
        assert_eq!(of(&sharp, 4), 1.0);
        let mut between = layout(&sharp, 1);
        (between.top, between.bottom) = (Some(rect(0, 0, 1000, 600)), None);
        assert!((native_scale(&sharp, &between, &screens, [false; 2], false) - 0.8).abs() < 1e-6);

        assert_eq!(of(&Settings { use_integer_scaling: true, ..Default::default() }, 4), 0.0);
        assert_eq!(of(&Settings { screen_upscaling: ScreenUpscaling::Light, ..Default::default() }, 4), 0.0);
        assert_eq!(of(&in_3d(StereoRenderOption::Anaglyph), 4), 0.0);
        let at_4x = layout(&filtered, 4);
        assert_eq!(native_scale(&filtered, &at_4x, &screens, [true, false], false), 0.0);
        assert_eq!(native_scale(&filtered, &at_4x, &screens, [false; 2], true), 0.0);
    }

    #[test]
    fn the_cursor_stays_on_the_bottom_screen() {
        let (settings, screens) = (Settings::default(), screens());
        let at_1x = layout(&settings, 1);
        let cross = |at, rotation| {
            Scene { cursor: Some(at), rotation, ..scene(&settings, &at_1x, &screens) }.plan().cursor.unwrap()
        };
        let near = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 1e-5 && (a[1] - b[1]).abs() < 1e-5;
        // The middle of the bottom screen; 8 / 400 and 8 / 480 to the sides.
        let middle = cross([160.0, 120.0], 0);
        assert!(near(middle[0], [-0.004, 0.5 - 8.0 / 480.0]) && near(middle[2], [0.004, 0.5 + 8.0 / 480.0]));
        assert!(near(middle[6], [-0.02, 0.5 - 1.6 / 480.0]) && near(middle[8], [0.02, 0.5 + 1.6 / 480.0]));
        for (rotation, turn) in
            [(1, (|[x, y]| [-y, x]) as fn([f32; 2]) -> [f32; 2]), (2, |[x, y]| [-x, -y]), (3, |[x, y]| [y, -x])]
        {
            assert_eq!(cross([160.0, 120.0], rotation), middle.map(turn));
        }
        let corner = cross([0.0, 240.0], 0);
        assert!(corner.iter().all(|&[x, y]| x >= -0.8 - 1e-6 && y <= 1.0));
    }
}
