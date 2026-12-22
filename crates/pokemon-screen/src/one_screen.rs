//! The one-screen layout for the Gen 6 and Gen 7 games: the top screen fills the window and the
//! touch screen comes in when the game uses it, the way PokeDaisy's ONE SCREEN does (crate::scene tells the
//! scene; Director decides). On a menu the touch screen floats over the dimmed top one, on a
//! screen of the game's own (Bag, Party...) both show side by side, and in a battle the command
//! menu's and the move list's buttons are drawn over the top screen, at its lower right. Those
//! are pictures of ours in the game's colours and shapes (crate::battle_buttons), whole on every
//! side, with the moves' names, types and PP read from the game (its memory and its own text,
//! crate::gen6_text). Touching one touches the game's button on the bottom screen. Gen 7 games get
//! no buttons of ours: a battle floats their touch screen in while its page uses it
//! (crate::scene::Gen7).
//!
//! What a Gen 6 game's memory tells, the same way in every one here, each with its own addresses (USA
//! builds: X and Y rev0 and 1.5, Omega Ruby and Alpha Sapphire rev3 and 1.4, X and Y Legacy 1.1.0,
//! which run X's and Y's 1.5 code; found by diffing memory between frames with and without each
//! page, and run in every one of them by 3comp):
//!
//! - battle: a static word points at a holder whose +0x124 is the current UI object, in battle
//!   the battle's (its vtable is in the battle module). Its +0x190 is the command menu's object,
//!   whose +0x88 is the page it shows: the command page or the move list by its vtable, or none
//!   once a choice is made and while a turn plays. A page is there 2-3 frames before its buttons
//!   are drawn. The menu object also points at the bag's and the party's screens while they are
//!   up. The menu object's
//!   +0x7C is the command panel, whose +0xDC is the player's Pokemon in battle: its species at
//!   +0xC and its four moves from +0x116, 14 bytes each (the move, its PP, its PP at most). In
//!   a battle of several that is the Pokemon choosing; the command panel's byte +0xD7 says it has
//!   a way back to the one before, and the page is another kind while a target is chosen and on a
//!   triple's or a rotation's move list (Alpha Sapphire's double battle, X's double, triple and
//!   rotation battles at the Battle Maison).
//! - field: another static word points at an object whose +0x48 is the field's, which keeps its
//!   menu object (vtable in the field module). While the X menu's buttons are up the menu object
//!   has a work pointer; a flag byte beside it is 1 while the touch screen holds the X menu or
//!   another of the field's own menus (X and Y: the PSS's menu, its Internet question), which no
//!   module tells. Either one makes the scene a menu.

use crate::battle_buttons::{self, Buttons, Fonts, Leave, Mega, Which};
use crate::gen6_text::{self, MoveText};
use crate::scene::{self, Modules, Scene, Steady, GEN6};
use std::ops::Range;
use zakuro_gpu::{Overlay, OverlayMesh, OverlayTexture, OverlayVertex, Panel, ScreenLayout, Viewport};

/// where the holder keeps the current UI object, the battle UI object its command menu object,
/// and that object its page: the same in every Gen 6 game here.
const HOLDER_UI: u32 = 0x124;
const BATTLE_UI_MENU: u32 = 0x190;
const MENU_PAGE: u32 = 0x88;
/// where the command menu object keeps its command panel, the panel the player's Pokemon in
/// battle, and that its species and its moves (the move, a byte of PP, a byte of PP at most, and
/// more the buttons don't show).
const MENU_COMMAND_PANEL: u32 = 0x7C;
/// the command panel's byte that is 1 while its page has a way back to the Pokemon before where
/// RUN is (a battle of several asks each in turn; run in X's and Alpha Sapphire's doubles, X's
/// triple, and after going back).
const COMMAND_PANEL_BACK: u32 = 0xD7;
/// the menu object's byte of the battle's kind: 0 single, 1 double, 2 triple, 3 rotation.
const MENU_KIND: u32 = 0x78;
/// the menu object's two bytes that are both 1 in a trainer's battle and 0 in a wild one (Alpha
/// Sapphire's rival and Twins; wild in X and Alpha Sapphire). X's Battle Maison has 2 there, where
/// RUN forfeits, so it keeps RUN. an ordinary trainer's battle in X was not run.
const MENU_TRAINER: [u32; 2] = [0x79, 0xA2];
const MENU_MOVE_PANEL: u32 = 0x80;
/// where each panel keeps its cursor object, and in that the byte that counts the button it is on.
const COMMAND_PANEL_CURSOR: u32 = 0x11C;
const MOVE_PANEL_CURSOR: u32 = 0x100;
const CURSOR_INDEX: u32 = 0x14;
/// the move list's cursor on Mega Evolution and on the back button (0..=3 are the moves).
const CURSOR_ON_MEGA: u8 = 4;
const CURSOR_ON_BACK: u8 = 5;
/// the move panel's bytes that are 1 while the choosing Pokemon holds its Mega Stone, once its
/// side has used its Mega Evolution this battle (the game greys the button then), and while the
/// button is switched on (run in X and Alpha Sapphire, with and without a stone, before and
/// after Mega Evolving, and with a second stone holder).
const MOVE_PANEL_MEGA_STONE: u32 = 0xD6;
const MOVE_PANEL_MEGA_USED: u32 = 0xD7;
const MOVE_PANEL_MEGA_ON: u32 = 0xE5;
const PANEL_BATTLER: u32 = 0xDC;
const BATTLER_SPECIES: u32 = 0x0C;
const BATTLER_MOVES: u32 = 0x116;
const BATTLER_MOVE_BYTES: u32 = 14;
/// Gen 6's last species (Volcanion) and the most PP a move can have (40, raised by three PP Ups).
const SPECIES_MOST: u32 = 721;
const PP_MOST: u8 = 64;

/// where a game keeps what tells its battle's touch screen: the static word that points at the
/// holder, the battle UI object's vtable, the command and move pages' vtables (all three in the
/// battle module), and where the command menu object points at the screens that take the whole
/// touch screen while they are up (the bag, the party).
struct Battle {
    holder: u32,
    ui_vtable: u32,
    command_page_vtable: u32,
    move_page_vtable: u32,
    screens: &'static [u32],
}

/// where the object the field's static word points at keeps the field object.
const FIELD_OBJECT: u32 = 0x48;

/// where a game keeps what tells its field's menus: the static word, where the field object keeps
/// its menu object, that object's vtable (in the field module), and in it the work pointer the X
/// menu's buttons have and the flag byte that is 1 while a menu of the field's has the touch screen.
struct FieldMenu {
    field: u32,
    field_menu: u32,
    menu_vtable: u32,
    menu_work: u32,
    menu_flag: u32,
}

/// a game the one-screen layout follows: its static module (crate::scene), and how the rest of
/// what it shows is read.
pub struct Game {
    modules: u32,
    kind: Kind,
}

enum Kind {
    Gen6(Gen6),
    /// what the scene's reading tells (crate::scene::Gen7): Gen 7 gets no buttons of ours.
    Gen7(scene::Gen7),
}

