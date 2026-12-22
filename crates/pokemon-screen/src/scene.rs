// SPDX-License-Identifier: GPL-3.0-only
//
// Based on PokeDaisy by Lidor Itzhari - https://pokedaisy.com
//
// This file is a Rust port of PokeDaisy's Gen 6 scene reading (its Gen6Reader.sceneOf, the module
// walk of pk_n3ds_jni.cpp and the read counts of N3dsSession), Copyright (C) 2026 Lidor Itzhari,
// under the GNU General Public License version 3 with PokeDaisy's section 7(b) term: the line
// above must be kept wherever this work shows its credits. Unlike the rest of this crate it is
// not MIT. The Gen 7 reading (Gen7) follows PokeDaisy's Sun and Moon reading (its field menu and
// battle page bytes), measured again in zakuro for each build named at its table.

//! What a Gen 6 or Gen 7 game's two screens show, for where the one-screen layout puts the touch
//! screen: read from the names of the game's loaded modules, which are the same in every language
//! (and in Gen 7 from the field's mode and the battle's page, Gen7).
//!
//! The game keeps its modules (CROs) in a list that starts at its static module, whose address is
//! fixed in each build: the word at +0x80 is "CRO0", +0x88 is the first loaded module, and each
//! module has its name's address at +0x84 and the next module at +0x88.

use crate::one_screen::{follow, peek8};
use std::ops::Range;

/// what the two screens show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scene {
    /// the field, the touch screen the game's companion (PSS, PokéNav): nothing buttons can't do.
    Field,
    /// the field with a menu on the touch screen alone, the top screen still the field.
    Menu,
    /// a screen of its own (party, bag, Pokédex...): both screens matter.
    Screen,
    /// a battle.
    Battle,
}

/// "CRO0", at +0x80 of every module.
const MODULE_MAGIC: u32 = 0x304F_5243;
const MODULE_MAGIC_AT: u32 = 0x80;
const MODULE_NAME: u32 = 0x84;
const MODULE_NEXT: u32 = 0x88;
/// more modules than a game loads at once: a list that goes on is not one.
const MODULES_MOST: usize = 32;
/// a module name's most bytes.
const NAME_MOST: usize = 48;

/// the module names a generation's scenes are told by.
pub struct Names {
    field: &'static str,
    battle: &'static str,
    /// modules that put a menu on the field's touch screen.
    field_touch: &'static [&'static str],
    /// screens of their own inside a battle.
    battle_screens: &'static [&'static str],
    /// modules that say nothing of the scene.
    not_screens: &'static [&'static str],
}

pub const GEN6: Names = Names {
    field: "DllField",
    battle: "DllBattle",
    field_touch: &FIELD_TOUCH,
    battle_screens: &BATTLE_SCREENS,
    not_screens: &NOT_SCREENS,
};

/// Gen 7's, as Ultra Sun, Ultra Moon and Sun load them. Its
/// field's menus are told by the field's mode (Gen7), not by a module; a battle's name keyboard
/// is taken to be Gen 6's. The modules that only come with another (Object and the field's parts
/// with the field or a battle, TownMapParts and RaderChart with a screen) say nothing.
pub const GEN7: Names = Names {
    field: "FieldRo",
    battle: "Battle",
    field_touch: &[],
    battle_screens: &["StrInput"],
    not_screens: &[
        "LangSelect",
        "MovieLib",
        "TitleMenu",
        "SequencePlayer",
        "Object",
        "FieldMenu",
        "FieldEffectCommon",
        "FieldGimmickPokecen",
        "FieldBattleInstEvent",
        "TownMapParts",
        "RaderChart",
    ],
};

