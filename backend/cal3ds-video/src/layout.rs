// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-frontend-surface`: Screen layouts, touch mapping, camera interface and image interface.
//!
//! Where the two screens are in a window, and where a touch lands.
//!
//! The arithmetic is the one of the C++ to the bit, so sizes wrap where they wrap there: a padding wider than the
//! window, say, gives a rectangle with its edges the other way round.

mod touch;

pub use touch::{TouchReader, TouchState};

use cal3ds_api::Settings;
use cal3ds_api::host::Display;
use cal3ds_api::settings::{
    AppLayout, AspectRatio, GraphicsApi, LayoutOption, PortraitLayoutOption, SecondaryDisplayLayout,
    SmallScreenPosition, StereoRenderOption, StereoWhichDisplay,
};
use cal3ds_common::math::{Rect, ResolutionScale};

const TOP_WIDTH: u32 = 400;
const BOTTOM_WIDTH: u32 = 320;
/// Of both screens.
const HEIGHT: u32 = 240;

/// Where the pictures of the right eye are, and how far the user moved those of both eyes.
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
    /// As in the C++: `true` when the screens are shown the usual way round, because the console keeps its images
    /// turned by a quarter, and `false` with `upright_screen`.
    pub is_rotated: bool,
    pub top_opacity: f32,
    pub bottom_opacity: f32,
    /// The bottom screen is drawn before the top one, which may lie over it.
    pub bottom_first: bool,
    pub cardboard: Cardboard,
    pub render_3d: StereoRenderOption,
    /// Of the top screen, also where that one is hidden.
    scale: ResolutionScale,
}

/// Whether the top screen is shown in 16:9, or in the shape the aspect ratio setting says, and what a game draws for
/// it is drawn for that shape. With Vulkan only. The bottom screen keeps its shape.
pub fn is_top_screen_wide(settings: &Settings) -> bool {
    settings.wide_top_screen && settings.graphics_api == GraphicsApi::Vulkan
}

/// The width the top screen is shown in for its height of 240: its own, or that of 16:9.
fn top_width(settings: &Settings) -> u32 {
    if is_top_screen_wide(settings) { (HEIGHT * 16).div_ceil(9) } else { TOP_WIDTH }
}

fn is_vertical(position: SmallScreenPosition) -> bool {
    matches!(position, SmallScreenPosition::AboveLarge | SmallScreenPosition::BelowLarge)
}

/// How many times larger the large screen is. The setting of the C++ has this range; at 0 the small one has no end.
fn large_proportion(settings: &Settings) -> f32 {
    settings.large_screen_proportion.clamp(1.0, 16.0)
}

/// The 3D mode of one display (`EmuWindow::get3DMode`, as on Android).
pub fn stereo_mode(display: Display, settings: &Settings) -> StereoRenderOption {
    let shown = match settings.render_3d_which_display {
        StereoWhichDisplay::None => false,
        StereoWhichDisplay::Both => true,
        StereoWhichDisplay::PrimaryOnly => display == Display::Primary,
        StereoWhichDisplay::SecondaryOnly => display == Display::Secondary,
    };
    if shown { settings.render_3d } else { StereoRenderOption::Off }
}

