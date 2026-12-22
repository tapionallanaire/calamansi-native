// SPDX-License-Identifier: GPL-3.0-or-later
//! `golden.txt` was written by the C++ `framebuffer_layout.cpp` and `emu_window.cpp`, compiled for Android on a PC, from
//! random settings. A line has the window (or the scale) and the settings that are not the default, then the layout,
//! then touches: the point, the pixel of a press there, and that of a drag to it.

use super::*;
use std::fmt::{Debug, Write};
use std::sync::Arc;

const GOLDEN: &str = include_str!("golden.txt");

struct Case {
    settings: Settings,
    display: Display,
    portrait: bool,
    scale: Option<u32>,
    width: u32,
    height: u32,
}

/// The variant with this number.
fn variant<T: Copy>(all: &[T], text: &str) -> T {
    all[text.parse::<usize>().unwrap()]
}

fn parse(line: &str) -> Case {
    let mut case = Case {
        settings: Settings::default(),
        display: Display::Primary,
        portrait: false,
        scale: None,
        width: 0,
        height: 0,
    };
    for pair in line.split_whitespace() {
        let (key, value) = pair.split_once('=').unwrap();
        let s = &mut case.settings;
        match key {
            "w" => case.width = value.parse().unwrap(),
            "h" => case.height = value.parse().unwrap(),
            "scale" => case.scale = Some(value.parse().unwrap()),
            "secondary" => case.display = Display::Secondary,
            "portrait" => case.portrait = true,
            "graphics_api" => s.graphics_api = GraphicsApi::Software,
            "layout_option" => {
                use LayoutOption::*;
                s.layout_option =
                    variant(&[Default, SingleScreen, LargeScreen, SideScreen, HybridScreen, CustomLayout], value);
            }
            "portrait_layout_option" => {
                use PortraitLayoutOption::*;
                s.portrait_layout_option =
                    variant(&[PortraitTopFullWidth, PortraitCustomLayout, PortraitOriginal], value);
            }
            "secondary_display_layout" => {
                use SecondaryDisplayLayout::*;
                s.secondary_display_layout = variant(
                    &[
                        None,
                        TopScreenOnly,
                        BottomScreenOnly,
                        SideBySide,
                        OppositeScreenOnly,
                        Original,
                        Hybrid,
                        LargeScreen,
                    ],
                    value,
                );
            }
            "small_screen_position" => {
                use SmallScreenPosition::*;
                s.small_screen_position = variant(
                    &[TopRight, MiddleRight, BottomRight, TopLeft, MiddleLeft, BottomLeft, AboveLarge, BelowLarge],
                    value,
                );
            }
            "render_3d" => {
                use StereoRenderOption::*;
                s.render_3d = variant(
                    &[Off, SideBySide, SideBySideFull, Anaglyph, Interlaced, ReverseInterlaced, CardboardVr],
                    value,
                );
            }
            "render_3d_which_display" => {
                use StereoWhichDisplay::*;
                s.render_3d_which_display = variant(&[None, Both, PrimaryOnly, SecondaryOnly], value);
            }
            "aspect_ratio" => {
                use AspectRatio::*;
                s.aspect_ratio = variant(&[Default, R16x9, R4x3, R21x9, R16x10, Stretch], value);
            }
            "large_screen_proportion" => s.large_screen_proportion = value.parse().unwrap(),
            "screen_gap" => s.screen_gap = value.parse().unwrap(),
            "custom_second_layer_opacity" => s.custom_second_layer_opacity = value.parse().unwrap(),
            "cardboard_screen_size" => s.cardboard_screen_size = value.parse().unwrap(),
            "cardboard_x_shift" => s.cardboard_x_shift = value.parse().unwrap(),
            "cardboard_y_shift" => s.cardboard_y_shift = value.parse().unwrap(),
            "screen_top_leftright_padding" => s.screen_top_leftright_padding = value.parse().unwrap(),
            "screen_top_topbottom_padding" => s.screen_top_topbottom_padding = value.parse().unwrap(),
            "screen_bottom_leftright_padding" => s.screen_bottom_leftright_padding = value.parse().unwrap(),
            "screen_bottom_topbottom_padding" => s.screen_bottom_topbottom_padding = value.parse().unwrap(),
            "custom_top_x" => s.custom_top_x = value.parse().unwrap(),
            "custom_top_y" => s.custom_top_y = value.parse().unwrap(),
            "custom_top_width" => s.custom_top_width = value.parse().unwrap(),
            "custom_top_height" => s.custom_top_height = value.parse().unwrap(),
            "custom_bottom_x" => s.custom_bottom_x = value.parse().unwrap(),
            "custom_bottom_y" => s.custom_bottom_y = value.parse().unwrap(),
            "custom_bottom_width" => s.custom_bottom_width = value.parse().unwrap(),
            "custom_bottom_height" => s.custom_bottom_height = value.parse().unwrap(),
            "custom_portrait_top_x" => s.custom_portrait_top_x = value.parse().unwrap(),
            "custom_portrait_top_y" => s.custom_portrait_top_y = value.parse().unwrap(),
            "custom_portrait_top_width" => s.custom_portrait_top_width = value.parse().unwrap(),
            "custom_portrait_top_height" => s.custom_portrait_top_height = value.parse().unwrap(),
            "custom_portrait_bottom_x" => s.custom_portrait_bottom_x = value.parse().unwrap(),
            "custom_portrait_bottom_y" => s.custom_portrait_bottom_y = value.parse().unwrap(),
            "custom_portrait_bottom_width" => s.custom_portrait_bottom_width = value.parse().unwrap(),
            "custom_portrait_bottom_height" => s.custom_portrait_bottom_height = value.parse().unwrap(),
            "swap_screen" => s.swap_screen = true,
            "upright_screen" => s.upright_screen = true,
            "use_integer_scaling" => s.use_integer_scaling = true,
            "wide_top_screen" => s.wide_top_screen = true,
            "screen_top_stretch" => s.screen_top_stretch = true,
            "screen_bottom_stretch" => s.screen_bottom_stretch = true,
            _ => panic!("{key}"),
        }
    }
    case
}