/// modules that put a menu on the field's touch screen: the save question and the PSS's pages.
/// DllPssMessageWindow is not one: it is loaded on the plain field too.
const FIELD_TOUCH: [&str; 9] = [
    "DllReport",
    "DllPssMainMenu",
    "DllPssCharaMenu",
    "DllPssConfig",
    "DllPssFavorite",
    "DllPssIconSelect",
    "DllPssPlaySelect",
    "DllPssRuleSelect",
    "DllPssAssistPower",
];
/// the name keyboard, a screen of its own inside a battle (a nickname after a catch).
const BATTLE_SCREENS: [&str; 1] = ["DllStrInput"];
/// modules that say nothing of the scene: the title's (DllFieldDemo is Omega Ruby and Alpha
/// Sapphire's, which PokeDaisy's list lacks), and those loaded between two screens.
const NOT_SCREENS: [&str; 5] = ["DllTitle", "DllBackGround", "DllSequence", "DllStartMenu", "DllFieldDemo"];

/// what the loaded modules say, as much as the scene needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modules {
    any: bool,
    field: bool,
    field_touch: bool,
    battle: bool,
    battle_screen: bool,
    /// one that is none of the above nor says nothing.
    other: bool,
    /// where the field's and the battle's modules are loaded (0: not read), for the vtables in
    /// them.
    field_at: u32,
    battle_at: u32,
}

impl Modules {
    /// a module of the names', loaded at at.
    fn add(&mut self, names: &Names, name: &str, at: u32) {
        self.any = true;
        if name == names.field {
            self.field = true;
            self.field_at = at;
        } else if name == names.battle {
            self.battle = true;
            self.battle_at = at;
        } else if names.field_touch.contains(&name) {
            self.field_touch = true;
        } else if names.battle_screens.contains(&name) {
            self.battle_screen = true;
        } else if !names.not_screens.contains(&name) {
            self.other = true;
        }
    }

    /// from the names themselves.
    pub fn of<'a>(names: &Names, loaded: impl IntoIterator<Item = &'a str>) -> Modules {
        let mut modules = Modules::default();
        for name in loaded {
            modules.add(names, name, 0);
        }
        modules
    }

    /// the game's loaded modules, walked from its static module at root. nothing is read past a
    /// word that is not a module's, so a game that has not made its list yet reads as none.
    pub fn read(peek32: &mut impl FnMut(u32) -> u32, root: u32, names: &Names) -> Modules {
        let mut modules = Modules::default();
        if peek32(root + MODULE_MAGIC_AT) != MODULE_MAGIC {
            return modules;
        }
        let mut module = peek32(root + MODULE_NEXT);
        for _ in 0..MODULES_MOST {
            if module == 0 || module % 4 != 0 || peek32(module + MODULE_MAGIC_AT) != MODULE_MAGIC {
                break;
            }
            let mut name = [0u8; NAME_MOST];
            let name_at = peek32(module + MODULE_NAME);
            let length = read_name(peek32, name_at, &mut name);
            if let Ok(name) = std::str::from_utf8(&name[..length]) {
                modules.add(names, name, module);
            }
            module = peek32(module + MODULE_NEXT);
        }
        modules
    }

    /// the scene, none while the modules can't tell (the title, the moment between two screens):
    /// the last one stands. menu_up is the field's own menu on the touch screen (the X menu),
    /// which no module says.
    pub fn scene(self, menu_up: bool) -> Option<Scene> {
        if !self.any {
            None
        } else if self.field {
            Some(if self.field_touch || menu_up { Scene::Menu } else { Scene::Field })
        } else if self.battle {
            Some(if self.battle_screen { Scene::Screen } else { Scene::Battle })
        } else if self.other || self.field_touch || self.battle_screen {
            Some(Scene::Screen)
        } else {
            None
        }
    }
}

/// the string at at, up to its zero, into name; its length.
fn read_name(peek32: &mut impl FnMut(u32) -> u32, at: u32, name: &mut [u8; NAME_MOST]) -> usize {
    if at == 0 {
        return 0;
    }
    let mut length = 0;
    // whole words from the word the name starts in, so an unaligned name reads no further
    let mut word_at = at & !3;
    let mut skip = (at % 4) as usize;
    while length < NAME_MOST {
        for &byte in &peek32(word_at).to_le_bytes()[skip..] {
            if byte == 0 || length == NAME_MOST {
                return length;
            }
            name[length] = byte;
            length += 1;
        }
        skip = 0;
        word_at += 4;
    }
    length
}