/// where a Gen 6 game's memory tells its battle and its field's menus, and where its files keep
/// the moves' text.
struct Gen6 {
    battle: Battle,
    field_menu: FieldMenu,
    rom: &'static gen6_text::Rom,
}

/// where Omega Ruby's and Alpha Sapphire's command menu object points at the battle's bag and
/// party while they are up.
const ORAS_BATTLE_SCREENS: [u32; 2] = [0x1F0, 0xF4];

/// Omega Ruby and Alpha Sapphire: one set of addresses (their code differs past these).
const ORAS: Game = Game {
    modules: 0x0130_7000,
    kind: Kind::Gen6(Gen6 {
        battle: Battle {
            holder: 0x0062_F810,
            ui_vtable: 0x007D_87BC,
            command_page_vtable: 0x007D_8AEC,
            move_page_vtable: 0x007D_8BEC,
            screens: &ORAS_BATTLE_SCREENS,
        },
        field_menu: FieldMenu { field: 0x0062_F7C4, field_menu: 0x174, menu_vtable: 0x007F_E07C, menu_work: 0x78, menu_flag: 0x9C },
        rom: &gen6_text::ORAS,
    }),
};

/// where X's and Y's command menu object points at the battle's bag and party while they are up.
const XY_BATTLE_SCREENS: [u32; 2] = [0x1EC, 0xF4];

/// X and Y: one executable layout for both.
const XY: Game = Game {
    modules: 0x012B_6000,
    kind: Kind::Gen6(Gen6 {
        battle: Battle {
            holder: 0x005E_9EDC,
            ui_vtable: 0x0077_FF9C,
            command_page_vtable: 0x0078_0260,
            move_page_vtable: 0x0078_0360,
            screens: &XY_BATTLE_SCREENS,
        },
        field_menu: FieldMenu { field: 0x005E_9E90, field_menu: 0x16C, menu_vtable: 0x007A_DF04, menu_work: 0x6C, menu_flag: 0x90 },
        rom: &gen6_text::XY,
    }),
};

/// Omega Ruby and Alpha Sapphire 1.4: the update moved the module list, the battle module's and
/// the field module's vtables, and the save.
const ORAS_UPDATED: Game = Game {
    modules: 0x0130_B000,
    kind: Kind::Gen6(Gen6 {
        battle: Battle {
            holder: 0x0062_F810,
            ui_vtable: 0x007D_87E0,
            command_page_vtable: 0x007D_8B10,
            move_page_vtable: 0x007D_8C10,
            screens: &ORAS_BATTLE_SCREENS,
        },
        field_menu: FieldMenu { field: 0x0062_F7C4, field_menu: 0x174, menu_vtable: 0x007F_E094, menu_work: 0x78, menu_flag: 0x9C },
        rom: &gen6_text::ORAS_UPDATED,
    }),
};

/// X and Y 1.5, and X Legacy and Y Legacy, whose addresses and save are the same (built on 1.5).
const XY_UPDATED: Game = Game {
    modules: 0x012B_A000,
    kind: Kind::Gen6(Gen6 {
        battle: Battle {
            holder: 0x005E_DA54,
            ui_vtable: 0x0078_3FC0,
            command_page_vtable: 0x0078_4284,
            move_page_vtable: 0x0078_4384,
            screens: &XY_BATTLE_SCREENS,
        },
        field_menu: FieldMenu { field: 0x005E_DA08, field_menu: 0x16C, menu_vtable: 0x007B_1F10, menu_work: 0x6C, menu_flag: 0x90 },
        rom: &gen6_text::XY_UPDATED,
    }),
};

/// Ultra Sun and Ultra Moon: one layout for both (each read on a run).
const ULTRA: Game = Game {
    modules: 0x008B_2000,
    kind: Kind::Gen7(scene::Gen7 {
        heap: 0x0069_0514,
        heap_vtable: 0x0064_90E8,
        field: scene::Gen7Field { vtable: 0xD_6148, mode_vtable_at: 0x130, mode_vtable: 0xD_635C, mode_at: 0x134 },
        battle: Some(scene::Gen7Battle { controller: 0x10_9520, main: 0x10_9E7C }),
        party: Some([0x0064_604C, 0x0064_609C]),
    }),
};

/// Ultra Sun 1.2, read on a run (Ultra Moon 1.2 is linked apart and has not been).
const ULTRA_SUN_UPDATE: Game = Game {
    modules: 0x008B_4000,
    kind: Kind::Gen7(scene::Gen7 {
        heap: 0x0069_254C,
        heap_vtable: 0x0064_B130,
        field: scene::Gen7Field { vtable: 0xD_7148, mode_vtable_at: 0x130, mode_vtable: 0xD_735C, mode_at: 0x134 },
        battle: Some(scene::Gen7Battle { controller: 0x10_A528, main: 0x10_AE84 }),
        party: Some([0x0064_8078, 0x0064_80C8]),
    }),
};

/// Sun, whose run reached its field, X menu, Options and save question but no battle and no
/// party: its battles show both screens and its party keeps the X menu's float.
const SUN: Game = Game {
    modules: 0x0086_9000,
    kind: Kind::Gen7(scene::Gen7 {
        heap: 0x0065_F044,
        heap_vtable: 0x0061_A34C,
        field: scene::Gen7Field { vtable: 0xD_1C4C, mode_vtable_at: 0x12C, mode_vtable: 0xD_1E48, mode_at: 0x130 },
        battle: None,
        party: None,
    }),
};

/// the game with this program ID running its cartridge code, or the code of its update whose
/// remaster version update is, if the layout follows it. An update relinks the code and its
/// modules, so a table is for one build: none for a build without its own (the layout then
/// leaves the touch screen to the player). A hack that keeps its game's title and code
/// addresses (Rising Ruby, Sinking Sapphire) is that game. A build is here once it has been read
/// on a run: Moon and the Sun, Moon and Ultra Moon updates are not yet.
pub fn game(program_id: u64, update: Option<u16>) -> Option<&'static Game> {
    match (program_id, update) {
        (crate::OMEGA_RUBY | crate::ALPHA_SAPPHIRE, None) => Some(&ORAS),
        (crate::POKEMON_X | crate::POKEMON_Y, None) => Some(&XY),
        (crate::OMEGA_RUBY | crate::ALPHA_SAPPHIRE, Some(crate::ORAS_UPDATE)) => Some(&ORAS_UPDATED),
        (crate::POKEMON_X | crate::POKEMON_Y, Some(crate::XY_UPDATE)) | (crate::X_LEGACY | crate::Y_LEGACY, None) => Some(&XY_UPDATED),
        (crate::ULTRA_SUN | crate::ULTRA_MOON, None) => Some(&ULTRA),
        (crate::ULTRA_SUN, Some(crate::GEN7_UPDATE)) => Some(&ULTRA_SUN_UPDATE),
        (crate::SUN, None) => Some(&SUN),
        _ => None,
    }
}

/// a Gen 6 game's heap, where the holder, the UI objects and the pages are allocated.
const HEAP: Range<u32> = 0x0800_0000..0x0C00_0000;