fn put(out: &mut String, value: impl Debug) {
    write!(out, " {value:?}").unwrap();
}
fn put_rect(out: &mut String, rect: Option<Rect<u32>>) {
    match rect {
        Some(rect) => write!(out, " {} {} {} {}", rect.left, rect.top, rect.right, rect.bottom).unwrap(),
        None => out.push_str(" -"),
    }
}

fn describe(layout: &FramebufferLayout) -> String {
    let mut out = String::new();
    put(&mut out, layout.width);
    put(&mut out, layout.height);
    put_rect(&mut out, layout.top);
    put_rect(&mut out, layout.bottom);
    put_rect(&mut out, layout.additional.map(|(rect, _)| rect));
    if let Some((_, is_bottom)) = layout.additional {
        put(&mut out, u8::from(is_bottom));
    }
    put(&mut out, u8::from(layout.is_rotated));
    write!(out, " {} {}", layout.top_opacity, layout.bottom_opacity).unwrap();
    put(&mut out, layout.cardboard.top_right_eye);
    put(&mut out, layout.cardboard.bottom_right_eye);
    put(&mut out, layout.cardboard.x_shift);
    put(&mut out, layout.render_3d as u32);
    put(&mut out, layout.scaling_ratio().steps());
    out
}

#[test]
fn layouts_and_touches_are_those_of_the_cpp() {
    let mut cases = 0;
    for line in GOLDEN.lines() {
        let (input, expected) = line.split_once(" |").unwrap();
        let case = parse(input);
        let s = &case.settings;
        let actual = if let Some(scale) = case.scale {
            describe(&FramebufferLayout::from_scale(scale, case.display == Display::Secondary, case.portrait, s))
        } else {
            let layout = FramebufferLayout::from_settings(case.display, case.width, case.height, case.portrait, s);
            let mut out = describe(&layout);
            let (width, height) = FramebufferLayout::minimum_size(s, case.portrait);
            write!(out, " {width} {height} |").unwrap();
            for touch in expected.split_once('|').unwrap().1.split_whitespace() {
                let point = touch.split(':').next().unwrap();
                let (x, y) = point.split_once(',').unwrap();
                let (x, y) = (x.parse().unwrap(), y.parse().unwrap());
                let pixel = |clamp| match layout.touch(x, y, clamp) {
                    Some([x, y]) => format!("{x},{y}"),
                    None => "-".to_owned(),
                };
                write!(out, " {point}:{}:{}", pixel(false), pixel(true)).unwrap();
            }
            out
        };
        assert_eq!(actual, expected, "{input}");
        cases += 1;
    }
    assert!(cases >= 300);
}