impl FramebufferLayout {
    /// The layout the settings ask for on this display. A window below `minimum_size` counts as that large.
    pub fn from_settings(display: Display, width: u32, height: u32, portrait: bool, settings: &Settings) -> Self {
        let mode = stereo_mode(display, settings);
        let full_stereo = mode == StereoRenderOption::SideBySideFull;
        let app_layout = settings.app_layout[display as usize].as_ref();
        let (min_width, min_height) = match app_layout {
            Some(_) => (2, 1), // `width` may be halved below.
            None => Self::minimum_size(settings, portrait),
        };
        let height = height.max(min_height);
        let mut width = width.max(min_width);
        if full_stereo {
            width /= 2;
        }

        let mut placed = match display {
            _ if let Some(layout) = app_layout => as_the_app_says(settings, layout, width, height),
            Display::Secondary => secondary(settings, width, height),
            Display::Primary if portrait => {
                let (swapped, upright) = (settings.swap_screen, settings.upright_screen);
                match settings.portrait_layout_option {
                    PortraitLayoutOption::PortraitTopFullWidth => {
                        portrait_top_full(settings, width, height, swapped, upright)
                    }
                    PortraitLayoutOption::PortraitCustomLayout => custom(settings, width, height, true),
                    PortraitLayoutOption::PortraitOriginal => {
                        portrait_original(settings, width, height, swapped, upright)
                    }
                }
            }
            Display::Primary => landscape(settings, width, height, settings.swap_screen),
        };
        if full_stereo {
            placed.width = width * 2;
        }
        // Also on a display that shows no 3D.
        if settings.render_3d == StereoRenderOption::CardboardVr {
            let beside = match app_layout {
                Some(_) => placed.show_top && placed.show_bottom,
                None => settings.layout_option == LayoutOption::SideScreen,
            };
            placed.move_for_cardboard(settings, beside);
        }
        placed.finish(settings, mode)
    }

    /// For screenshots and videos: no window, a multiple of the console's size.
    pub fn from_scale(scale: u32, secondary: bool, portrait: bool, settings: &Settings) -> Self {
        assert!(scale > 0);
        let swapped = settings.swap_screen;
        let top_width = top_width(settings);
        let gap = (settings.screen_gap as u32).wrapping_mul(scale);
        let placed = if portrait {
            match settings.portrait_layout_option {
                PortraitLayoutOption::PortraitCustomLayout => {
                    let (width, height) = custom_size(settings, true);
                    custom(settings, width, height, true)
                }
                PortraitLayoutOption::PortraitTopFullWidth => {
                    let width = top_width * scale;
                    // The bottom screen as wide as the top one.
                    let bottom = f64::from(HEIGHT) * f64::from(width) / f64::from(scale) / f64::from(BOTTOM_WIDTH);
                    let height = ((f64::from(HEIGHT) + bottom) as u32 * scale).wrapping_add(gap);
                    portrait_top_full(settings, width, height, swapped, settings.upright_screen)
                }
                PortraitLayoutOption::PortraitOriginal => {
                    portrait_original(settings, top_width * scale, 2 * HEIGHT * scale, swapped, false)
                }
            }
        } else {
            // A second window with a single screen shows the bottom one.
            let swapped = swapped || (secondary && settings.layout_option == LayoutOption::SingleScreen);
            let (width, height) = match settings.layout_option {
                LayoutOption::CustomLayout => custom_size(settings, false),
                LayoutOption::SingleScreen => {
                    ((if swapped { BOTTOM_WIDTH } else { top_width }) * scale, HEIGHT * scale)
                }
                LayoutOption::LargeScreen => {
                    let (large, small) = if swapped { (BOTTOM_WIDTH, top_width) } else { (top_width, BOTTOM_WIDTH) };
                    let small = (small as f32 / large_proportion(settings)) as u32;
                    let small_height = (HEIGHT as f32 / large_proportion(settings)) as u32;
                    if is_vertical(settings.small_screen_position) {
                        (large.max(small) * scale, ((HEIGHT + small_height) * scale).wrapping_add(gap))
                    } else {
                        (((large + small) * scale).wrapping_add(gap), HEIGHT.max(small_height) * scale)
                    }
                }
                LayoutOption::SideScreen => (((top_width + BOTTOM_WIDTH) * scale).wrapping_add(gap), HEIGHT * scale),
                LayoutOption::HybridScreen => {
                    let large = if swapped { BOTTOM_WIDTH } else { top_width };
                    // The column beside the large screen, as in `hybrid`.
                    let column = top_width as f32 / (1.0 + top_width as f32 / BOTTOM_WIDTH as f32);
                    (((large as f32 + column) * scale as f32) as u32, HEIGHT * scale)
                }
                LayoutOption::Default => (top_width * scale, (2 * HEIGHT * scale).wrapping_add(gap)),
            };
            if settings.upright_screen && settings.layout_option != LayoutOption::CustomLayout {
                landscape(settings, height, width, swapped)
            } else {
                landscape(settings, width, height, swapped)
            }
        };
        placed.finish(settings, settings.render_3d)
    }

