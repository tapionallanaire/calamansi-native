//! Where the two screens go on the displays, how they look there, and which bottom-screen pixel a
//! finger touches. Drawing (`VulkanPresenter`) and touch share `View::places`, so a touch always
//! lands on the picture under it.

use crate::options::{self, WIDE_TOP};
use crate::NativeTitleSession;
use serde::Deserialize;
use zakuro_gpu::backend::vulkan::VulkanPresenter;
use zakuro_gpu::Panel;
use zakuro_gpu::backend::{
    panel_touch, Anchor, Inset, Presenter, ScreenFilter, ScreenLayout, Shown, Stereo, StereoMode, View,
    Viewport, TOP_WIDTH,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    Stacked,
    SideBySide,
    TopOnly,
    BottomOnly,
    LargeTop,
    LargeBoth,
    OneScreen,
    PictureInPicture,
    Custom,
}

/// What the other display shows: the screen the main one leaves out, or always the same, whatever the main one has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecondShows {
    Other,
    Top,
    Bottom,
    Both,
}

/// Where the touch screen is while the game plays on a TV: on the device alone, or on the TV too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TvTouch {
    Device,
    Tv,
}

/// The player's own places of the two screens, the top one's first: left, top, width and height in ten-thousandths
/// of the window. `CustomLayout.kt` writes them as `x,y,w,h;x,y,w,h|x,y,w,h;x,y,w,h`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(from = "String")]
pub struct CustomLayout {
    pub sideways: [[u16; 4]; 2],
    pub upright: [[u16; 4]; 2],
}

impl Default for CustomLayout {
    fn default() -> Self {
        Self {
            sideways: [[0, 0, 7143, 10_000], [7143, 5000, 2857, 5000]],
            upright: [[0, 0, 10_000, 3300], [1000, 3300, 8000, 3300]],
        }
    }
}

impl From<String> for CustomLayout {
    /// Anything that is not such a layout gives the one the app starts from.
    fn from(text: String) -> Self {
        fn exactly<T, const N: usize>(text: &str, by: char, part: impl Fn(&str) -> Option<T>) -> Option<[T; N]> {
            text.split(by).map(part).collect::<Option<Vec<T>>>()?.try_into().ok()
        }
        let place = |text: &str| {
            let [x, y, width, height] = exactly(text, ',', |n| n.trim().parse::<u16>().ok())?;
            let (width, height) = (width.clamp(500, 10_000), height.clamp(500, 10_000));
            Some([x.min(10_000 - width), y.min(10_000 - height), width, height])
        };
        match exactly(&text, '|', |half| exactly(half, ';', place)) {
            Some([sideways, upright]) => Self { sideways, upright },
            None => Self::default(),
        }
    }
}

/// The player's choices, as `ScreenSettings.kt` writes them.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(default)]
pub struct ScreenSettings {
    /// On one display: the layout of a window wider than tall, and of one taller than wide.
    pub layout: Layout,
    pub portrait_layout: Layout,
    /// The bottom screen over the top one, its height in percent of the top screen's.
    pub popup_size: i32,
    pub popup_place: Anchor,
    pub pip_size: i32,
    pub pip_place: Anchor,
    /// The small screen beside the large one, its height in percent of the large one's.
    pub large_size: i32,
    pub large_place: Anchor,
    pub custom: CustomLayout,
    /// The space between two screens beside each other, in the console's pixels.
    pub screen_gap: i32,
    /// How solid the screen over the other one is, in percent.
    pub second_opacity: i32,
    pub second_shows: SecondShows,
    pub tv_touch: TvTouch,
    /// 400 is the console's shape. Wider ones suit a game with a widescreen code.
    pub top_width: f32,
    pub stretch: bool,
    pub second_stretch: bool,
    pub integer_scale: bool,
    pub stereo: StereoMode,
    /// The console's 3D slider, 0 to 1. The game sees it only while `stereo` shows the 3D.
    pub slider_3d: f32,
    pub stereo_swap: bool,
}