/// where Gen 7 allocates the objects read here.
const GEN7_HEAP: Range<u32> = 0x3000_0000..0x4000_0000;
/// "HPXE" in memory: an expanding heap's header.
const EXPANDING_HEAP: u32 = 0x4558_5048;
/// "DU" in memory: a used block of an expanding heap.
const USED_BLOCK: u32 = 0x5544;
/// the main heap's field heap header, that header's main heap object behind it, and its field
/// object.
const HEAP_FIELD_HEADER: u32 = 0x2A0;
const HEADER_OWNER_BEHIND: u32 = 0x38;
const HEADER_FIELD: u32 = 0x2A8;
/// the field's mode while a menu of its own (the X menu, the save question, the Ride Pager) has
/// the touch screen; a door, a talk and the plain field are others.
const MODE_TOUCH_MENU: u32 = 4;
/// the main heap's battle heap, which names the main heap at +0x30, has its header at +0x68 and
/// its block holding the battle's controller at +0x80, the controller 0x30 into the block.
const HEAP_BATTLE: u32 = 0x380;
const BATTLE_OWNER: u32 = 0x30;
const BATTLE_HEADER: u32 = 0x68;
const BATTLE_BLOCK: u32 = 0x80;
const BLOCK_DATA: u32 = 0x30;
/// the controller's main page object, its vtable and its page byte.
const CONTROLLER_MAIN: u32 = 0xCC;
const MAIN_VTABLE: u32 = 0x44;
const MAIN_PAGE: u32 = 0xC08;
/// the pages that leave the touch screen idle: the battle coming in, a turn playing. The command
/// page (5), the moves (2), the bag and the party (1) and a target's choice (6) use it.
const PAGES_WITHOUT_TOUCH: [u8; 2] = [0, 3];
/// the main heap's party screen object, and where its second vtable is.
const HEAP_PARTY: u32 = 0x47C;
const PARTY_SECOND_VTABLE: u32 = 0x18;

/// a Gen 7 build's addresses: the static word pointing at the main heap and that heap's vtable,
/// what tells its field's mode, its battle's page and its field's party screen.
pub struct Gen7 {
    pub heap: u32,
    pub heap_vtable: u32,
    pub field: Gen7Field,
    /// none where a build's battle has not been read on a run.
    pub battle: Option<Gen7Battle>,
    /// the party screen's two vtables, none where not read on a run.
    pub party: Option<[u32; 2]>,
}

/// the field object's vtable, where it has its mode's vtable, that vtable, and its mode: the
/// vtables from the field module's start.
pub struct Gen7Field {
    pub vtable: u32,
    pub mode_vtable_at: u32,
    pub mode_vtable: u32,
    pub mode_at: u32,
}

/// the battle controller's and its main page's vtables, from the battle module's start.
pub struct Gen7Battle {
    pub controller: u32,
    pub main: u32,
}