    /// The pixel size of the top screen compared to the console's, as a resolution to draw in.
    pub fn scaling_ratio(&self) -> ResolutionScale {
        self.scale
    }

    /// Pixel of the touch screen. With `clamp` a point outside goes to the nearest edge, as in a drag.
    pub fn touch(&self, x: u32, y: u32, clamp: bool) -> Option<[u16; 2]> {
        let bottom = self.bottom?;
        let (mut x, mut y) = (x, y);
        if !self.is_within_touchscreen(&bottom, x, y) {
            if !clamp {
                return None;
            }
            x = self.left_eye_x(x);
            let halves = if self.render_3d == StereoRenderOption::SideBySide { 2 } else { 1 };
            x = x.max(bottom.left / halves).min((bottom.right / halves).wrapping_sub(1));
            y = y.max(bottom.top).min(bottom.bottom.wrapping_sub(1));
            if !self.is_within_touchscreen(&bottom, x, y) {
                return None;
            }
        }
        x = self.left_eye_x(x);

        let (left, right) = match self.render_3d {
            StereoRenderOption::SideBySide => (bottom.left / 2, bottom.right / 2),
            _ => (bottom.left, bottom.right),
        };
        let mut at_x = x.wrapping_sub(left) as f32 / right.wrapping_sub(left) as f32;
        let mut at_y = y.wrapping_sub(bottom.top) as f32 / bottom.bottom.wrapping_sub(bottom.top) as f32;
        if !self.is_rotated {
            (at_x, at_y) = (1.0 - at_y, at_x);
        }
        // The C++ gives the game 320 for the first line of an upright screen, which no console does.
        Some([((at_x * 320.0) as u16).min(319), ((at_y * 240.0) as u16).min(239)])
    }

    fn is_within_touchscreen(&self, bottom: &Rect<u32>, x: u32, y: u32) -> bool {
        let half = self.width / 2;
        if !(bottom.top..bottom.bottom).contains(&y) {
            return false;
        }
        match self.render_3d {
            StereoRenderOption::SideBySideFull => {
                let x = if x > half { x - half } else { x };
                (bottom.left..bottom.right).contains(&x)
            }
            StereoRenderOption::SideBySide => {
                let (left, right) = (bottom.left / 2, bottom.right / 2);
                (left..right).contains(&x) || (left.wrapping_add(half)..right.wrapping_add(half)).contains(&x)
            }
            StereoRenderOption::CardboardVr => {
                let right_eye = self.cardboard.bottom_right_eye.wrapping_add(half);
                (bottom.left..bottom.right).contains(&x)
                    || (right_eye..right_eye.wrapping_add(bottom.width())).contains(&x)
            }
            _ => (bottom.left..bottom.right).contains(&x),
        }
    }

    /// A point on the picture of the right eye, moved to the same place on that of the left one.
    fn left_eye_x(&self, x: u32) -> u32 {
        let half = self.width / 2;
        match self.render_3d {
            _ if x < half => x,
            StereoRenderOption::SideBySide | StereoRenderOption::SideBySideFull => x - half,
            StereoRenderOption::CardboardVr => {
                x.wrapping_sub(half).wrapping_add((self.cardboard.x_shift as u32).wrapping_mul(2))
            }
            _ => x,
        }
    }

    /// Smallest window that shows both screens at their own size.
    pub fn minimum_size(settings: &Settings, portrait: bool) -> (u32, u32) {
        if portrait {
            return (TOP_WIDTH, 2 * HEIGHT);
        }
        let swapped = settings.swap_screen;
        let (width, height) = match settings.layout_option {
            LayoutOption::SingleScreen => (if swapped { BOTTOM_WIDTH } else { TOP_WIDTH }, HEIGHT),
            LayoutOption::LargeScreen => {
                let (large, small) = if swapped { (BOTTOM_WIDTH, TOP_WIDTH) } else { (TOP_WIDTH, BOTTOM_WIDTH) };
                let small = (small as f32 / large_proportion(settings)) as u32;
                let small_height = (HEIGHT as f32 / large_proportion(settings)) as u32;
                if is_vertical(settings.small_screen_position) {
                    (large.max(small), HEIGHT + small_height)
                } else {
                    (large + small, HEIGHT.max(small_height))
                }
            }
            LayoutOption::SideScreen => (TOP_WIDTH + BOTTOM_WIDTH, HEIGHT),
            _ => (TOP_WIDTH, 2 * HEIGHT),
        };
        if settings.upright_screen { (height, width) } else { (width, height) }
    }
}

