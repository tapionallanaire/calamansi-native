//! The one-screen layout, for a device with one display: the top screen fills the window and the
//! touch screen comes over it when the player opens it. In the Gen 6 and Gen 7 Pokémon games it
//! follows the game (`pokemon_screen`): it floats in on a menu, stands beside the top screen on
//! a screen of the game's own (Bag, Party), and a Gen 6 battle's buttons go over the top screen.

use parking_lot::Mutex;
use pokemon_screen::one_screen::{game, BattleButtons, Director};
pub use pokemon_screen::ATTRIBUTION;
use zakuro_core::System;
use zakuro_gpu::backend::vulkan::VulkanPresenter;
use zakuro_gpu::backend::{panel_touch, place_configured, Presenter, TOP_WIDTH};
use zakuro_gpu::{Anchor, Inset, Overlay, Panel, ScreenLayout, ScreenOrientation, Shown, Stereo, Viewport};

/// What the window shows, for the touches: they come on the UI thread, which must not wait for
/// the session's lock (a frame holds it). None while the one-screen layout is not up.
static WINDOW: Mutex<Option<Window>> = Mutex::new(None);

struct Window {
    layout: ScreenLayout,
    panels: Vec<Panel>,
    /// a finger went down beside the floated touch screen since the last frame.
    sent_away: bool,
}

fn places(layout: ScreenLayout, size: (u32, u32)) -> Vec<(Viewport, Shown)> {
    place_configured(size.0, size.1, layout, ScreenOrientation::North, TOP_WIDTH, false, Stereo::default(), false, false, false)
}

impl Window {
    /// The touch screen's pixel under a point of a view of this size: a battle button's over the
    /// top screen first, then the touch screen's where it shows. A finger that goes down (`began`)
    /// beside the floated touch screen sends it away.
    fn touch(&mut self, x: f32, y: f32, size: (u32, u32), began: bool) -> Option<(u16, u16)> {
        let places = places(self.layout, size);
        let button = places.iter().find(|(_, shown)| *shown == Shown::Top).and_then(|(top, _)| panel_touch(*top, &self.panels, x, y));
        let touch = button.or_else(|| {
            let (at, _) = places.iter().find(|(_, shown)| *shown == Shown::Bottom)?;
            let (u, v) = ((x - at.x) / at.width, (y - at.y) / at.height);
            ((0.0..1.0).contains(&u) && (0.0..1.0).contains(&v)).then(|| ((u * 320.0) as u16, (v * 240.0) as u16))
        });
        self.sent_away |= began && touch.is_none() && self.layout.floats_bottom();
        touch
    }
}

/// See [`Window::touch`]; none while the one-screen layout is not up.
pub fn window_touch(x: f32, y: f32, size: (u32, u32), began: bool) -> Option<(u16, u16)> {
    WINDOW.lock().as_mut()?.touch(x, y, size, began)
}

/// The popup's size and place as the player set them: a percentage of the top screen's height
/// and an index into the places (bottom, bottom left, bottom right, top left, top right).
fn inset(percent: u32, place: u32) -> Inset {
    let anchor = match place {
        1 => Anchor::BottomLeft,
        2 => Anchor::BottomRight,
        3 => Anchor::TopLeft,
        4 => Anchor::TopRight,
        _ => Anchor::Bottom,
    };
    Inset { percent: percent.clamp(50, 100) as u8, anchor }
}

pub struct OneScreen {
    enabled: bool,
    inset: Inset,
    /// the player has the touch screen open by hand.
    opened: bool,
    director: Director,
    buttons: BattleButtons,
    /// the last frame showed this layout.
    up: bool,
}

impl Default for OneScreen {
    fn default() -> Self {
        OneScreen { enabled: false, inset: Inset::POPUP, opened: false, director: Director::default(), buttons: BattleButtons::default(), up: false }
    }
}

impl OneScreen {
    pub fn set(&mut self, enabled: bool, percent: u32, place: u32) {
        self.inset = inset(percent, place);
        if self.enabled != enabled {
            self.enabled = enabled;
            self.opened = false;
            self.director = Director::default();
        }
    }

    /// The player's show or hide button: closes a touch screen they opened or the game floated
    /// in, and opens it otherwise.
    pub fn toggle(&mut self) {
        if !self.enabled {
            return;
        }
        self.opened = !self.opened && !self.director.dismiss();
    }

    /// A touch beside the floated touch screen: one the game brought stays away until it asks
    /// again, one the player opened closes.
    fn send_away(&mut self) {
        if !self.director.dismiss() {
            self.opened = false;
        }
    }

    /// The popup where the player put it.
    fn placed(&self, layout: ScreenLayout) -> ScreenLayout {
        match layout {
            ScreenLayout::OneScreen { bottom, .. } => ScreenLayout::OneScreen { bottom, inset: self.inset },
            other => other,
        }
    }