impl Gen7 {
    /// the scene, and whether the touch screen holds what the top one does not (a battle page
    /// that wants it). Gen 7 gets no buttons of ours, so in a battle only a page known to leave
    /// the touch screen idle hides it, and the battles of a build whose battle has not been read
    /// on a run show both screens.
    pub fn read(&self, peek32: &mut impl FnMut(u32) -> u32, root: u32) -> (Option<Scene>, bool) {
        let modules = Modules::read(peek32, root, &GEN7);
        let heap = follow(peek32, self.heap, &GEN7_HEAP).filter(|&heap| peek32(heap) == self.heap_vtable);
        if modules.battle {
            if modules.battle_screen {
                return (Some(Scene::Screen), false);
            }
            let Some(table) = &self.battle else { return (Some(Scene::Screen), false) };
            // the controller is made a while after the module is loaded (28 pictures in Ultra
            // Sun), the battle coming in meanwhile
            let page = heap.and_then(|heap| self.battle_page(peek32, heap, table, modules.battle_at));
            return (Some(Scene::Battle), page.is_some_and(|page| !PAGES_WITHOUT_TOUCH.contains(&page)));
        }
        if modules.field {
            // the field module is loaded before its field is made (the black between two
            // places): no mode, no telling
            let Some(mode) = heap.and_then(|heap| self.field_mode(peek32, heap, modules.field_at)) else { return (None, false) };
            return (modules.scene(mode == MODE_TOUCH_MENU), false);
        }
        // the field's party screen loads no module
        if !modules.any && heap.is_some_and(|heap| self.party_up(peek32, heap)) {
            return (Some(Scene::Screen), false);
        }
        (modules.scene(false), false)
    }

    /// the field's mode, none while its field object is not there.
    fn field_mode(&self, peek32: &mut impl FnMut(u32) -> u32, heap: u32, field_at: u32) -> Option<u32> {
        let header = follow(peek32, heap + HEAP_FIELD_HEADER, &GEN7_HEAP)
            .filter(|&header| peek32(header) == EXPANDING_HEAP && peek32(header - HEADER_OWNER_BEHIND) == self.heap_vtable)?;
        let field = follow(peek32, header + HEADER_FIELD, &GEN7_HEAP).filter(|&field| {
            peek32(field) == field_at + self.field.vtable && peek32(field + self.field.mode_vtable_at) == field_at + self.field.mode_vtable
        })?;
        Some(peek32(field + self.field.mode_at))
    }

    /// the battle's page, none where it can't be read.
    fn battle_page(&self, peek32: &mut impl FnMut(u32) -> u32, heap: u32, table: &Gen7Battle, battle_at: u32) -> Option<u8> {
        let battle = follow(peek32, heap + HEAP_BATTLE, &GEN7_HEAP).filter(|&battle| {
            peek32(battle) == USED_BLOCK && peek32(battle + BATTLE_OWNER) == self.heap_vtable && peek32(battle + BATTLE_HEADER) == EXPANDING_HEAP
        })?;
        let block = follow(peek32, battle + BATTLE_BLOCK, &GEN7_HEAP).filter(|&block| peek32(block) == USED_BLOCK)?;
        let controller = block + BLOCK_DATA;
        if peek32(controller) != battle_at + table.controller {
            return None;
        }
        let main = follow(peek32, controller + CONTROLLER_MAIN, &GEN7_HEAP).filter(|&main| peek32(main + MAIN_VTABLE) == battle_at + table.main)?;
        Some(peek8(peek32, main + MAIN_PAGE))
    }

    /// whether the field's party screen is up.
    fn party_up(&self, peek32: &mut impl FnMut(u32) -> u32, heap: u32) -> bool {
        let Some([first, second]) = self.party else { return false };
        follow(peek32, heap + HEAP_PARTY, &GEN7_HEAP).is_some_and(|party| peek32(party) == first && peek32(party + PARTY_SECOND_VTABLE) == second)
    }
}

/// how long a new scene must be read before it is taken, in reads (one a picture, 60 a second),
/// from the gaps measured in X, Y and Alpha Sapphire: a screen's
/// way back to the field's menu lists the field 39 pictures before the menu is up again, and a
/// pick from the menu drops it up to 6 pictures before the field unloads.
const SCREEN_TO_FIELD_READS: u32 = 48;
const MENU_TO_FIELD_READS: u32 = 10;
const OTHER_READS: u32 = 2;

/// the scene the layout follows: a read scene once it has been read long enough.
#[derive(Debug, Default)]
pub struct Steady {
    scene: Option<Scene>,
    /// a scene read that is not the one followed, and for how many reads in a row.
    pending: Option<(Scene, u32)>,
}