/// A layout in the making. Hidden screens have a place too: the resolution to draw in follows from the top one.
struct Placed {
    width: u32,
    height: u32,
    top: Rect<u32>,
    bottom: Rect<u32>,
    show_top: bool,
    show_bottom: bool,
    additional: Option<(Rect<u32>, bool)>,
    upright: bool,
    top_opacity: f32,
    bottom_opacity: f32,
    /// `None` is as `swap_screen` says.
    bottom_first: Option<bool>,
    cardboard: Cardboard,
}

impl Placed {
    fn new(width: u32, height: u32, top: Rect<u32>, bottom: Rect<u32>) -> Self {
        Self {
            width,
            height,
            top,
            bottom,
            show_top: true,
            show_bottom: true,
            additional: None,
            upright: false,
            top_opacity: 1.0,
            bottom_opacity: 1.0,
            bottom_first: None,
            cardboard: Cardboard::default(),
        }
    }

    /// Turned by a quarter, if asked for: the layouts below are made for the window as it looks to a turned head.
    fn turned(mut self, upright: bool) -> Self {
        if upright {
            std::mem::swap(&mut self.width, &mut self.height);
            let height = self.height;
            let turn = |rect: Rect<u32>| Rect {
                left: rect.top,
                right: rect.bottom,
                top: height.wrapping_sub(rect.right),
                bottom: height.wrapping_sub(rect.left),
            };
            self.top = turn(self.top);
            self.bottom = turn(self.bottom);
            self.additional = self.additional.map(|(rect, is_bottom)| (turn(rect), is_bottom));
            self.upright = true;
        }
        self
    }

    /// Both screens up, so that one of them starts at the upper edge.
    fn at_upper_edge(mut self, swapped: bool) -> Self {
        let up = if swapped { self.bottom.top } else { self.top.top }.wrapping_neg();
        self.top = self.top.translate_y(up);
        self.bottom = self.bottom.translate_y(up);
        self
    }

    /// Half the size and less, for one eye, and a second place for the other eye.
    /// `beside`: a window that is wider than tall has both screens, next to each other.
    fn move_for_cardboard(&mut self, settings: &Settings, beside: bool) {
        let size = |rect: &Rect<u32>| {
            let part = |length: u32| (length / 2).wrapping_mul(settings.cardboard_screen_size) / 100;
            (part(rect.width()), part(rect.height()))
        };
        let (top, bottom) = (size(&self.top), size(&self.bottom));
        let swapped = settings.swap_screen;
        // Upper left corners, and the size of both screens together.
        let (mut top_at, mut bottom_at) = ((0, 0), (0, 0));
        let mut all = if swapped { bottom } else { top };
        if self.height > self.width {
            if settings.portrait_layout_option != PortraitLayoutOption::PortraitCustomLayout {
                all = (top.0, top.1.wrapping_add(bottom.1));
                bottom_at.0 = top.0.wrapping_sub(bottom.0) / 2;
                if swapped {
                    top_at.1 = bottom.1;
                } else {
                    bottom_at.1 = top.1;
                }
            }
        } else if beside {
            all.0 = top.0.wrapping_add(bottom.0);
            if swapped {
                top_at.0 = bottom.0;
            } else {
                bottom_at.0 = top.0;
            }
        }

        let max_x = ((self.width / 2).wrapping_sub(all.0) / 2) as i32;
        let max_y = (self.height.wrapping_sub(all.1) / 2) as i32;
        let shift_x = settings.cardboard_x_shift.wrapping_mul(max_x) / 100;
        let shift_y = settings.cardboard_y_shift.wrapping_mul(max_y) / 100;
        let place = |at: (u32, u32), (width, height): (u32, u32)| {
            let centre = at.0.wrapping_add(max_x as u32);
            let left = centre.wrapping_add_signed(shift_x);
            let top = at.1.wrapping_add(max_y as u32).wrapping_add_signed(shift_y);
            (rect_at(left, top, width, height), centre.wrapping_sub(shift_x as u32))
        };
        (self.top, self.cardboard.top_right_eye) = place(top_at, top);
        (self.bottom, self.cardboard.bottom_right_eye) = place(bottom_at, bottom);
        self.cardboard.x_shift = shift_x;
    }