impl Default for ScreenSettings {
    fn default() -> Self {
        Self {
            layout: Layout::LargeTop,
            portrait_layout: Layout::Stacked,
            popup_size: i32::from(Inset::POPUP.percent),
            popup_place: Inset::POPUP.anchor,
            pip_size: i32::from(Inset::PICTURE.percent),
            pip_place: Inset::PICTURE.anchor,
            large_size: i32::from(Inset::BESIDE.percent),
            large_place: Inset::BESIDE.anchor,
            custom: CustomLayout::default(),
            screen_gap: 0,
            second_opacity: 100,
            second_shows: SecondShows::Other,
            tv_touch: TvTouch::Device,
            top_width: TOP_WIDTH,
            stretch: false,
            second_stretch: false,
            integer_scale: false,
            stereo: StereoMode::Off,
            slider_3d: 0.5,
            stereo_swap: false,
        }
    }
}

impl ScreenSettings {
    pub fn parse(json: &str) -> Result<Self, serde_json::Error> {
        let mut settings: Self = serde_json::from_str(json)?;
        settings.popup_size = settings.popup_size.clamp(50, 100);
        settings.pip_size = settings.pip_size.clamp(25, 60);
        settings.large_size = settings.large_size.clamp(25, 100);
        settings.screen_gap = settings.screen_gap.clamp(0, 480);
        settings.second_opacity = settings.second_opacity.clamp(0, 100);
        settings.top_width = settings.top_width.clamp(320.0, 800.0);
        settings.slider_3d = settings.slider_3d.clamp(0.0, 1.0);
        Ok(settings)
    }

    fn layout_for(&self, (width, height): (u32, u32)) -> Layout {
        if height > width { self.portrait_layout } else { self.layout }
    }

    fn stereo(&self) -> Stereo {
        Stereo { mode: self.stereo, swap: self.stereo_swap }
    }

    /// What the console's 3D slider reads.
    fn depth(&self) -> f32 {
        if self.stereo == StereoMode::Off { 0.0 } else { self.slider_3d }
    }
}

/// What a finger on a display touches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Touch {
    Nothing,
    /// A pixel of the 320x240 bottom screen.
    Pixel(u16, u16),
    /// In the one-screen layout, the top screen: the bottom one opens over it, or goes away again.
    Popup,
}

/// The settings with what else decides the places: the swap, and whether a second display is attached.
#[derive(Debug, Clone, Default)]
pub struct Screens {
    pub settings: ScreenSettings,
    pub swap: bool,
    pub second: bool,
    /// the display that is a TV: the main one, which gets the top screen
    pub tv: Option<usize>,
    /// the colour around the screens, 0xRRGGBB
    pub border: u32,
    /// the game draws its 3D for a 16:9 top screen (an enhancement)
    pub widescreen: bool,
    /// what a game that `one_screen` follows shows now in the one-screen layout
    pub followed: Option<ScreenLayout>,
    /// the battle buttons over the top screen, for touch
    pub panels: Vec<Panel>,
}

impl Screens {
    fn arrangement(&self, window: (u32, u32)) -> ScreenLayout {
        let s = &self.settings;
        let inset = |percent: i32, anchor| Inset { percent: percent as u8, anchor };
        match s.layout_for(window) {
            Layout::Stacked => ScreenLayout::Stacked,
            Layout::SideBySide => ScreenLayout::SideBySide,
            Layout::TopOnly => ScreenLayout::TopOnly,
            Layout::BottomOnly => ScreenLayout::BottomOnly,
            Layout::LargeTop => ScreenLayout::LargeTop { inset: inset(s.large_size, s.large_place) },
            Layout::LargeBoth => ScreenLayout::LargeBoth,
            Layout::Custom => {
                let [top, bottom] = if window.1 > window.0 { s.custom.upright } else { s.custom.sideways };
                ScreenLayout::Custom { top, bottom }
            }
            Layout::OneScreen => match self.followed {
                Some(ScreenLayout::SideBySide) => ScreenLayout::SideBySide,
                followed => ScreenLayout::OneScreen {
                    bottom: followed.map_or(self.swap, |layout| layout.floats_bottom()),
                    inset: inset(s.popup_size, s.popup_place),
                },
            },
            Layout::PictureInPicture => ScreenLayout::PictureInPicture { inset: inset(s.pip_size, s.pip_place) },
        }
    }

    /// The player's shape of the top screen, or the one the game draws for.
    pub(crate) fn top_width(&self) -> f32 {
        if self.widescreen && self.settings.top_width == TOP_WIDTH { WIDE_TOP } else { self.settings.top_width }
    }

