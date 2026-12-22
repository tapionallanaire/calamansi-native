//! The one-screen layout (`screens::Layout::OneScreen`) in the Gen 6 and Gen 7 Pokémon games, where it follows
//! the game (`pokemon_screen`): the touch screen floats in on a menu and stands beside the top screen on a screen
//! of the game's own (Bag, Party), and a Gen 6 battle's buttons go over the top screen.

use crate::screens::Screens;
use pokemon_screen::one_screen::{game, BattleButtons, Director};
pub use pokemon_screen::ATTRIBUTION;
use zakuro_core::System;
use zakuro_gpu::{Overlay, Panel, ScreenLayout, Shown, Viewport};

#[derive(Default)]
pub(crate) struct OneScreen {
    director: Director,
    buttons: BattleButtons,
}

impl OneScreen {
    /// The arrangement the game asks for now and the buttons over the top screen, none for a game nobody follows or
    /// while another layout or a second display is up.
    pub(crate) fn follow(&mut self, system: &mut System, screens: &Screens, window: (u32, u32)) -> (Option<ScreenLayout>, Vec<Panel>) {
        let title = system.title.as_ref().filter(|_| screens.one_screen(window));
        let followed = title.and_then(|title| Some((title, game(title.program_id(), title.update().map(|update| update.title.exheader.remaster_version))?)));
        let Some((title, game)) = followed else {
            self.director = Director::default();
            self.buttons.show(false);
            return (None, Vec::new());
        };
        let memory = &mut system.memory;
        // a word not mapped yet (the module list before the game makes it) reads as none
        let reading = game.reading(|at| memory.peek32_mapped(at).unwrap_or(0));
        // a picture for each eye side by side would need every button twice
        let flat = tops(screens, window).count() == 1;
        let drawn = flat && self.buttons.prepare(game, &reading, |at| memory.peek32_mapped(at).unwrap_or(0), |path| title.romfs_file(path));
        let shows = self.director.shows(if drawn { reading } else { reading.without_pieces() }, screens.swap);
        self.buttons.show(shows.page.is_some());
        (Some(shows.layout), self.buttons.panels(screens.top_width()))
    }

    /// The buttons' drawing in window pixels, and whether it differs from the last one. `touch` is the touch
    /// screen's pixel being touched.
    pub(crate) fn overlay(&mut self, screens: &Screens, window: (u32, u32), touch: Option<(u16, u16)>) -> (Overlay, bool) {
        let mut overlay = Overlay::default();
        // without a place the buttons are hidden and only give their texture back
        let top = tops(screens, window).next().unwrap_or(Viewport { x: 0.0, y: 0.0, width: 0.0, height: 0.0 });
        let changed = self.buttons.overlay(top, screens.top_width(), touch, &mut overlay);
        (overlay, changed)
    }

    /// The player sends away the touch screen the game brought; it stays away until the game asks again.
    pub(crate) fn dismiss(&mut self) {
        self.director.dismiss();
    }
}

/// Where the top screen's pictures go in the window.
fn tops(screens: &Screens, window: (u32, u32)) -> impl Iterator<Item = Viewport> {
    screens.places(false, window, true).into_iter().filter(|(_, shown)| *shown != Shown::Bottom).map(|(at, _)| at)
}