    fn finish(self, settings: &Settings, render_3d: StereoRenderOption) -> FramebufferLayout {
        // Shown wider than it is, the top screen is drawn in what its height needs, 4.5 times at 1080 lines and not
        // 4.8 times for the width: that falls short of the display by as much as it is stretched.
        let scale = match (self.upright, is_top_screen_wide(settings)) {
            (true, _) => ResolutionScale::covering(self.top.width(), HEIGHT),
            (false, true) => ResolutionScale::covering(self.top.height(), HEIGHT),
            (false, false) => ResolutionScale::covering(self.top.width(), TOP_WIDTH),
        };
        FramebufferLayout {
            width: self.width,
            height: self.height,
            top: self.show_top.then_some(self.top),
            bottom: self.show_bottom.then_some(self.bottom),
            additional: self.additional,
            is_rotated: !self.upright,
            top_opacity: self.top_opacity,
            bottom_opacity: self.bottom_opacity,
            bottom_first: self.bottom_first.unwrap_or(settings.swap_screen),
            cardboard: self.cardboard,
            render_3d,
            scale,
        }
    }
}

fn rect_at(left: u32, top: u32, width: u32, height: u32) -> Rect<u32> {
    Rect { left, top, right: left.wrapping_add(width), bottom: top.wrapping_add(height) }
}

/// The largest size of an aspect ratio (height by width) in the window, rounded.
fn fit_ratio(width: u32, height: u32, ratio: f32) -> (u32, u32) {
    let scale = (width as f32).min(height as f32 / ratio);
    (scale.round() as u32, (scale * ratio).round() as u32)
}

/// The largest size of the shape of `inner` in the window, rounded down, unlike in `fit_ratio`. `integer` allows only
/// whole multiples, if there is room for one.
fn fit_size(width: u32, height: u32, inner: (u32, u32), integer: bool) -> (u32, u32) {
    let mut scale = (width as f32 / inner.0 as f32).min(height as f32 / inner.1 as f32);
    if integer && scale >= 1.0 {
        scale = scale.floor();
    }
    ((inner.0 as f32 * scale) as u32, (inner.1 as f32 * scale) as u32)
}

/// The places that the app gives. A screen that it does not show keeps the place of a single one, for the resolution.
fn as_the_app_says(settings: &Settings, layout: &AppLayout, width: u32, height: u32) -> Placed {
    let mut placed = single(settings, width, height, false, false, false);
    placed.show_top = false;
    let side = |share: f32, length: u32| (share.clamp(0.0, 1.0) * length as f32).round() as u32;
    for (index, place) in layout.places.iter().enumerate() {
        let [left, top, right, bottom] = place.rect;
        let rect = Rect {
            left: side(left, width),
            top: side(top, height),
            right: side(right, width),
            bottom: side(bottom, height),
        };
        let opacity = if index == 0 { 1.0 } else { layout.opacity };
        match place.bottom_screen {
            true if !placed.show_bottom => {
                (placed.bottom, placed.show_bottom, placed.bottom_opacity) = (rect, true, opacity);
                placed.bottom_first.get_or_insert(true);
            }
            false if !placed.show_top => {
                (placed.top, placed.show_top, placed.top_opacity) = (rect, true, opacity);
                placed.bottom_first.get_or_insert(false);
            }
            bottom_screen => placed.additional = Some((rect, bottom_screen)),
        }
    }
    placed
}