/// the pages that get buttons over the top screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// FIGHT, BAG, POKéMON and what is between them (RUN, a way back, nothing), and the button
    /// the game's cursor is on.
    Command { leave: Leave, cursor: Option<Which>, several: bool },
    /// the Pokemon that is choosing and its moves, whether its Mega Evolution is switched on
    /// where the game has the button for it, and the cursor.
    /// several says the player has Pokemon side by side (a double, a triple or a rotation
    /// battle).
    Moves { species: u16, slots: [MoveSlot; 4], mega: Option<bool>, cursor: Option<Which>, several: bool },
}

/// one of a Pokemon's four moves in battle: the move's number (none: 0), its PP and its PP at
/// most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MoveSlot {
    pub id: u16,
    pub pp: u8,
    pub pp_most: u8,
}

/// a byte of the game's memory, read as part of its word.
pub(crate) fn peek8(peek32: &mut impl FnMut(u32) -> u32, at: u32) -> u8 {
    (peek32(at & !3) >> ((at & 3) * 8)) as u8
}

/// what a battle has on the touch screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BattleTouch {
    Page(Page),
    /// a screen that takes all of it: the bag, the party.
    Screen,
}

/// a pointer the game keeps at at, when it points into its heap.
pub(crate) fn follow(peek32: &mut impl FnMut(u32) -> u32, at: u32, heap: &Range<u32>) -> Option<u32> {
    Some(peek32(at)).filter(|word| heap.contains(word) && word % 4 == 0)
}

impl Battle {
    /// what is up now, none outside a battle, while a turn plays and on the battle's other
    /// screens. only words at the static address and on the heap are read.
    fn touch(&self, peek32: &mut impl FnMut(u32) -> u32) -> Option<BattleTouch> {
        let holder = follow(peek32, self.holder, &HEAP)?;
        let ui = follow(peek32, holder + HOLDER_UI, &HEAP)?;
        let menu = follow(peek32, ui + BATTLE_UI_MENU, &HEAP)?;
        if peek32(ui) != self.ui_vtable {
            return None;
        }
        // a double, a triple or a rotation battle has the player's Pokemon side by side
        let several = matches!(peek8(peek32, menu + MENU_KIND), 1..=3);
        if let Some(page) = follow(peek32, menu + MENU_PAGE, &HEAP) {
            return match peek32(page) {
                vtable if vtable == self.command_page_vtable => {
                    // a Pokemon after the first has a way back to the one before where RUN was
                    let back = follow(peek32, menu + MENU_COMMAND_PANEL, &HEAP).is_some_and(|panel| peek8(peek32, panel + COMMAND_PANEL_BACK) == 1);
                    let leave = if back {
                        Leave::Back
                    } else if MENU_TRAINER.iter().all(|&byte| peek8(peek32, menu + byte) == 1) {
                        Leave::Nothing
                    } else {
                        Leave::Run
                    };
                    let between = if leave == Leave::Back { Which::Back } else { Which::Run };
                    let cursor = cursor(peek32, menu + MENU_COMMAND_PANEL, COMMAND_PANEL_CURSOR).and_then(|index| [Which::Fight, Which::Bag, Which::Pokemon, between].get(index as usize).copied());
                    Some(BattleTouch::Page(Page::Command { leave, cursor, several }))
                }
                // moves that can't be read can't be drawn: the game's own list has the touch screen
                vtable if vtable == self.move_page_vtable => {
                    let cursor = cursor(peek32, menu + MENU_MOVE_PANEL, MOVE_PANEL_CURSOR).and_then(|index| match index {
                        0..=3 => Some(Which::Move(index as usize)),
                        CURSOR_ON_MEGA => Some(Which::Mega),
                        CURSOR_ON_BACK => Some(Which::Back),
                        _ => None,
                    });
                    let mega = follow(peek32, menu + MENU_MOVE_PANEL, &HEAP)
                        .filter(|&panel| peek8(peek32, panel + MOVE_PANEL_MEGA_STONE) == 1 && peek8(peek32, panel + MOVE_PANEL_MEGA_USED) == 0)
                        .map(|panel| peek8(peek32, panel + MOVE_PANEL_MEGA_ON) == 1);
                    Some(moves(peek32, menu).map_or(BattleTouch::Screen, |(species, slots)| BattleTouch::Page(Page::Moves { species, slots, mega, cursor, several })))
                }
                // another page of the menu's (a battle of several's choice of target): its own
                // buttons, on the touch screen
                _ => Some(BattleTouch::Screen),
            };
        }
        self.screens.iter().any(|&screen| follow(peek32, menu + screen, &HEAP).is_some()).then_some(BattleTouch::Screen)
    }
}

/// the button a panel's cursor is on, by its count; none where the panel or its cursor is not
/// there.
fn cursor(peek32: &mut impl FnMut(u32) -> u32, panel_at: u32, cursor_at: u32) -> Option<u8> {
    let panel = follow(peek32, panel_at, &HEAP)?;
    let cursor = follow(peek32, panel + cursor_at, &HEAP)?;
    Some(peek8(peek32, cursor + CURSOR_INDEX))
}

/// the choosing Pokemon's species and moves, none where they are not a Pokemon's: a known
/// species, a first move and PP no move has more of. the PP left is not held to the PP at most:
/// an edited Pokemon can have more, and the game shows it as it is.
fn moves(peek32: &mut impl FnMut(u32) -> u32, menu: u32) -> Option<(u16, [MoveSlot; 4])> {
    let panel = follow(peek32, menu + MENU_COMMAND_PANEL, &HEAP)?;
    let battler = follow(peek32, panel + PANEL_BATTLER, &HEAP)?;
    let species = peek32(battler + BATTLER_SPECIES) & 0xFFFF;
    let mut slot = |index: u32| {
        let at = battler + BATTLER_MOVES + index * BATTLER_MOVE_BYTES;
        MoveSlot { id: u16::from_le_bytes([peek8(peek32, at), peek8(peek32, at + 1)]), pp: peek8(peek32, at + 2), pp_most: peek8(peek32, at + 3) }
    };
    let moves = [slot(0), slot(1), slot(2), slot(3)];
    let believable = moves.iter().all(|slot| slot.pp <= PP_MOST && slot.pp_most <= PP_MOST);
    ((1..=SPECIES_MOST).contains(&species) && moves[0].id != 0 && believable).then_some((species as u16, moves))
}

impl FieldMenu {
    /// whether a menu of the field's own has the touch screen.
    fn up(&self, peek32: &mut impl FnMut(u32) -> u32) -> bool {
        let mut menu = || {
            let root = follow(peek32, self.field, &HEAP)?;
            let field = follow(peek32, root + FIELD_OBJECT, &HEAP)?;
            let menu = follow(peek32, field + self.field_menu, &HEAP)?;
            (peek32(menu) == self.menu_vtable).then_some(menu)
        };
        let Some(menu) = menu() else { return false };
        peek32(menu + self.menu_work) != 0 || peek32(menu + self.menu_flag) & 0xFF == 1
    }
}