    /// Whether the screens trade places in a window of their own; one screen opens its popup instead.
    fn trades(&self, window: (u32, u32)) -> bool {
        self.swap && self.settings.layout_for(window) != Layout::OneScreen
    }

    /// How a display of this size shows the screens.
    fn view(&self, second_display: bool, window: (u32, u32)) -> View {
        let s = &self.settings;
        let whole = View {
            arrangement: self.arrangement(window),
            top_width: self.top_width(),
            integer: s.integer_scale,
            stereo: s.stereo(),
            stretch: s.stretch,
            swap: self.trades(window),
            gap: s.screen_gap as f32,
            dock_top: !second_display,
            opacity: s.second_opacity as f32 / 100.0,
            ..View::default()
        };
        if !self.second {
            return whole;
        }
        // the 3D goes with the top screen, to the display that shows it
        let one = |bottom: bool| {
            let (arrangement, stereo) = if bottom { (ScreenLayout::BottomOnly, Stereo::default()) } else { (ScreenLayout::TopOnly, s.stereo()) };
            View { arrangement, stereo, swap: false, ..whole }
        };
        let both_on_tv = self.tv.is_some() && s.tv_touch == TvTouch::Tv;
        let shows = if both_on_tv { SecondShows::Bottom } else { s.second_shows };
        if usize::from(second_display) == self.tv.unwrap_or(0) {
            return match shows {
                SecondShows::Other | SecondShows::Both => one(self.swap),
                SecondShows::Top | SecondShows::Bottom => whole,
            };
        }
        let view = match shows {
            SecondShows::Other => one(!self.swap),
            SecondShows::Top => one(false),
            SecondShows::Bottom => one(true),
            SecondShows::Both => whole,
        };
        View { stretch: s.second_stretch, ..view }
    }

    /// Where a display draws which screen, as `VulkanPresenter::draw_places` places them. `right` says the
    /// game drew a picture for the right eye.
    pub fn places(&self, second_display: bool, window: (u32, u32), right: bool) -> Vec<(Viewport, Shown)> {
        if second_display && !self.second {
            return Vec::new();
        }
        self.view(second_display, window).places(window, right)
    }

    /// Whether this window has the one-screen layout.
    pub(crate) fn one_screen(&self, window: (u32, u32)) -> bool {
        !self.second && self.settings.layout_for(window) == Layout::OneScreen
    }

    /// Whether the touch screen is over the top one because the game asked for it, not the player.
    pub fn floated(&self) -> bool {
        !self.swap && self.followed.is_some_and(|layout| layout.floats_bottom())
    }

    /// What a finger at (x, y) of a display's window touches. One already down on the bottom screen
    /// (`dragging`) stays on it, at the edge nearest to where the finger went.
    pub fn touch(&self, second_display: bool, window: (u32, u32), (x, y): (f32, f32), dragging: bool) -> Touch {
        if !x.is_finite() || !y.is_finite() {
            return Touch::Nothing;
        }
        let away = |v: &Viewport| {
            let beside = |at: f32, from: f32, size: f32| (from - at).max(at - (from + size)).max(0.0);
            beside(x, v.x, v.width) + beside(y, v.y, v.height)
        };
        let places = self.places(second_display, window, true);
        let one_screen = !second_display && self.one_screen(window);
        let button = places
            .iter()
            .filter(|(_, shown)| one_screen && *shown != Shown::Bottom)
            .find_map(|(top, _)| panel_touch(*top, &self.panels, x, y));
        if let Some((x, y)) = button {
            return Touch::Pixel(x, y);
        }
        // a side by side 3D picture has the bottom screen twice
        let nearest = places
            .into_iter()
            .filter(|(v, shown)| *shown == Shown::Bottom && v.width > 0.0 && v.height > 0.0)
            .map(|(v, _)| v)
            .min_by(|a, b| away(a).total_cmp(&away(b)));
        match nearest {
            Some(v) if dragging || away(&v) == 0.0 => Touch::Pixel(
                ((x - v.x) * 320.0 / v.width).clamp(0.0, 319.0) as u16,
                ((y - v.y) * 240.0 / v.height).clamp(0.0, 239.0) as u16,
            ),
            // a finger beside a battle button or the game's own screen was meant for neither
            _ if !dragging && one_screen && self.panels.is_empty() && self.followed != Some(ScreenLayout::SideBySide) => Touch::Popup,
            _ => Touch::Nothing,
        }
    }