/// The layout option of the main window.
fn landscape(settings: &Settings, width: u32, height: u32, swapped: bool) -> Placed {
    let upright = settings.upright_screen;
    match settings.layout_option {
        LayoutOption::CustomLayout => custom(settings, width, height, false),
        LayoutOption::SingleScreen => single(settings, width, height, swapped, upright, false),
        LayoutOption::LargeScreen => {
            let (proportion, position) = (large_proportion(settings), settings.small_screen_position);
            large(settings, width, height, swapped, upright, proportion, position)
        }
        LayoutOption::HybridScreen => hybrid(settings, width, height, swapped, upright),
        LayoutOption::SideScreen => {
            large(settings, width, height, swapped, upright, 1.0, SmallScreenPosition::MiddleRight)
        }
        LayoutOption::Default => large(settings, width, height, swapped, upright, 1.0, SmallScreenPosition::BelowLarge),
    }
}

/// The layout of the second display (`AndroidSecondaryLayout`).
fn secondary(settings: &Settings, width: u32, height: u32) -> Placed {
    let upright = settings.upright_screen;
    let large = |proportion, position| large(settings, width, height, false, upright, proportion, position);
    let single = |bottom| single(settings, width, height, bottom, upright, true);
    match settings.secondary_display_layout {
        SecondaryDisplayLayout::TopScreenOnly => single(false),
        SecondaryDisplayLayout::BottomScreenOnly => single(true),
        SecondaryDisplayLayout::SideBySide => large(1.0, SmallScreenPosition::MiddleRight),
        SecondaryDisplayLayout::LargeScreen => large(large_proportion(settings), settings.small_screen_position),
        SecondaryDisplayLayout::Original => large(1.0, SmallScreenPosition::BelowLarge),
        SecondaryDisplayLayout::Hybrid => hybrid(settings, width, height, false, upright),
        // Nobody should ask with `None`.
        SecondaryDisplayLayout::None | SecondaryDisplayLayout::OppositeScreenOnly => single(!settings.swap_screen),
    }
}

/// Both screens in the same width, at the upper edge.
fn portrait_top_full(settings: &Settings, width: u32, height: u32, swapped: bool, upright: bool) -> Placed {
    let (top, bottom) = (top_width(settings) as f32, BOTTOM_WIDTH as f32);
    let proportion = if swapped { top / bottom } else { bottom / top };
    large(settings, width, height, swapped, upright, proportion, SmallScreenPosition::BelowLarge).at_upper_edge(swapped)
}

/// Both screens in the same height, at the upper edge.
fn portrait_original(settings: &Settings, width: u32, height: u32, swapped: bool, upright: bool) -> Placed {
    large(settings, width, height, swapped, upright, 1.0, SmallScreenPosition::BelowLarge).at_upper_edge(swapped)
}