impl Game {
    /// what the game shows now. peek32 reads a guest word; only words at the game's static
    /// addresses, on the heap and in its module list are read, so nothing unmapped is touched.
    pub fn reading(&self, mut peek32: impl FnMut(u32) -> u32) -> Reading {
        let gen6 = match &self.kind {
            Kind::Gen6(gen6) => gen6,
            Kind::Gen7(gen7) => {
                let (scene, touch) = gen7.read(&mut peek32, self.modules);
                return Reading { scene, page: None, touch };
            }
        };
        let battle = gen6.battle.touch(&mut peek32);
        let menu_up = battle.is_none() && gen6.field_menu.up(&mut peek32);
        let scene = Modules::read(&mut peek32, self.modules, &GEN6).scene(menu_up);
        match battle {
            Some(BattleTouch::Page(page)) => Reading { scene, page: Some(page), touch: false },
            Some(BattleTouch::Screen) => Reading { scene, page: None, touch: true },
            None => Reading { scene, page: None, touch: false },
        }
    }

}

/// what the game shows now, as far as the layout cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Reading {
    /// the scene its modules and its field's menus tell, none while they can't.
    pub scene: Option<Scene>,
    /// a page whose buttons go over the top screen.
    pub page: Option<Page>,
    /// the touch screen holds something the top screen does not show: a battle's bag or party.
    pub touch: bool,
}

impl Reading {
    /// the same where a page's buttons can't be drawn over the top screen: the page asks for the
    /// touch screen itself.
    pub fn without_pieces(self) -> Reading {
        Reading { scene: self.scene, page: None, touch: self.touch || self.page.is_some() }
    }
}

/// what the one-screen layout shows: the arrangement of the screens, and the page whose buttons
/// go over the top screen (never with the touch screen itself in view).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shows {
    pub layout: ScreenLayout,
    pub page: Option<Page>,
}

/// decides what the one-screen layout shows from what the game shows, the way PokeDaisy's ONE
/// SCREEN does: the top screen alone on the field and in a battle, the touch screen floated over
/// it while the game puts a menu there, both side by side on a screen of the game's own. The
/// player opens the touch screen by hand at any time, and sends away one that came by itself.
#[derive(Debug, Default)]
pub struct Director {
    steady: Steady,
    /// the player closed the touch screen that floated in by itself; it stays away until the
    /// game no longer asks for it.
    dismissed: bool,
    /// the touch screen is floated in because the game asked.
    floated: bool,
    /// reads since the game last asked for the touch screen (Reading::touch), while fewer than
    /// TOUCH_LET_GO_READS.
    since_touch: Option<u32>,
}

/// how long the touch screen a battle asked for stays once it no longer asks, in reads: between
/// two pages that use it the page goes idle for a picture or more (13 from Ultra Sun's move list
/// back to its command page), and a turn plays far longer.
const TOUCH_LET_GO_READS: u32 = 16;

impl Director {
    /// a picture's worth: reading is the game now, opened whether the player has the touch
    /// screen open by hand.
    pub fn shows(&mut self, reading: Reading, opened: bool) -> Shows {
        let scene = self.steady.read(reading.scene);
        self.since_touch = if reading.touch { Some(0) } else { self.since_touch.map(|reads| reads + 1).filter(|&reads| reads < TOUCH_LET_GO_READS) };
        let asks = reading.page.is_none() && (self.since_touch.is_some() || scene == Some(Scene::Menu));
        if !asks {
            self.dismissed = false;
        }
        self.floated = false;
        if scene == Some(Scene::Screen) {
            return Shows { layout: ScreenLayout::SideBySide, page: None };
        }
        if opened {
            return Shows { layout: ScreenLayout::one_screen(true), page: None };
        }
        self.floated = asks && !self.dismissed;
        Shows { layout: ScreenLayout::one_screen(self.floated), page: reading.page }
    }

    /// the player touched outside the touch screen floated over the top one: one that came by
    /// itself goes away. false when the player opened it, which is then theirs to close.
    pub fn dismiss(&mut self) -> bool {
        self.dismissed |= self.floated;
        self.floated
    }
}

/// FIGHT, BAG, RUN and POKeMON in the save's languages (crate::gen6_text: 1 Japanese, 2 English,
/// 3 French, 4 Italian, 5 German, 7 Spanish, 8 Korean), as the games name them. X and Y draw
/// these words as pictures, so they are not in a text of the game's to read.
const COMMAND_NAMES: [(u8, [&str; 4]); 7] = [
    (1, ["たたかう", "バッグ", "にげる", "ポケモン"]),
    (2, ["FIGHT", "BAG", "RUN", "POKéMON"]),
    (3, ["ATTAQUE", "SAC", "FUITE", "POKéMON"]),
    (4, ["LOTTA", "ZAINO", "FUGA", "POKéMON"]),
    (5, ["KAMPF", "BEUTEL", "FLUCHT", "POKéMON"]),
    (7, ["LUCHAR", "MOCHILA", "HUIR", "POKéMON"]),
    (8, ["싸운다", "가방", "도망간다", "포켓몬"]),
];
const ENGLISH: usize = 1;

/// the overlay texture the buttons' pictures are kept in (zakuro_gpu::OverlayTexture::id; the
/// frontends' own textures count up from 0 or down from the top).
const PICTURES: u64 = 0x6261_7474_6C65_0001;

/// how far the buttons are lifted where the player's Pokemon are side by side: over the second
/// one's plate, which reaches under where they are in a single battle.
const LIFT_OVER_PLATES: f32 = 32.0;

/// a touched button's shade, so it looks pressed.
const PRESSED_SHADE: u8 = 214;

/// the battle buttons shown over the top screen: what they say, their pictures, and where a touch
/// on them goes.
#[derive(Default)]
pub struct BattleButtons {
    /// the host's fonts, looked for once: none found is said once and the buttons stay away.
    fonts: Option<Result<Fonts, ()>>,
    /// the game's move text in a language, or that it could not be read (said once).
    text: Option<(u8, Result<MoveText, ()>)>,
    /// the species the game has a Mega Evolution for, read once; none known where that failed
    /// (said once).
    megas: Option<Vec<u16>>,
    /// the buttons of the page up, the one the game's cursor is on and how far they are lifted
    /// off the top screen's lower edge (units), once prepared, and whether they show.
    buttons: Option<(Buttons, Option<Which>, f32)>,
    shown: bool,
    /// what the overlay texture holds: the buttons, the scale they were drawn at, and where each
    /// one's pictures are in it.
    drawn: Option<(Buttons, u32, [u32; 2], Vec<[[f32; 4]; 2]>)>,
    /// the touched button and when the touch began: it springs from then.
    touched: Option<(Which, std::time::Instant)>,
    /// the cursor's and the touched button as the last frame showed them.
    last: (Option<Which>, Option<Which>),
}