impl Steady {
    /// takes a read (none: can't tell) and gives the scene to follow.
    pub fn read(&mut self, read: Option<Scene>) -> Option<Scene> {
        let Some(read) = read else { return self.scene };
        if Some(read) == self.scene {
            self.pending = None;
            return self.scene;
        }
        let reads = match self.pending {
            Some((pending, reads)) if pending == read => reads + 1,
            _ => 1,
        };
        let needed = match (self.scene, read) {
            (None, _) => 1,
            (Some(Scene::Screen), Scene::Field) => SCREEN_TO_FIELD_READS,
            (Some(Scene::Menu), Scene::Field) => MENU_TO_FIELD_READS,
            _ => OTHER_READS,
        };
        if reads >= needed {
            self.scene = Some(read);
            self.pending = None;
        } else {
            self.pending = Some((read, reads));
        }
        self.scene
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn the_modules_tell_the_scene() {
        let scene = |names: &[&str], menu_up| Modules::of(&GEN6, names.iter().copied()).scene(menu_up);
        assert_eq!(scene(&[], false), None);
        assert_eq!(scene(&["DllField", "DllPssMessageWindow"], false), Some(Scene::Field));
        assert_eq!(scene(&["DllField", "DllPssMessageWindow"], true), Some(Scene::Menu));
        assert_eq!(scene(&["DllField", "DllReport"], false), Some(Scene::Menu));
        assert_eq!(scene(&["DllField", "DllPssMainMenu"], false), Some(Scene::Menu));
        assert_eq!(scene(&["DllBattle", "DllBackGround"], false), Some(Scene::Battle));
        assert_eq!(scene(&["DllBattle", "DllStrInput"], false), Some(Scene::Screen));
        assert_eq!(scene(&["DllBag"], false), Some(Scene::Screen));
        // the title and the moment between two screens keep the last scene
        assert_eq!(scene(&["DllTitle", "DllSequence"], false), None);
        assert_eq!(scene(&["DllBackGround"], true), None);
    }

    /// guest memory, a byte at a time.
    #[derive(Default)]
    struct Memory(HashMap<u32, u8>);

    impl Memory {
        fn put32(&mut self, at: u32, word: u32) {
            for (index, byte) in word.to_le_bytes().into_iter().enumerate() {
                self.0.insert(at + index as u32, byte);
            }
        }

        fn peek32(&self, at: u32) -> u32 {
            u32::from_le_bytes([0, 1, 2, 3].map(|index| self.0.get(&(at + index)).copied().unwrap_or(0)))
        }
    }

    /// where a list's module of this index is.
    fn module_at(index: usize) -> u32 {
        0x0070_0000 + index as u32 * 0x1000
    }

    /// a module list in guest memory: the static module at root, then each name's module.
    fn list(root: u32, names: &[&str]) -> Memory {
        let mut memory = Memory::default();
        memory.put32(root + MODULE_MAGIC_AT, MODULE_MAGIC);
        let mut link = root + MODULE_NEXT;
        for (index, name) in names.iter().enumerate() {
            let module = module_at(index);
            memory.put32(link, module);
            memory.put32(module + MODULE_MAGIC_AT, MODULE_MAGIC);
            // names off a word's start, as the game's are
            memory.put32(module + MODULE_NAME, module + 0x101);
            for (offset, byte) in name.bytes().enumerate() {
                memory.0.insert(module + 0x101 + offset as u32, byte);
            }
            link = module + MODULE_NEXT;
        }
        memory
    }

    #[test]
    fn the_list_is_walked_from_the_static_module() {
        const ROOT: u32 = 0x012B_6000;
        let read = |names: &[&str]| {
            let memory = list(ROOT, names);
            Modules::read(&mut |at| memory.peek32(at), ROOT, &GEN6)
        };
        let field = read(&["DllPssMessageWindow", "DllField"]);
        assert_eq!(field, Modules { field_at: module_at(1), ..Modules::of(&GEN6, ["DllField", "DllPssMessageWindow"]) });
        assert_eq!(read(&["DllBattle", "DllBackGround", "DllStrInput"]).scene(false), Some(Scene::Screen));
        assert_eq!(read(&[]), Modules::default());
        // before the game has made its list nothing is followed
        let mut reads = Vec::new();
        let modules = Modules::read(
            &mut |at| {
                reads.push(at);
                0
            },
            ROOT,
            &GEN6,
        );
        assert_eq!((modules, reads), (Modules::default(), vec![ROOT + MODULE_MAGIC_AT]));
    }

    #[test]
    fn a_scene_is_followed_once_it_stays() {
        let mut steady = Steady::default();
        // the first scene at once
        assert_eq!(steady.read(Some(Scene::Field)), Some(Scene::Field));
        let reads = |steady: &mut Steady, scene, count| (0..count).map(|_| steady.read(Some(scene))).last().unwrap();
        assert_eq!(reads(&mut steady, Scene::Screen, OTHER_READS - 1), Some(Scene::Field));
        assert_eq!(reads(&mut steady, Scene::Screen, 1), Some(Scene::Screen));
        // the field shows up a while before the menu on the way back from a screen
        assert_eq!(reads(&mut steady, Scene::Field, SCREEN_TO_FIELD_READS - 1), Some(Scene::Screen));
        assert_eq!(reads(&mut steady, Scene::Menu, OTHER_READS), Some(Scene::Menu));
        // the save question drops the menu for a moment: a few reads don't close it
        assert_eq!(reads(&mut steady, Scene::Field, MENU_TO_FIELD_READS - 1), Some(Scene::Menu));
        assert_eq!(steady.read(None), Some(Scene::Menu));
        assert_eq!(reads(&mut steady, Scene::Menu, 1), Some(Scene::Menu));
        assert_eq!(reads(&mut steady, Scene::Field, MENU_TO_FIELD_READS), Some(Scene::Field));
    }

    /// a Gen 7 build's addresses, as Ultra Sun's cartridge build has them.
    const ULTRA: Gen7 = Gen7 {
        heap: 0x0069_0514,
        heap_vtable: 0x0064_90E8,
        field: Gen7Field { vtable: 0xD_6148, mode_vtable_at: 0x130, mode_vtable: 0xD_635C, mode_at: 0x134 },
        battle: Some(Gen7Battle { controller: 0x10_9520, main: 0x10_9E7C }),
        party: Some([0x0064_604C, 0x0064_609C]),
    };
    const ULTRA_ROOT: u32 = 0x008B_2000;
    const MAIN_HEAP: u32 = 0x3000_0000;

    /// a Gen 7 game's memory: its module list and its main heap.
    fn gen7(names: &[&str]) -> Memory {
        let mut memory = list(ULTRA_ROOT, names);
        memory.put32(ULTRA.heap, MAIN_HEAP);
        memory.put32(MAIN_HEAP, ULTRA.heap_vtable);
        memory
    }

    /// the field object at the field module of a list's index, in this mode.
    fn field(memory: &mut Memory, module: usize, mode: u32) {
        let (header, field, at) = (0x3000_1000, 0x3000_2000, module_at(module));
        memory.put32(MAIN_HEAP + HEAP_FIELD_HEADER, header);
        memory.put32(header, EXPANDING_HEAP);
        memory.put32(header - HEADER_OWNER_BEHIND, ULTRA.heap_vtable);
        memory.put32(header + HEADER_FIELD, field);
        memory.put32(field, at + ULTRA.field.vtable);
        memory.put32(field + ULTRA.field.mode_vtable_at, at + ULTRA.field.mode_vtable);
        memory.put32(field + ULTRA.field.mode_at, mode);
    }

    /// the battle's controller at the battle module of a list's index, on this page.
    fn battle(memory: &mut Memory, module: usize, page: u8) {
        let (battle, block, main, at) = (0x3014_E82C, 0x3014_E900, 0x3003_CAEC, module_at(module));
        memory.put32(MAIN_HEAP + HEAP_BATTLE, battle);
        memory.put32(battle, USED_BLOCK);
        memory.put32(battle + BATTLE_OWNER, ULTRA.heap_vtable);
        memory.put32(battle + BATTLE_HEADER, EXPANDING_HEAP);
        memory.put32(battle + BATTLE_BLOCK, block);
        memory.put32(block, USED_BLOCK);
        memory.put32(block + BLOCK_DATA, at + ULTRA.battle.as_ref().unwrap().controller);
        memory.put32(block + BLOCK_DATA + CONTROLLER_MAIN, main);
        memory.put32(main + MAIN_VTABLE, at + ULTRA.battle.as_ref().unwrap().main);
        memory.put32(main + MAIN_PAGE, page.into());
    }

    fn read(memory: &Memory) -> (Option<Scene>, bool) {
        ULTRA.read(&mut |at| memory.peek32(at), ULTRA_ROOT)
    }

    #[test]
    fn a_gen7_field_tells_its_menus_by_its_mode() {
        let names = ["FieldRo", "FieldMenu", "FieldEffectCommon"];
        let mut memory = gen7(&names);
        // the field module before its field is made tells nothing
        assert_eq!(read(&memory), (None, false));
        field(&mut memory, 0, MODE_TOUCH_MENU);
        assert_eq!(read(&memory), (Some(Scene::Menu), false));
        // a talk keeps the field
        field(&mut memory, 0, 0x11);
        assert_eq!(read(&memory), (Some(Scene::Field), false));
        // a field object of another module's is not the field's
        field(&mut memory, 1, MODE_TOUCH_MENU);
        assert_eq!(read(&memory), (None, false));
    }

    #[test]
    fn a_gen7_screen_is_its_modules_or_the_party() {
        assert_eq!(read(&gen7(&["Bag", "FieldBag"])), (Some(Scene::Screen), false));
        assert_eq!(read(&gen7(&["Zukan", "TownMapParts", "StrInput"])), (Some(Scene::Screen), false));
        assert_eq!(read(&gen7(&["TitleMenu"])), (None, false));
        // the party loads no module: its object tells it
        let mut memory = gen7(&[]);
        assert_eq!(read(&memory), (None, false));
        memory.put32(MAIN_HEAP + HEAP_PARTY, 0x3000_03C8);
        memory.put32(0x3000_03C8, ULTRA.party.unwrap()[0]);
        memory.put32(0x3000_03C8 + PARTY_SECOND_VTABLE, ULTRA.party.unwrap()[1]);
        assert_eq!(read(&memory), (Some(Scene::Screen), false));
    }

    #[test]
    fn a_gen7_battle_floats_the_touch_screen_except_while_it_is_idle_or_not_made() {
        let names = ["Object", "Battle", "Bag", "WazaOshie"];
        for (page, touch) in [(0, false), (3, false), (5, true), (2, true), (1, true), (6, true), (4, true)] {
            let mut memory = gen7(&names);
            battle(&mut memory, 1, page);
            assert_eq!(read(&memory), (Some(Scene::Battle), touch), "page {page}");
        }
        // the battle coming in before its controller is made
        let mut memory = gen7(&names);
        battle(&mut memory, 0, 5);
        assert_eq!(read(&memory), (Some(Scene::Battle), false));
        // a build whose battle has not been read shows both screens
        let unread = Gen7 { battle: None, ..ULTRA };
        let mut memory = gen7(&names);
        battle(&mut memory, 1, 0);
        assert_eq!(unread.read(&mut |at| memory.peek32(at), ULTRA_ROOT), (Some(Scene::Screen), false));
    }
}