/// Only the top screen, or with `swapped` only the bottom one. A fixed aspect ratio is chosen for the main display, so
/// on a second one it is the top screen's alone.
fn single(
    settings: &Settings,
    mut width: u32,
    mut height: u32,
    swapped: bool,
    upright: bool,
    is_second_display: bool,
) -> Placed {
    assert!(width > 0 && height > 0);
    if upright {
        std::mem::swap(&mut width, &mut height);
    }
    let integer = settings.use_integer_scaling;
    let wide = is_top_screen_wide(settings);
    let bottom_as_it_is = fit_size(width, height, (BOTTOM_WIDTH, HEIGHT), integer);

    let both = |ratio| {
        let size = fit_ratio(width, height, ratio);
        (size, size)
    };
    let (top, mut bottom) = match settings.aspect_ratio {
        // To the pixel: 240 lines have no whole width in 16:9.
        AspectRatio::Default if wide && !integer => (fit_ratio(width, height, 9.0 / 16.0), bottom_as_it_is),
        // Only here integer scaling applies.
        AspectRatio::Default => (fit_size(width, height, (top_width(settings), HEIGHT), integer), bottom_as_it_is),
        AspectRatio::Stretch => both(height as f32 / width as f32),
        AspectRatio::R16x9 => both(9.0 / 16.0),
        AspectRatio::R4x3 => both(3.0 / 4.0),
        AspectRatio::R21x9 => both(9.0 / 21.0),
        AspectRatio::R16x10 => both(10.0 / 16.0),
    };
    if wide || (is_second_display && settings.aspect_ratio != AspectRatio::Stretch) {
        // The shape is the top screen's: the bottom screen, on a second display say, keeps its own.
        // (16:9 for the main display left bars on a second one of 4:3, its very shape.)
        bottom = bottom_as_it_is;
    }

    let stretched = if swapped { settings.screen_bottom_stretch } else { settings.screen_top_stretch };
    let (top, bottom) = if stretched {
        let padded = |x: u16, y: u16| {
            let (x, y) = (u32::from(x), u32::from(y));
            Rect { left: x, top: y, right: width.wrapping_sub(x), bottom: height.wrapping_sub(y) }
        };
        (
            padded(settings.screen_top_leftright_padding, settings.screen_top_topbottom_padding),
            padded(settings.screen_bottom_leftright_padding, settings.screen_bottom_topbottom_padding),
        )
    } else {
        let centred = |(w, h): (u32, u32)| rect_at(width.wrapping_sub(w) / 2, height.wrapping_sub(h) / 2, w, h);
        (centred(top), centred(bottom))
    };
    Placed { show_top: !swapped, show_bottom: swapped, ..Placed::new(width, height, top, bottom) }.turned(upright)
}

/// One screen, the bottom one with `swapped`, and beside, above or below it the other one, `proportion` times smaller.
fn large(
    settings: &Settings,
    mut width: u32,
    mut height: u32,
    swapped: bool,
    upright: bool,
    proportion: f32,
    position: SmallScreenPosition,
) -> Placed {
    assert!(width > 0 && height > 0);
    if upright {
        std::mem::swap(&mut width, &mut height);
    }
    // Find the box around both screens in the console's pixels, and make it as large as the window allows.
    let (top, bottom) = (top_width(settings), BOTTOM_WIDTH);
    let (large_width, small_width) = if swapped { (bottom, top) } else { (top, bottom) };
    let small_width = (small_width as f32 / proportion) as u32;
    let small_height = (HEIGHT as f32 / proportion) as u32;
    let gap = settings.screen_gap as u32;
    let all = if is_vertical(position) {
        (large_width.max(small_width), (HEIGHT + small_height).wrapping_add(gap))
    } else {
        ((large_width + small_width).wrapping_add(gap), HEIGHT.max(small_height))
    };
    let (all_width, all_height) = fit_size(width, height, all, settings.use_integer_scaling);
    let left = width.wrapping_sub(all_width) / 2;
    let top = height.wrapping_sub(all_height) / 2;

    let scale = all_height as f32 / all.1 as f32;
    let gap = (gap as f32 * scale) as u32;
    let scaled = |width: u32, height: u32| Rect {
        left,
        top,
        right: (width as f32 * scale + left as f32) as u32,
        bottom: (height as f32 * scale + top as f32) as u32,
    };
    let mut large = scaled(large_width, HEIGHT);
    let mut small = scaled(small_width, small_height);

    let middle = large.height().wrapping_sub(small.height()) / 2;
    let lower = large.bottom.wrapping_sub(small.bottom);
    let beside_large = large.width().wrapping_add(gap);
    let beside_small = small.width().wrapping_add(gap);
    match position {
        SmallScreenPosition::TopRight => small = small.translate_x(beside_large),
        SmallScreenPosition::MiddleRight => small = small.translate_x(beside_large).translate_y(middle),
        SmallScreenPosition::BottomRight => small = small.translate_x(beside_large).translate_y(lower),
        SmallScreenPosition::TopLeft => large = large.translate_x(beside_small),
        SmallScreenPosition::MiddleLeft => {
            large = large.translate_x(beside_small);
            small = small.translate_y(middle);
        }
        SmallScreenPosition::BottomLeft => {
            large = large.translate_x(beside_small);
            small = small.translate_y(lower);
        }
        SmallScreenPosition::AboveLarge | SmallScreenPosition::BelowLarge => {
            if position == SmallScreenPosition::AboveLarge {
                large = large.translate_y(small.height().wrapping_add(gap));
            } else {
                small = small.translate_y(large.height().wrapping_add(gap));
            }
            // The "large" screen may be the narrower one.
            if large.width() < all_width {
                large = large.translate_x((all_width - large.width()) / 2);
            }
            let centre = large.left.wrapping_sub(left).wrapping_add(large.width() / 2);
            small = small.translate_x(centre.wrapping_sub(small.width() / 2));
        }
    }
    let (top, bottom) = if swapped { (small, large) } else { (large, small) };
    Placed::new(width, height, top, bottom).turned(upright)
}