impl BattleButtons {
    /// makes the buttons of the reading's page, none for no page. peek32 reads the game's memory
    /// and file a file of the game's. false when a page's buttons can't be made (no font, no
    /// text, a move the text lacks): the touch screen itself must show the page then
    /// (Reading::without_pieces).
    pub fn prepare(&mut self, game: &Game, reading: &Reading, mut peek32: impl FnMut(u32) -> u32, file: impl Fn(&str) -> Option<Vec<u8>>) -> bool {
        self.buttons = None;
        let Some(page) = reading.page else { return true };
        // pages are read from Gen 6 games alone
        let Kind::Gen6(Gen6 { rom, .. }) = &game.kind else { return false };
        let fonts = self.fonts.get_or_insert_with(|| Fonts::host().map_err(|error| log::warn!("no battle buttons: {error}")));
        if fonts.is_err() {
            return false;
        }
        let language = peek8(&mut peek32, rom.trainer + gen6_text::LANGUAGE_AT);
        let lift = |several: bool| if several { LIFT_OVER_PLATES } else { 0.0 };
        self.buttons = Some(match page {
            Page::Command { leave, cursor, several } => {
                let names = COMMAND_NAMES.iter().find(|(of, _)| *of == language).unwrap_or(&COMMAND_NAMES[ENGLISH]).1;
                (Buttons::Command { names: names.map(String::from), leave }, cursor, lift(several))
            }
            Page::Moves { species, slots, mega, cursor, several } => {
                if self.text.as_ref().is_none_or(|(of, _)| *of != language) {
                    let text = rom.move_text(language, &file).map_err(|error| log::warn!("no move buttons: {error}"));
                    self.text = Some((language, text));
                }
                let Some((_, Ok(text))) = &self.text else { return false };
                let mut moves: [Option<battle_buttons::Move>; 4] = Default::default();
                for (shown, slot) in moves.iter_mut().zip(slots).filter(|(_, slot)| slot.id != 0) {
                    let Some((name, kind, kind_name)) = text.of(slot.id) else { return false };
                    *shown = Some(battle_buttons::Move { name: name.into(), kind, kind_name: kind_name.into(), pp: slot.pp, pp_most: slot.pp_most });
                }
                let megas = self.megas.get_or_insert_with(|| {
                    rom.mega_species(&file).unwrap_or_else(|error| {
                        log::warn!("no greyed Mega Evolution button: {error}");
                        Vec::new()
                    })
                });
                // the game's button where it has one; a grey one for a species that could
                let mega = match mega {
                    Some(true) => Some(Mega::On),
                    Some(false) => Some(Mega::Off),
                    None => megas.binary_search(&species).is_ok().then_some(Mega::Unusable),
                };
                (Buttons::Moves { moves, mega }, cursor, lift(several))
            }
        });
        true
    }

    /// whether the prepared buttons show: not while the touch screen itself is in view.
    pub fn show(&mut self, shown: bool) {
        self.shown = shown;
    }

    /// where the buttons' block goes on a top screen top_width units wide: its left and top, in
    /// units.
    fn place(buttons: &Buttons, lift: f32, top_width: f32) -> (f32, f32) {
        let (width, height) = buttons.layout().0;
        (top_width - battle_buttons::MARGIN - width, 240.0 - battle_buttons::MARGIN - lift - height)
    }

    /// the buttons as panels over a top screen top_width units wide (400 at 5:3), for
    /// zakuro_gpu::backend::panel_touch: a touch on one lands on its game button's spot. They are
    /// not for drawing.
    pub fn panels(&self, top_width: f32) -> Vec<Panel> {
        let Some((buttons, _, lift)) = self.buttons.as_ref().filter(|_| self.shown) else { return Vec::new() };
        let (left, top) = Self::place(buttons, *lift, top_width);
        let panel = |button: &battle_buttons::Button, touch: (u16, u16)| {
            let [x, y, width, height] = button.rect;
            Panel {
                // less than a pixel, so every touch on the button is this spot
                source: [touch.0 as f32, touch.1 as f32, 0.5, 0.5],
                place: [(left + x) / top_width, (top + y) / 240.0, width / top_width, height / 240.0],
            }
        };
        buttons.layout().1.iter().filter_map(|button| Some(panel(button, button.touch?))).collect()
    }