/// Every layout without paddings, custom places or cardboard lies in the window, for a window of at least the minimum.
#[test]
fn screens_lie_in_the_window_and_touches_on_the_bottom_one() {
    use SmallScreenPosition::*;
    let options = [
        LayoutOption::Default,
        LayoutOption::SingleScreen,
        LayoutOption::LargeScreen,
        LayoutOption::SideScreen,
        LayoutOption::HybridScreen,
    ];
    for bits in 0..16 {
        let mut settings = Settings {
            swap_screen: bits & 1 != 0,
            upright_screen: bits & 2 != 0,
            use_integer_scaling: bits & 4 != 0,
            wide_top_screen: bits & 8 != 0,
            ..Settings::default()
        };
        for option in options {
            settings.layout_option = option;
            for position in
                [TopRight, MiddleRight, BottomRight, TopLeft, MiddleLeft, BottomLeft, AboveLarge, BelowLarge]
            {
                settings.small_screen_position = position;
                for (width, height) in [(1920, 1080), (1080, 1920), (1240, 1080), (2561, 1439)] {
                    let layout = FramebufferLayout::from_settings(Display::Primary, width, height, false, &settings);
                    let additional = layout.additional.map(|(rect, _)| rect);
                    for rect in [layout.top, layout.bottom, additional].into_iter().flatten() {
                        assert!(rect.left <= rect.right && rect.right <= width, "{layout:?}");
                        assert!(rect.top <= rect.bottom && rect.bottom <= height, "{layout:?}");
                    }
                    let Some(bottom) = layout.bottom else { continue };
                    // An upright console lies on its left side: its x goes up in the window, its y to the right.
                    let upright = settings.upright_screen;
                    let (across, down) = if upright { (240, 320) } else { (320, 240) };
                    if bottom.width() < across || bottom.height() < down {
                        continue;
                    }
                    for [x, y] in [[0, 0], [319, 239], [17, 200], [160, 1]] {
                        let at = |pixel: u32, of: u32, size: u32| (2 * pixel + 1) * size / (2 * of);
                        let (right, below) = if upright { (y, 319 - x) } else { (x, y) };
                        let window = (
                            bottom.left + at(right, across, bottom.width()),
                            bottom.top + at(below, down, bottom.height()),
                        );
                        let [touched_x, touched_y] = layout.touch(window.0, window.1, false).unwrap();
                        assert!(touched_x.abs_diff(x as u16) <= 1 && touched_y.abs_diff(y as u16) <= 1);
                    }
                }
            }
        }
    }
}

#[test]
fn a_proportion_out_of_range_counts_as_the_nearest_one() {
    let layout = |large_screen_proportion| {
        let settings =
            Settings { layout_option: LayoutOption::LargeScreen, large_screen_proportion, ..Settings::default() };
        let scaled = FramebufferLayout::from_scale(2, false, false, &settings);
        (FramebufferLayout::from_settings(Display::Primary, 1920, 1080, false, &settings), scaled)
    };
    assert_eq!(layout(0.0), layout(1.0));
    assert_eq!(layout(-3.0), layout(1.0));
    assert_eq!(layout(100.0), layout(16.0));
}

#[test]
fn a_tap_between_two_reads_is_seen_once() {
    let layout = FramebufferLayout::from_settings(Display::Primary, 400, 480, false, &Settings::default());
    let state = Arc::new(TouchState::default());
    let mut reader = TouchReader::new(state.clone());
    assert_eq!(reader.read(), None);

    // Outside of the bottom screen, and a drag that did not start on it.
    assert!(!state.pressed(&layout, 200, 100));
    state.moved(&layout, 200, 300);
    assert_eq!(reader.read(), None);

    assert!(state.pressed(&layout, 40 + 10, 240 + 20));
    state.moved(&layout, 40 + 11, 240 + 20);
    state.released();
    state.released();
    assert_eq!(reader.read(), Some([11, 20]));
    assert_eq!(reader.read(), None);

    // Held for several reads, and dragged off the screen.
    assert!(state.pressed(&layout, 40, 240));
    assert_eq!(reader.read(), Some([0, 0]));
    state.moved(&layout, 399, 0);
    assert_eq!(reader.read(), Some([319, 0]));
    assert_eq!(reader.read(), Some([319, 0]));
    state.released();
    assert_eq!(reader.read(), None);

    // The end of one touch and the start of another: the one that is there counts.
    state.set(Some([1, 2]));
    state.set(None);
    state.set(Some([3, 4]));
    assert_eq!(reader.read(), Some([3, 4]));
    state.set(None);
    assert_eq!(reader.read(), None);
}