/// One screen large, and a column beside it with both of them.
fn hybrid(settings: &Settings, mut width: u32, mut height: u32, swapped: bool, upright: bool) -> Placed {
    if upright {
        std::mem::swap(&mut width, &mut height);
    }
    // 2.25 and 1.8 for the top screen in its own shape: the column beside the large screen then has room for both
    // screens, each in its shape.
    let (top, bottom) = (top_width(settings) as f32, BOTTOM_WIDTH as f32);
    let (proportion, position) = if swapped {
        (1.0 + top / bottom, SmallScreenPosition::TopRight)
    } else {
        (1.0 + bottom / top, SmallScreenPosition::BottomRight)
    };
    let mut placed = large(settings, width, height, swapped, false, proportion, position);
    let additional = if swapped {
        Rect { top: placed.top.bottom, bottom: placed.bottom.bottom, ..placed.top }
    } else {
        Rect { top: placed.top.top, bottom: placed.bottom.top, ..placed.bottom }
    };
    placed.additional = Some((additional, swapped));
    placed.turned(upright)
}

/// The rectangles of the custom layout: left, top, width and height of the first and the second screen.
fn custom_rects(settings: &Settings, portrait: bool) -> [Rect<u32>; 2] {
    let s = settings;
    let rects = if portrait {
        [
            [
                s.custom_portrait_top_x,
                s.custom_portrait_top_y,
                s.custom_portrait_top_width,
                s.custom_portrait_top_height,
            ],
            [
                s.custom_portrait_bottom_x,
                s.custom_portrait_bottom_y,
                s.custom_portrait_bottom_width,
                s.custom_portrait_bottom_height,
            ],
        ]
    } else {
        [
            [s.custom_top_x, s.custom_top_y, s.custom_top_width, s.custom_top_height],
            [s.custom_bottom_x, s.custom_bottom_y, s.custom_bottom_width, s.custom_bottom_height],
        ]
    };
    rects.map(|rect| {
        let [x, y, width, height] = rect.map(u32::from);
        rect_at(x, y, width, height)
    })
}

/// The window that just holds the custom layout.
fn custom_size(settings: &Settings, portrait: bool) -> (u32, u32) {
    let [first, second] = custom_rects(settings, portrait);
    (first.right.max(second.right), first.bottom.max(second.bottom))
}

/// Both screens where the user put them. `swap_screen` exchanges them. The screen that is drawn last can be see-through,
/// but not in the portrait layout.
fn custom(settings: &Settings, mut width: u32, mut height: u32, portrait: bool) -> Placed {
    let upright = settings.upright_screen;
    if upright {
        std::mem::swap(&mut width, &mut height);
    }
    let [mut top, mut bottom] = custom_rects(settings, portrait);
    if settings.swap_screen {
        std::mem::swap(&mut top, &mut bottom);
    }
    let mut placed = Placed::new(width, height, top, bottom);
    let opacity = f32::from(settings.custom_second_layer_opacity) / 100.0;
    if !portrait && opacity < 1.0 {
        if settings.swap_screen {
            placed.top_opacity = opacity;
        } else {
            placed.bottom_opacity = opacity;
        }
    }
    placed.turned(upright)
}

#[cfg(test)]
mod tests;