    /// adds the buttons to a frame's overlay, over the top screen at top (window pixels,
    /// top_width units wide). touch is the spot of the game's touch screen being touched, whose
    /// button looks pressed and springs. true when what shows differs from the last frame's.
    pub fn overlay(&mut self, top: Viewport, top_width: f32, touch: Option<(u16, u16)>, overlay: &mut Overlay) -> bool {
        let (Some((buttons, cursor, lift)), Some(Ok(fonts))) = (self.buttons.as_ref().filter(|_| self.shown), &self.fonts) else {
            // the pictures go with their buttons
            self.touched = None;
            return self.drawn.take().is_some_and(|_| {
                overlay.free.push(PICTURES);
                true
            });
        };
        let scale = top.height / 240.0;
        let layout = buttons.layout().1;
        let mut changed = false;
        if self.drawn.as_ref().is_none_or(|(of, at, ..)| of != buttons || *at != scale.to_bits()) {
            let pictures = battle_buttons::pictures(buttons, scale, fonts);
            self.drawn = Some((buttons.clone(), scale.to_bits(), pictures.size, pictures.cells));
            overlay.textures.push(OverlayTexture { id: PICTURES, offset: None, size: pictures.size, pixels: pictures.pixels, linear: true });
            changed = true;
        }
        let (_, _, size, cells) = self.drawn.as_ref().expect("the pictures were just drawn if they were not there");
        let touched = touch.and_then(|touch| layout.iter().find(|button| button.touch == Some(touch))).map(|button| button.which);
        // the spring begins with the touch and plays out after it
        match (touched, self.touched) {
            (Some(which), Some((sprung, _))) if which == sprung => {}
            (Some(which), _) => self.touched = Some((which, std::time::Instant::now())),
            (None, Some((_, since))) if since.elapsed().as_secs_f32() >= battle_buttons::SPRING_SECONDS => self.touched = None,
            (None, _) => {}
        }
        changed |= self.touched.is_some() || self.last != (*cursor, touched);
        self.last = (*cursor, touched);
        let (left, upper) = Self::place(buttons, *lift, top_width);
        let across = top.width / top_width; // pixels a unit across, the same as down on a screen kept in shape
        let mut mesh = OverlayMesh {
            texture: PICTURES,
            clip: [top.x, top.y, top.x + top.width, top.y + top.height].map(|edge| edge.max(0.0) as u32),
            vertices: Vec::new(),
            indices: Vec::new(),
        };
        for (button, cells) in layout.iter().zip(cells) {
            let [x, y, width, height] = button.rect;
            let spring = self.touched.filter(|(which, _)| *which == button.which).map_or(1.0, |(_, since)| battle_buttons::spring(since.elapsed().as_secs_f32()));
            // the picture has room around its button, and grows and shrinks about its middle
            let (middle_x, middle_y) = (top.x + (left + x + width / 2.0) * across, top.y + (upper + y + height / 2.0) * scale);
            let (half_x, half_y) = ((width / 2.0 + battle_buttons::AROUND) * across * spring, (height / 2.0 + battle_buttons::AROUND) * scale * spring);
            let [u, v, cell_width, cell_height] = cells[usize::from(*cursor == Some(button.which))];
            let (u0, v0, u1, v1) = (u / size[0] as f32, v / size[1] as f32, (u + cell_width) / size[0] as f32, (v + cell_height) / size[1] as f32);
            let shade = if touched == Some(button.which) { PRESSED_SHADE } else { 255 };
            let corner = |position: [f32; 2], uv: [f32; 2]| OverlayVertex { position, uv, color: [shade, shade, shade, 255] };
            let first = mesh.vertices.len() as u32;
            mesh.vertices.extend([
                corner([middle_x - half_x, middle_y - half_y], [u0, v0]),
                corner([middle_x + half_x, middle_y - half_y], [u1, v0]),
                corner([middle_x + half_x, middle_y + half_y], [u1, v1]),
                corner([middle_x - half_x, middle_y + half_y], [u0, v1]),
            ]);
            mesh.indices.extend([0, 1, 2, 0, 2, 3].map(|index| first + index));
        }
        overlay.meshes.push(mesh);
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const GAMES: [&Game; 4] = [&ORAS, &ORAS_UPDATED, &XY, &XY_UPDATED];

    #[test]
    fn each_gen6_title_has_its_game() {
        let same = |a: u64, b: u64| std::ptr::eq(game(a, None).unwrap(), game(b, None).unwrap());
        assert!(same(crate::OMEGA_RUBY, crate::ALPHA_SAPPHIRE));
        assert!(same(crate::POKEMON_X, crate::POKEMON_Y));
        assert!(same(crate::X_LEGACY, crate::Y_LEGACY));
        assert!(!same(crate::POKEMON_X, crate::X_LEGACY) && !same(crate::POKEMON_X, crate::OMEGA_RUBY));
        // the last updates have tables of their own; X and Y Legacy run X's and Y's
        let updated = |id: u64, update: u16| game(id, Some(update)).map(|game| game as *const Game);
        assert_eq!(updated(crate::POKEMON_Y, crate::XY_UPDATE), game(crate::X_LEGACY, None).map(|game| game as *const Game));
        assert_eq!(updated(crate::OMEGA_RUBY, crate::ORAS_UPDATE), updated(crate::ALPHA_SAPPHIRE, crate::ORAS_UPDATE));
        assert!(updated(crate::OMEGA_RUBY, crate::ORAS_UPDATE).is_some_and(|table| !std::ptr::eq(table, game(crate::OMEGA_RUBY, None).unwrap())));
        assert!(game(0x0004_0000_000A_0500, None).is_none()); // Awakening
        // an update's code is laid out anew: the cartridge's table is not its
        assert!(game(crate::POKEMON_X, Some(99)).is_none());
    }

    #[test]
    fn each_gen7_build_read_on_a_run_has_its_game() {
        let of = |id: u64, update: Option<u16>| game(id, update).map(|game| game as *const Game);
        assert_eq!(of(crate::ULTRA_SUN, None), of(crate::ULTRA_MOON, None));
        assert!(of(crate::ULTRA_SUN, Some(crate::GEN7_UPDATE)).is_some_and(|update| Some(update) != of(crate::ULTRA_SUN, None)));
        assert!(game(crate::SUN, None).is_some());
        // not read on a run yet
        assert!(game(crate::MOON, None).is_none());
        assert!(game(crate::ULTRA_MOON, Some(crate::GEN7_UPDATE)).is_none());
        assert!(game(crate::SUN, Some(crate::GEN7_UPDATE)).is_none());
    }

    #[test]
    fn the_layout_follows_the_game() {
        const ALONE: ScreenLayout = ScreenLayout::one_screen(false);
        const FLOATED: ScreenLayout = ScreenLayout::one_screen(true);
        let mut director = Director::default();
        let field = Reading { scene: Some(Scene::Field), ..Reading::default() };
        let menu = Reading { scene: Some(Scene::Menu), ..Reading::default() };
        assert_eq!(director.shows(field, false), Shows { layout: ALONE, page: None });
        // a menu on the touch screen floats it in, once the scene has stayed
        let floated = (0..30).map(|_| director.shows(menu, false)).last().unwrap();
        assert_eq!(floated, Shows { layout: FLOATED, page: None });
        // sent away, it stays away until the menu is gone, and comes with the next one
        assert!(director.dismiss());
        assert_eq!(director.shows(menu, false).layout, ALONE);
        assert!(!director.dismiss());
        for _ in 0..30 {
            director.shows(field, false);
        }
        assert_eq!((0..30).map(|_| director.shows(menu, false)).last().unwrap().layout, FLOATED);
        // a battle's pages show their pieces over the top screen at once
        let page = Page::Moves { species: 255, slots: TORCHIC, mega: None, cursor: None, several: false };
        let moves = Reading { scene: Some(Scene::Battle), page: Some(page), touch: false };
        assert_eq!(director.shows(moves, false), Shows { layout: ALONE, page: Some(page) });
        // the player's own touch screen hides the buttons and is not the director's to close
        assert_eq!(director.shows(moves, true), Shows { layout: FLOATED, page: None });
        assert!(!director.dismiss());
        // where the buttons can't be drawn the page floats the touch screen in, as the bag does
        assert_eq!(director.shows(moves.without_pieces(), false), Shows { layout: FLOATED, page: None });
        let bag = Reading { scene: Some(Scene::Battle), page: None, touch: true };
        assert_eq!(director.shows(bag, false).layout, FLOATED);
        // a moment idle between two pages that use the touch screen keeps it
        let idle = Reading { touch: false, ..bag };
        assert_eq!(director.shows(idle, false).layout, FLOATED);
        assert_eq!(director.shows(bag, false).layout, FLOATED);
        // a turn playing lets it go
        assert_eq!((0..TOUCH_LET_GO_READS).map(|_| director.shows(idle, false)).last().unwrap().layout, ALONE);
        // a screen of the game's own shows both screens, whatever the player opened
        let screen = Reading { scene: Some(Scene::Screen), ..Reading::default() };
        let shown = (0..30).map(|_| director.shows(screen, true)).last().unwrap();
        assert_eq!(shown, Shows { layout: ScreenLayout::SideBySide, page: None });
    }

    impl Game {
        fn gen6(&self) -> &Gen6 {
            let Kind::Gen6(gen6) = &self.kind else { panic!("not a Gen 6 game") };
            gen6
        }
    }

    fn memory(words: &[(u32, u32)]) -> impl FnMut(u32) -> u32 {
        let words: HashMap<u32, u32> = words.iter().copied().collect();
        move |at| words.get(&at).copied().unwrap_or(0)
    }

    /// a battle's words as the dumps have them: the holder, the battle UI object, its menu object
    /// (Alpha Sapphire's; X's are the same shape)
    /// with a page of this vtable, or the menu object's word at screen set.
    fn battle(game: &Game, page_vtable: u32, screen: Option<u32>) -> impl FnMut(u32) -> u32 {
        let (holder, ui, menu, page) = (0x081F_B3F0, 0x083F_83C0, 0x0852_FC74, 0x0857_7750);
        let mut words = vec![(game.gen6().battle.holder, holder), (holder + HOLDER_UI, ui), (ui, game.gen6().battle.ui_vtable), (ui + BATTLE_UI_MENU, menu)];
        if page_vtable != 0 {
            words.extend([(menu + MENU_PAGE, page), (page, page_vtable)]);
        }
        if let Some(screen) = screen {
            words.push((menu + screen, page));
        }
        // the player's Torchic: Scratch 35/35, Growl 40/40, Ember 24/25 (the bytes of its record
        // from +0x114, where the first move begins two bytes into a word)
        let (panel, battler) = (0x0857_7750, 0x0820_41F4);
        words.extend([(menu + MENU_COMMAND_PANEL, panel), (panel + PANEL_BATTLER, battler), (battler + BATTLER_SPECIES, 255)]);
        let mut record = vec![0u8; 2];
        for (id, pp, pp_most) in [(10u16, 35u8, 35u8), (45, 40, 40), (52, 24, 25), (0, 0, 0)] {
            record.extend(id.to_le_bytes());
            record.extend([pp, pp_most]);
            record.extend([0; BATTLER_MOVE_BYTES as usize - 4]);
        }
        record.resize(record.len().next_multiple_of(4), 0);
        for (index, word) in record.chunks(4).enumerate() {
            words.push((battler + BATTLER_MOVES - 2 + index as u32 * 4, u32::from_le_bytes(word.try_into().unwrap())));
        }
        memory(&words)
    }

    const COMMAND: Page = Page::Command { leave: Leave::Run, cursor: None, several: false };
    const TORCHIC: [MoveSlot; 4] = [
        MoveSlot { id: 10, pp: 35, pp_most: 35 },
        MoveSlot { id: 45, pp: 40, pp_most: 40 },
        MoveSlot { id: 52, pp: 24, pp_most: 25 },
        MoveSlot { id: 0, pp: 0, pp_most: 0 },
    ];

    #[test]
    fn a_battles_page_comes_from_the_menus_page_vtable() {
        for game in GAMES {
            let touch = |words: &mut dyn FnMut(u32) -> u32| game.gen6().battle.touch(&mut |at| words(at));
            assert_eq!(touch(&mut battle(game, game.gen6().battle.command_page_vtable, None)), Some(BattleTouch::Page(COMMAND)));
            assert_eq!(touch(&mut battle(game, game.gen6().battle.move_page_vtable, None)), Some(BattleTouch::Page(Page::Moves { species: 255, slots: TORCHIC, mega: None, cursor: None, several: false })));
            // a page that is neither (a double battle's targets) is the touch screen's to show
            assert_eq!(touch(&mut battle(game, 0x0070_0000, None)), Some(BattleTouch::Screen));
            // the second Pokemon of a double battle gets a way back for RUN
            let mut second = battle(game, game.gen6().battle.command_page_vtable, None);
            let leave = Page::Command { leave: Leave::Back, cursor: None, several: true };
            // (the panel's byte +0xD7 is its word's last; the menu's +0x78, a double battle's 1, its word's first)
            let read = &mut |at: u32| match at {
                at if at == 0x0857_7750 + 0xD4 => 0x0100_0000,
                at if at == 0x0852_FC74 + MENU_KIND => 1,
                at => second(at),
            };
            assert_eq!(game.gen6().battle.touch(read), Some(BattleTouch::Page(leave)));
            // a rotation battle's Pokemon stand side by side too (its first has RUN)
            let mut rotation = battle(game, game.gen6().battle.command_page_vtable, None);
            let read = &mut |at: u32| if at == 0x0852_FC74 + MENU_KIND { 3 } else { rotation(at) };
            assert_eq!(game.gen6().battle.touch(read), Some(BattleTouch::Page(Page::Command { leave: Leave::Run, cursor: None, several: true })));
            // a trainer's battle has no RUN, and the cursor is on the button the game's is on
            let mut trainer = battle(game, game.gen6().battle.command_page_vtable, None);
            let (panel, cursor_object) = (0x0853_0000, 0x0853_4000);
            let read = &mut |at: u32| match at {
                // bytes are read out of their words: +0x79 is its word's second, +0xA2 its third
                at if at == 0x0852_FC74 + 0x78 => 0x0000_0100,
                at if at == 0x0852_FC74 + 0xA0 => 0x0001_0000,
                at if at == 0x0852_FC74 + MENU_COMMAND_PANEL => panel,
                at if at == panel + COMMAND_PANEL_CURSOR => cursor_object,
                at if at == cursor_object + CURSOR_INDEX => 2,
                at => trainer(at),
            };
            assert_eq!(game.gen6().battle.touch(read), Some(BattleTouch::Page(Page::Command { leave: Leave::Nothing, cursor: Some(Which::Pokemon), several: false })));
            // while a turn plays the menu shows no page
            assert_eq!(touch(&mut battle(game, 0, None)), None);
            // the bag and the party, where the game's memory tells them
            for &screen in game.gen6().battle.screens {
                assert_eq!(touch(&mut battle(game, 0, Some(screen))), Some(BattleTouch::Screen));
            }
        }
        // a move list whose Pokemon can't be read is the touch screen's to show
        let mut unread = battle(&XY, XY.gen6().battle.move_page_vtable, None);
        assert_eq!(XY.gen6().battle.touch(&mut |at| if at == 0x0820_41F4 + BATTLER_SPECIES { 0 } else { unread(at) }), Some(BattleTouch::Screen));
        // more PP left than at most (an edited Pokemon) is shown as the game shows it; PP no move
        // has is not a Pokemon's. Growl (45, 40 of 40 PP) is the word from the record's 16th byte
        let growl_pp = 0x0820_41F4 + BATTLER_MOVES - 2 + 16;
        for (pp, read) in [(50, true), (70, false)] {
            let mut edited = battle(&XY, XY.gen6().battle.move_page_vtable, None);
            let touch = XY.gen6().battle.touch(&mut |at| if at == growl_pp { 40 << 24 | pp << 16 | 45 } else { edited(at) });
            assert_eq!(matches!(touch, Some(BattleTouch::Page(Page::Moves { .. }))), read, "{pp} PP left of 40");
        }
        // X's bag (menu+0x1EC) is a flags word in Omega Ruby's menu object
        assert_eq!(ORAS.gen6().battle.touch(&mut battle(&ORAS, 0, Some(0x1EC))), None);
        assert_eq!(XY.reading(battle(&XY, 0, Some(0x1EC))), Reading { scene: None, page: None, touch: true });
    }

    #[test]
    fn outside_battle_nothing_off_the_heap_is_read() {
        // in the field the holder's object is a static one (Alpha Sapphire's 0x005D4748)
        let mut read = Vec::new();
        let mut field = memory(&[(ORAS.gen6().battle.holder, 0x081F_B3F0), (0x081F_B514, 0x005D_4748), (0x005D_4748, ORAS.gen6().battle.ui_vtable)]);
        let reading = ORAS.reading(|at| {
            read.push(at);
            field(at)
        });
        assert_eq!(reading, Reading::default());
        assert_eq!(read, [ORAS.gen6().battle.holder, 0x081F_B514, ORAS.gen6().field_menu.field, ORAS.modules + 0x80]);
        // before the game has made the holder
        assert_eq!(ORAS.reading(memory(&[])), Reading::default());
        // another UI object in the holder
        let other = memory(&[(XY.gen6().battle.holder, 0x081F_B3F0), (0x081F_B514, 0x0840_0000), (0x0840_0000, 0x0070_0000)]);
        assert_eq!(XY.reading(other), Reading::default());
    }

    /// the field's words: the static word's object, the field object (X's on Route 1)
    /// and its menu object with this vtable, work pointer and flag byte.
    fn field(game: &Game, vtable: u32, work: u32, flag: u32) -> impl FnMut(u32) -> u32 {
        let (root, field, menu) = (0x0824_0000, 0x0824_6ED0, 0x0860_2A70);
        let at = &game.gen6().field_menu;
        memory(&[
            (at.field, root),
            (root + FIELD_OBJECT, field),
            (field + at.field_menu, menu),
            (menu, vtable),
            (menu + at.menu_work, work),
            (menu + at.menu_flag, flag),
        ])
    }

    #[test]
    fn a_menu_of_the_fields_has_the_touch_screen_by_its_work_pointer_or_its_flag() {
        for game in GAMES {
            let vtable = game.gen6().field_menu.menu_vtable;
            let up = |words: &mut dyn FnMut(u32) -> u32| game.gen6().field_menu.up(&mut |at| words(at));
            // the X menu's buttons up; an A pick drops the work pointer while they fade
            assert!(up(&mut field(game, vtable, 0x0865_74BC, 1)));
            assert!(up(&mut field(game, vtable, 0, 1)));
            assert!(up(&mut field(game, vtable, 0x0865_74BC, 0)));
            // only the flag's byte counts, and only 1
            assert!(up(&mut field(game, vtable, 0, 0x0101_0001)));
            assert!(!up(&mut field(game, vtable, 0, 0x0101_0100)));
            assert!(!up(&mut field(game, vtable, 0, 2)));
            // the plain field, another object where the menu's would be, no field yet
            assert!(!up(&mut field(game, vtable, 0, 0)));
            assert!(!up(&mut field(game, 0x0070_0000, 0x0865_74BC, 1)));
            assert!(!up(&mut memory(&[])));
        }
    }

    /// the game's files as the buttons need them: Scratch, Growl and Ember are not in this text,
    /// so only what the text has can be shown.
    fn buttons_of(page: Page, file: impl Fn(&str) -> Option<Vec<u8>>) -> (BattleButtons, bool) {
        let mut buttons = BattleButtons { fonts: Some(Fonts::host().map_err(|_| ())), ..BattleButtons::default() };
        let reading = Reading { scene: Some(Scene::Battle), page: Some(page), touch: false };
        let ready = buttons.prepare(&ORAS, &reading, memory(&[]), file);
        buttons.show(ready);
        (buttons, ready)
    }

    /// a touch on a button lands on its game button's spot, and the buttons sit inside the top
    /// screen at its lower right.
    #[test]
    fn touching_a_button_touches_the_games_button() {
        let (buttons, ready) = buttons_of(COMMAND, |_| None);
        assert!(ready, "the host has a font for the buttons");
        for top_width in [400.0, 240.0 * 16.0 / 9.0] {
            let top = Viewport { x: 100.0, y: 50.0, width: top_width * 4.5, height: 1080.0 };
            let panels = buttons.panels(top_width);
            let spots: Vec<_> = panels
                .iter()
                .map(|panel| {
                    let [x, y, width, height] = panel.place;
                    assert!(x > 0.4 && y > 0.5 && x + width < 1.0 && y + height < 1.0, "{panel:?}");
                    let place = panel.viewport(top);
                    // its middle and just inside its corners
                    let touches = [(0.5, 0.5), (0.02, 0.02), (0.98, 0.98)]
                        .map(|(u, v)| zakuro_gpu::backend::panel_touch(top, &panels, place.x + u * place.width, place.y + v * place.height).unwrap());
                    assert!(touches.iter().all(|touch| *touch == touches[0]));
                    touches[0]
                })
                .collect();
            // FIGHT, BAG, RUN, POKeMON where the games keep them
            assert_eq!(spots, [(160, 100), (42, 212), (160, 220), (282, 212)]);
            assert_eq!(zakuro_gpu::backend::panel_touch(top, &panels, top.x + 10.0, top.y + 10.0), None);
        }
    }

    #[test]
    fn the_buttons_pictures_go_into_the_overlay_once_and_leave_with_them() {
        let (mut buttons, _) = buttons_of(Page::Command { leave: Leave::Run, cursor: Some(Which::Bag), several: false }, |_| None);
        let top = Viewport { x: 0.0, y: 0.0, width: 1200.0, height: 720.0 };
        let mut overlay = Overlay::default();
        assert!(buttons.overlay(top, 400.0, None, &mut overlay));
        assert_eq!((overlay.textures.len(), overlay.meshes.len()), (1, 1));
        let [width, height] = overlay.textures[0].size;
        assert_eq!(overlay.textures[0].pixels.len(), (width * height * 4) as usize);
        // a quad a button, each inside the top screen and the texture; BAG's is its lit picture,
        // the right half of the texture
        let quads: Vec<_> = overlay.meshes[0].vertices.chunks(4).collect();
        assert_eq!((quads.len(), overlay.meshes[0].indices.len()), (4, 24));
        for corner in &overlay.meshes[0].vertices {
            assert!((0.0..=1200.0).contains(&corner.position[0]) && (0.0..=720.0).contains(&corner.position[1]));
            assert!((0.0..=1.0).contains(&corner.uv[0]) && (0.0..=1.0).contains(&corner.uv[1]));
        }
        assert!(quads[0][0].uv[0] < 0.5 && quads[1][0].uv[0] >= 0.5);
        // the same again draws the texture it has and changes nothing
        let mut overlay = Overlay::default();
        assert!(!buttons.overlay(top, 400.0, None, &mut overlay));
        assert_eq!((overlay.textures.len(), overlay.meshes.len()), (0, 1));
        let rest = overlay.meshes[0].vertices[8..12].to_vec();
        // a finger on RUN: it gives way and darkens, without a new texture, and springs on after
        // the finger is gone
        let mut overlay = Overlay::default();
        assert!(buttons.overlay(top, 400.0, Some((160, 220)), &mut overlay));
        let pressed = &overlay.meshes[0].vertices[8..12];
        assert!(overlay.textures.is_empty() && pressed[0].color[0] == PRESSED_SHADE);
        assert!(pressed[1].position[0] - pressed[0].position[0] < rest[1].position[0] - rest[0].position[0]);
        assert!(buttons.overlay(top, 400.0, None, &mut Overlay::default()));
        // hidden, the texture is freed, once
        buttons.show(false);
        let mut overlay = Overlay::default();
        assert!(buttons.overlay(top, 400.0, None, &mut overlay));
        assert_eq!((overlay.free.as_slice(), overlay.meshes.len()), (&[PICTURES][..], 0));
        assert!(!buttons.overlay(top, 400.0, None, &mut overlay));
    }

    #[test]
    fn moves_the_games_text_lacks_leave_the_page_to_the_touch_screen() {
        // no text archive to read: no move buttons, and no panels to touch
        let (buttons, ready) = buttons_of(Page::Moves { species: 255, slots: TORCHIC, mega: None, cursor: None, several: false }, |_| None);
        assert!(!ready && buttons.panels(400.0).is_empty());
    }
}