    /// Whether some display shows the right eye's picture, which the game's draws for it can't be left out then.
    fn shows_right_eye(&self, windows: [(u32, u32); 2]) -> bool {
        [false, true]
            .into_iter()
            .flat_map(|display| self.places(display, windows[usize::from(display)], true))
            .any(|(_, shown)| matches!(shown, Shown::Right | Shown::Both))
    }

    pub(crate) fn configure(&self, presenter: &mut VulkanPresenter, filter: ScreenFilter, windows: [(u32, u32); 2]) {
        presenter.set_filter(filter);
        presenter.set_border(self.border);
        presenter.set_views([self.view(false, windows[0]), self.view(true, windows[1])]);
    }
}

impl NativeTitleSession {
    pub fn set_screens(&mut self, settings: ScreenSettings) {
        self.screens.settings = settings;
        self.apply_screens();
    }

    /// Which display is a TV, and the colour around the screens on all of them.
    pub fn set_displays(&mut self, tv: Option<usize>, border: u32) {
        (self.screens.tv, self.screens.border) = (tv, border);
        self.apply_screens();
    }

    /// See `Screens::floated`: puts away the touch screen the game brought.
    pub fn dismiss_touch_screen(&mut self) {
        self.one_screen.dismiss();
    }

    /// Places the screens again, after any of what decides it changed.
    pub(crate) fn apply_screens(&mut self) {
        self.forget_presented();
        let windows = crate::sizes(&self.windows);
        self.screens.swap = self.swap_screens;
        self.screens.widescreen = options::widescreen(&self.system.cheats);
        self.screens.second = self.presenter.as_ref().is_some_and(|p| p.has_second_display());
        if let Some(presenter) = self.presenter.as_mut() {
            self.screens.configure(presenter, self.filter, windows);
        }
        self.system.gpu.right_eye_shown = self.right_eye_always || self.screens.shows_right_eye(windows);
        let depth = self.screens.settings.depth();
        if self.system.config.slider_3d != depth {
            self.system.set_slider_3d(depth);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: (u32, u32) = (1920, 1080);

    fn screens(json: &str) -> Screens {
        Screens { settings: ScreenSettings::parse(json).unwrap(), ..Screens::default() }
    }

    fn shown(screens: &Screens, second: bool, window: (u32, u32)) -> Vec<Shown> {
        screens.places(second, window, true).into_iter().map(|(_, shown)| shown).collect()
    }

    #[test]
    fn settings_are_bounded_and_unknown_ones_refused() {
        let s = ScreenSettings::parse(r#"{"orientation":"auto","pip_size":999,"popup_size":-1,"top_width":5,"slider_3d":7,"pip_place":"top_left"}"#).unwrap();
        assert_eq!((s.pip_size, s.popup_size, s.top_width, s.slider_3d, s.pip_place), (60, 50, 320.0, 1.0, Anchor::TopLeft));
        assert_eq!(ScreenSettings::parse("{}").unwrap(), ScreenSettings::default());
        assert!(ScreenSettings::parse(r#"{"layout":"spiral"}"#).is_err());
        assert_eq!(ScreenSettings::default().depth(), 0.0);
    }

    #[test]
    fn a_widescreen_enhancement_widens_the_top_screen_unless_the_player_chose_a_shape() {
        let wide = |json| Screens { widescreen: true, ..screens(json) }.top_width();
        assert_eq!((wide("{}"), wide(r#"{"top_width":560}"#)), (WIDE_TOP, 560.0));
        assert_eq!(screens("{}").top_width(), TOP_WIDTH);
    }

    #[test]
    fn the_middle_of_every_drawn_bottom_screen_touches_its_middle() {
        for layout in ["stacked", "side_by_side", "top_only", "bottom_only", "large_top", "large_both", "one_screen", "picture_in_picture", "custom"] {
            for stereo in ["off", "anaglyph", "side_by_side", "half_side_by_side", "interlaced"] {
                for flags in 0..16u32 {
                    let on = |bit: u32| flags & bit != 0;
                    let mut s = screens(&format!(
                        r#"{{"layout":"{layout}","portrait_layout":"{layout}","stereo":"{stereo}","stretch":{},"integer_scale":{},"top_width":426.67}}"#,
                        on(1), on(2)
                    ));
                    s.swap = on(4);
                    s.second = on(8);
                    for (display, window) in [(false, WIDE), (false, (1080, 2400)), (true, (1240, 988))] {
                        for (v, shown) in s.places(display, window, true) {
                            let middle = (v.x + v.width * 160.5 / 320.0, v.y + v.height * 120.5 / 240.0);
                            if shown == Shown::Bottom {
                                assert_eq!(s.touch(display, window, middle, false), Touch::Pixel(160, 120), "{s:?} {window:?}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_window_taller_than_wide_has_its_own_layout_at_the_top() {
        let s = screens(r#"{"layout":"side_by_side"}"#);
        let sideways = s.places(false, WIDE, false);
        assert_eq!(sideways[0].0.y, sideways[1].0.y);
        let upright = s.places(false, (1080, 2400), false);
        assert_eq!(upright[0].0.y, 0.0);
        assert!(upright[1].0.y > 0.0);
    }

    #[test]
    fn two_displays_take_a_screen_each_and_the_3d_follows_the_top_one() {
        let mut s = screens(r#"{"layout":"stacked","stereo":"anaglyph","second_stretch":true}"#);
        s.second = true;
        assert_eq!((shown(&s, false, WIDE), shown(&s, true, WIDE)), (vec![Shown::Both], vec![Shown::Bottom]));
        let full = s.places(true, (1240, 988), false)[0].0;
        assert_eq!((full.width, full.height), (1240.0, 988.0));
        assert!(s.places(false, WIDE, false)[0].0.width < 1920.0);
        assert_eq!(s.touch(false, WIDE, (960.0, 540.0), false), Touch::Nothing);
        s.swap = true;
        assert_eq!((shown(&s, false, WIDE), shown(&s, true, WIDE)), (vec![Shown::Bottom], vec![Shown::Both]));
        assert!(s.shows_right_eye([WIDE; 2]));
        s.second = false;
        s.settings.layout = Layout::BottomOnly;
        s.swap = false;
        assert!(shown(&s, true, WIDE).is_empty());
        assert!(!s.shows_right_eye([WIDE; 2]));
    }

    #[test]
    fn one_screen_opens_and_closes_its_popup_and_a_drag_stays_on_it() {
        let mut s = screens(r#"{"layout":"one_screen","popup_place":"bottom_left"}"#);
        assert_eq!(s.touch(false, WIDE, (960.0, 540.0), false), Touch::Popup);
        assert_eq!(s.touch(false, WIDE, (960.0, 540.0), true), Touch::Nothing);
        s.swap = true;
        assert_eq!(shown(&s, false, WIDE), [Shown::Top, Shown::Bottom]);
        // 1800x1080 from x 60, the popup 1080x810 in its lower left
        assert_eq!(s.touch(false, WIDE, (60.0, 270.0), false), Touch::Pixel(0, 0));
        assert_eq!(s.touch(false, WIDE, (1800.0, 100.0), false), Touch::Popup);
        assert_eq!(s.touch(false, WIDE, (1800.0, 100.0), true), Touch::Pixel(319, 0));
        assert_eq!(s.touch(false, WIDE, (f32::NAN, 100.0), true), Touch::Nothing);
    }

    #[test]
    fn a_followed_game_moves_the_screens_and_its_buttons_touch_the_games_own() {
        let mut s = screens(r#"{"layout":"one_screen","popup_size":60,"popup_place":"top_left"}"#);
        // a menu floats it in where the player put it, though they did not open it
        s.followed = Some(ScreenLayout::one_screen(true));
        assert!(s.floated());
        let popup = ScreenLayout::OneScreen { bottom: true, inset: Inset { percent: 60, anchor: Anchor::TopLeft } };
        assert_eq!(s.arrangement(WIDE), popup);
        assert_eq!(s.touch(false, WIDE, (1800.0, 1000.0), false), Touch::Popup);
        // a screen of the game's own shows both, and a miss closes nothing
        s.followed = Some(ScreenLayout::SideBySide);
        assert_eq!((s.arrangement(WIDE), s.floated()), (ScreenLayout::SideBySide, false));
        assert_eq!(s.touch(false, WIDE, (10.0, 5.0), false), Touch::Nothing);
        // held upright the layout is another one, which no game changes
        assert_eq!(s.arrangement((1080, 2400)), ScreenLayout::Stacked);
        // the top screen is 1800 wide, 60 from the left
        s.followed = Some(ScreenLayout::one_screen(false));
        s.panels = vec![Panel { source: [160.0, 220.0, 0.5, 0.5], place: [0.5, 0.75, 0.25, 0.1] }];
        assert_eq!(s.touch(false, WIDE, (60.0 + 1800.0 * 0.6, 1080.0 * 0.8), false), Touch::Pixel(160, 220));
        assert_eq!(s.touch(false, WIDE, (60.0 + 1800.0 * 0.4, 1080.0 * 0.8), false), Touch::Nothing);
    }

    #[test]
    fn a_tv_gets_the_top_screen_and_the_device_the_touch_screen_wherever_each_is() {
        for tv in [0, 1] {
            let mut s = Screens { second: true, tv: Some(tv), ..screens(r#"{"layout":"stacked"}"#) };
            let both = |s: &Screens| (shown(s, tv == 1, WIDE), shown(s, tv == 0, WIDE));
            assert_eq!(both(&s), (vec![Shown::Top], vec![Shown::Bottom]));
            s.swap = true;
            assert_eq!(both(&s), (vec![Shown::Bottom], vec![Shown::Top]));
            s.swap = false;
            s.settings.tv_touch = TvTouch::Tv;
            assert_eq!(both(&s), (vec![Shown::Top, Shown::Bottom], vec![Shown::Bottom]));
        }
    }

    #[test]
    fn the_second_screen_shows_what_the_player_chose() {
        let of = |shows: &str| {
            let s = Screens { second: true, ..screens(&format!(r#"{{"layout":"side_by_side","second_shows":"{shows}"}}"#)) };
            (shown(&s, false, WIDE), shown(&s, true, WIDE))
        };
        let (top, bottom, whole) = (vec![Shown::Top], vec![Shown::Bottom], vec![Shown::Top, Shown::Bottom]);
        assert_eq!(of("other"), (top.clone(), bottom.clone()));
        assert_eq!(of("top"), (whole.clone(), top.clone()));
        assert_eq!(of("bottom"), (whole.clone(), bottom));
        assert_eq!(of("both"), (top, whole));
    }

    #[test]
    fn a_custom_layout_is_read_and_a_broken_one_starts_over() {
        let read = |text: &str| CustomLayout::from(text.to_owned());
        assert_eq!(read("0,0,5000,5000;5000,0,5000,5000|1,2,3000,4000;9999,9999,100,20000"), CustomLayout {
            sideways: [[0, 0, 5000, 5000], [5000, 0, 5000, 5000]],
            upright: [[1, 2, 3000, 4000], [9500, 0, 500, 10_000]],
        });
        for broken in ["", "1,2,3", "0,0,1,1;0,0,1,1", "a,b,c,d;0,0,1,1|0,0,1,1;0,0,1,1", "0,0,1,1;0,0,1,1|0,0,1,1;0,0,1,1|0,0,1,1;0,0,1,1"] {
            assert_eq!(read(broken), CustomLayout::default(), "{broken}");
        }
    }

    #[test]
    fn the_apps_number_holds_anti_aliasing_and_the_upscaler() {
        use zakuro_gpu::{Edges, Scaling};
        let of = |mode| (crate::screen_filter(mode).edges, crate::screen_filter(mode).scaling);
        assert_eq!([0, 1, 2, 3, 4].map(of), [
            (Edges::AsDrawn, Scaling::Smooth), (Edges::Fxaa, Scaling::Smooth), (Edges::FxaaHigh, Scaling::Smooth),
            (Edges::AsDrawn, Scaling::Sharp), (Edges::AsDrawn, Scaling::Pixels),
        ]);
        assert_eq!([11, 22].map(of), [(Edges::Fxaa, Scaling::Sharp), (Edges::FxaaHigh, Scaling::Pixels)]);
        assert_eq!([6, 17].map(of), [(Edges::AsDrawn, Scaling::Smooth), (Edges::AsDrawn, Scaling::Sharp)]);
        assert_eq!([0, 2, 4, 6, 7, 11, 16, 27].map(crate::model_samples), [1, 1, 1, 2, 4, 1, 2, 4]);
    }
}