    /// Chooses the next present's layout from what the game shows and gives what is drawn over
    /// the screens. `usual` is the layout while this one is off or a second display is attached;
    /// `touch` the touch screen's pixel being touched.
    pub fn frame(&mut self, system: &mut System, presenter: &mut VulkanPresenter, touch: Option<(u16, u16)>, usual: ScreenLayout) -> Overlay {
        let mut overlay = Overlay::default();
        if !self.enabled || presenter.has_second_display() {
            if std::mem::take(&mut self.up) {
                presenter.set_layout(usual);
                *WINDOW.lock() = None;
                self.buttons.show(false);
                // hidden, it only gives its texture back
                self.buttons.overlay(Viewport { x: 0.0, y: 0.0, width: 0.0, height: 0.0 }, TOP_WIDTH, None, &mut overlay);
            }
            return overlay;
        }
        self.up = true;
        if WINDOW.lock().as_mut().is_some_and(|window| std::mem::take(&mut window.sent_away)) {
            self.send_away();
        }

        let title = system.title.as_ref();
        let followed = title.and_then(|title| Some((title, game(title.program_id(), title.update().map(|update| update.title.exheader.remaster_version))?)));
        let (layout, buttons) = match followed {
            Some((title, game)) => {
                let memory = &mut system.memory;
                // a word not mapped yet (the module list before the game makes it) reads as none
                let reading = game.reading(|at| memory.peek32_mapped(at).unwrap_or(0));
                let drawn = self.buttons.prepare(game, &reading, |at| memory.peek32_mapped(at).unwrap_or(0), |path| title.romfs_file(path));
                let shows = self.director.shows(if drawn { reading } else { reading.without_pieces() }, self.opened);
                (shows.layout, shows.page.is_some())
            }
            None => (ScreenLayout::one_screen(self.opened), false),
        };
        let layout = self.placed(layout);
        presenter.set_layout(layout);
        self.buttons.show(buttons);
        if let Some((top, _)) = places(layout, presenter.window_size()).into_iter().find(|(_, shown)| *shown == Shown::Top) {
            self.buttons.overlay(top, TOP_WIDTH, touch, &mut overlay);
        }
        let mut window = WINDOW.lock();
        // a finger that went down meanwhile still counts
        let sent_away = window.as_ref().is_some_and(|window| window.sent_away);
        *window = Some(Window { layout, panels: self.buttons.panels(TOP_WIDTH), sent_away });
        overlay
    }
}

impl Drop for OneScreen {
    fn drop(&mut self) {
        *WINDOW.lock() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (u32, u32) = (1920, 1080);

    fn window(layout: ScreenLayout, panels: Vec<Panel>) -> Window {
        Window { layout, panels, sent_away: false }
    }

    #[test]
    fn a_touch_lands_on_the_touch_screen_where_it_shows() {
        // the popup: 810 high, 1080 wide, in the middle of the lower edge
        let mut popup = window(ScreenLayout::one_screen(true), Vec::new());
        assert_eq!(popup.touch(960.0, 270.0 + 405.0, SIZE, true), Some((160, 120)));
        assert_eq!(popup.touch(421.0, 271.0, SIZE, false), Some((0, 0)));
        assert!(!popup.sent_away);
        // moving off it only lifts the finger, going down beside it sends it away
        assert_eq!(popup.touch(100.0, 100.0, SIZE, false), None);
        assert!(!popup.sent_away);
        assert_eq!(popup.touch(100.0, 100.0, SIZE, true), None);
        assert!(popup.sent_away);
        // hidden there is nothing to touch or to send away
        let mut hidden = window(ScreenLayout::one_screen(false), Vec::new());
        assert_eq!((hidden.touch(960.0, 675.0, SIZE, true), hidden.sent_away), (None, false));
        // beside the top screen a miss sends nothing away
        let mut beside = window(ScreenLayout::SideBySide, Vec::new());
        assert_eq!((beside.touch(10.0, 540.0, SIZE, true), beside.sent_away), (None, false));
        assert!(beside.touch(1800.0, 540.0, SIZE, true).is_some());
    }

    #[test]
    fn a_battle_button_touches_the_games_button() {
        let button = Panel { source: [160.0, 220.0, 0.5, 0.5], place: [0.5, 0.75, 0.25, 0.1] };
        let mut battle = window(ScreenLayout::one_screen(false), vec![button]);
        // the top screen is 1800 wide, 60 from the left
        assert_eq!(battle.touch(60.0 + 1800.0 * 0.6, 1080.0 * 0.8, SIZE, true), Some((160, 220)));
        assert_eq!(battle.touch(60.0 + 1800.0 * 0.4, 1080.0 * 0.8, SIZE, true), None);
    }

    #[test]
    fn the_button_and_a_touch_beside_close_what_is_open() {
        use pokemon_screen::one_screen::Reading;
        use pokemon_screen::scene::Scene;
        let bottom = |one: &mut OneScreen, scene| one.director.shows(Reading { scene: Some(scene), ..Reading::default() }, one.opened).layout.floats_bottom();
        let mut one = OneScreen::default();
        one.toggle();
        assert!(!one.opened, "off, the button does nothing");
        one.set(true, 75, 0);
        // by hand on the field
        assert!(!bottom(&mut one, Scene::Field));
        one.toggle();
        assert!(bottom(&mut one, Scene::Field));
        one.send_away();
        assert!(!bottom(&mut one, Scene::Field));
        // a menu floats it in; the button sends it away, and brings it back
        // (a scene is followed once it has been read a few times)
        assert_eq!((0..60).map(|_| bottom(&mut one, Scene::Menu)).last(), Some(true));
        one.toggle();
        assert!(!one.opened && !bottom(&mut one, Scene::Menu));
        one.toggle();
        assert!(bottom(&mut one, Scene::Menu));
    }

    #[test]
    fn the_popups_size_and_place_are_held_to_what_the_layout_takes() {
        assert_eq!(inset(75, 0), Inset::POPUP);
        assert_eq!((inset(0, 9).percent, inset(500, 4)), (50, Inset { percent: 100, anchor: Anchor::TopRight }));
        let mut one = OneScreen::default();
        one.set(true, 60, 3);
        let placed = ScreenLayout::OneScreen { bottom: true, inset: Inset { percent: 60, anchor: Anchor::TopLeft } };
        assert_eq!(one.placed(ScreenLayout::one_screen(true)), placed);
        assert_eq!(one.placed(ScreenLayout::SideBySide), ScreenLayout::SideBySide);
    }
}
