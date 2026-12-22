//! Recall Fate (Naga's Tear's rewind) for Fire Emblem Awakening USA and EUR (globals per release:
//! `Places`; the comments give USA's addresses). From 3comp (MIT).
//!
//! The battle structure at `[0x4D1850]` holds the turn as a u16 at +0xA (what `ev::TurnGet` reads)
//! and the phase as a u16 at +0x8: 0 player, 1 enemy; in the flags at +0x4, 0x20000 is set once
//! the player has control (after the opening scene) and bit 31 while the phase changes; +0x18
//! counts frames (found by watching it on the AYN Thor, 2026-11-16). Turn and phase already read
//! (1, player) while the map loads, so a player phase counts as started once it is the player's,
//! 0x20000 is set and bit 31 is clear.
//!
//! Units (from ev::ForceUnitGetFirst/Next, ev::UnitGetX/HP, and watched on the Thor): an array of
//! 0x110-byte units at `[0x4D1100]`, unit i (from 1) at +(i - 1) * 0x110; `[0x4D1104]` + army * 12
//! holds an army's first unit (0 the player's, 1 the enemy's), a unit's next at +0xC. In a unit:
//! +0x64 its person, +0x8C its index (byte), +0x8F HP (byte), +0x90 x and +0x91 y (bytes), +0x94
//! state, whose bit 0 is "has acted": it is set at the very end of an action (after Wait, or after
//! the combat, its experience and level up), and cleared when the army's phase starts.
//!
//! Checkpoints: the console is saved when a player phase starts and again whenever a player unit's
//! "has acted" bit goes from 0 to 1, the end of an action and so the moment before the next one.
//! A checkpoint is the console without its memory (`System::save_core`, LZ4) plus its memory as
//! recall_pages.rs keeps it: whole at a turn's start, then only the 4 KiB pages each action changed. The
//! newest MAX_TURNS (5) turns are kept; the oldest goes whole. Each action gets an entry: its turn, its
//! unit, its kind and the checkpoint taken before it. The kind is the unit command last chosen
//! (the override reports Attack, Dance, Staff, Items, Pair Up, Separate, Rally, Talk, Visit and Wait
//! through `command`); for Wait or none, what the action changed (attack: an enemy
//! lost HP or a unit went; heal: another player unit gained HP; move: it moved; otherwise wait). Going back to an entry loads
//! that checkpoint and drops everything after it. All of it belongs to one battle: it starts over
//! when the structure moves (another map) or is gone, or when a save state is loaded.
//!
//! Naga's Tear has USES (10) rewinds a battle: each restore takes one, a new battle (the structure
//! moving) gives them back. Loading a save state keeps the count. The override reads it with
//! `uses` and greys the menu entry at 0; a request then is refused here too.
//!
//! The game asks for a restore from its own map menu: the override in
//! `titles/00040000000A0500/overrides/recall_fate.c` reads the entries with `entries` and asks with
//! `go` (title_host.rs gives it both); the restore happens after the frame in which it was asked.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};
use std::sync::Mutex;

use zakuro_core::services::hid::PadState;
use zakuro_core::System;

use crate::recall_pages as pages;

/// the game's globals Recall Fate reads, written at USA's addresses; `Places::of` gives a
/// release's own (EUR's from awakening-mods' table)
const BATTLE_INFO: u32 = 0x004D_1850;
const FLAGS: u32 = 0x4;
const PHASE: u32 = 0x8;
const TURN: u32 = 0xA;
const PLAYER_PHASE: u16 = 0;
/// the map's win rule, which its script sets as the battle starts (after the opening scene) with
/// `ev::ChapterSetWinRule` (0x3B47C8: flags = flags & !0x70000 | rule & 0x70000; the turn-1 banner is
/// Tlp_Mission01 with 0x40000, else Tlp_Mission02). Every map's script on the cartridge passes 0x20000 or
/// 0x40000 (the prologue 0x70000) and the DLC's the same, but one DLC map (E000 with ゾンビ離脱) sets 0 in an
/// event partway through. So a battle counts as started once any rule bit has been seen, until it ends.
/// Turn and phase read (1, player) already while the map loads. Before 2026-11-21 only 0x20000 was taken:
/// Recall Fate saved nothing in chapter 3 (0x40000) and stayed greyed (Thor).
const WIN_RULE: u32 = 0x7_0000;
const CHANGING_PHASE: u32 = 0x8000_0000;
/// the turns Recall Fate can go back over (the oldest turn goes first, whole)
const MAX_TURNS: usize = 5;
/// and at most this many bytes, counting the checkpoints (those still compressing by what their
/// threads hold), the copy of memory kept for the next key and the page hashes. Past it the oldest
/// turn goes; with only one turn left, its oldest actions (see `pages::next_trim`)
const MAX_BYTES: usize = 512 << 20;

const UNITS: u32 = 0x004D_1100;
const ARMIES: u32 = 0x004D_1104;
const UNIT_SIZE: u32 = 0x110;
const UNIT_NEXT: u32 = 0xC;
const UNIT_PERSON: u32 = 0x64;
const UNIT_HP: u32 = 0x8F;
const UNIT_X: u32 = 0x90;
const UNIT_STATE: u32 = 0x94;
const HAS_ACTED: u32 = 1;
const PLAYER_ARMY: u32 = 0;
/// the armies looked at for a kind: player, enemy, other (allies)
const ARMIES_SEEN: u32 = 3;
/// BATTLE_INFO, UNITS and ARMIES in the running release of Awakening
#[derive(Clone, Copy, Debug, PartialEq)]
struct Places {
    battle_info: u32,
    units: u32,
    armies: u32,
}

impl Places {
    /// None for a title that isn't Awakening (USA or EUR)
    fn of(program_id: u64) -> Option<Places> {
        let at = |usa| awakening_mods::address(program_id, usa);
        Some(Places { battle_info: at(BATTLE_INFO)?, units: at(UNITS)?, armies: at(ARMIES)? })
    }
}

/// an entry's kind, as `entries` gives it
pub const TURN_START: u8 = 0;
pub const ATTACK: u8 = 1;
pub const HEAL: u8 = 2;
pub const MOVE: u8 = 3;
pub const WAIT: u8 = 4;
pub const DANCE: u8 = 5;
pub const STAFF: u8 = 6;
pub const ITEM: u8 = 7;
pub const PAIR_UP: u8 = 8;
pub const SEPARATE: u8 = 9;
pub const RALLY: u8 = 10;
pub const TALK: u8 = 11;
pub const VISIT: u8 = 12;

/// one line of the history, as the override reads it (newest first)
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    /// what `go` takes to come back here
    pub id: u32,
    pub turn: u16,
    /// the acting unit's index (from 1), 0 for a turn start
    pub unit: u16,
    pub kind: u8,
    pub pad: [u8; 3],
    /// the acting unit's person (guest address), 0 for a turn start
    pub person: u32,
}

/// rewinds a battle
pub const USES: u32 = 10;
static USES_LEFT: AtomicU32 = AtomicU32::new(USES);

/// For the override: the rewinds left in this battle.
pub extern "C" fn uses() -> u32 {
    USES_LEFT.load(Ordering::Acquire)
}

/// what the game's menu reads, newest first
static ENTRIES: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

/// a request from the game's menu: an entry's id + 1, 0 for none
static REQUEST: AtomicU32 = AtomicU32::new(0);

/// For the override: the history, newest first, into `out`; gives how many entries there are.
///
/// # Safety
/// `out` points to `length` writable entries (or `length` is 0).
pub unsafe extern "C" fn entries(out: *mut Entry, length: usize) -> usize {
    let entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if !out.is_null() {
        for (i, entry) in entries.iter().take(length).enumerate() {
            // SAFETY: the caller gives room for `length` entries and i < length
            unsafe { *out.add(i) = *entry };
        }
    }
    entries.len()
}

/// the unit command last chosen in the game's command menu (an entry kind), 0 for none
static COMMAND: AtomicU8 = AtomicU8::new(0);

/// For the override: a unit command was chosen (an entry kind: Attack, Wait, Dance, Staff, Items, Pair
/// Up, Separate, Rally, Talk, Visit). The last one chosen before the unit has acted names the action.
pub extern "C" fn command(kind: u32) {
    COMMAND.store(kind as u8, Ordering::Release);
}

/// For the override: go back to that entry (its id) after this frame.
pub extern "C" fn go(id: u32) {
    REQUEST.store(id.wrapping_add(1), Ordering::Release);
}

/// Drops what a game run before in this process left for the override to read. Done at every launch:
/// a campaign that has Naga's Tear shows the menu entry even while the extra is off, and must not
/// offer another run's moments then.
pub fn forget() {
    REQUEST.store(0, Ordering::Release);
    COMMAND.store(0, Ordering::Release);
    USES_LEFT.store(USES, Ordering::Release);
    ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// The buttons and the touch held when the battle went back. Each counts again only once let go:
/// the moment gone back to never saw them pressed, so the A that chose it would act there too.
#[derive(Default)]
pub struct Held {
    buttons: PadState,
    touch: bool,
}

impl Held {
    /// What the game gets of the input held now.
    pub fn filter(&mut self, buttons: PadState, touch: bool) -> (PadState, bool) {
        self.buttons &= buttons;
        self.touch &= touch;
        (buttons - self.buttons, touch && !self.touch)
    }

    /// The battle went back while these were held.
    pub fn hold(&mut self, buttons: PadState, touch: bool) {
        *self = Held { buttons, touch };
    }
}

/// a unit as last seen: enough to tell what an action did
#[derive(Clone, Copy, PartialEq, Eq)]
struct Seen {
    army: u32,
    hp: u8,
    x: u8,
    y: u8,
    acted: bool,
    person: u32,
    index: u16,
}

struct Checkpoint {
    id: u32,
    turn: u16,
    /// the console but its memories, and its memories, compressed (an action's on a thread of its
    /// own, see pages::Packed)
    packed: pages::Packed,
    /// the units when it was taken
    units: HashMap<u32, Seen>,
    /// what its thread holds while compressing: the memory and console it copied
    pending_bytes: usize,
}

impl Checkpoint {
    /// the bytes it holds now: compressed once ready, else what its thread copied
    fn held(&self) -> pages::Held {
        match self.packed {
            pages::Packed::Packing(_) => pages::Held { turn: self.turn, bytes: self.pending_bytes, ready: false },
            pages::Packed::Ready { .. } => pages::Held { turn: self.turn, bytes: self.packed.bytes(), ready: true },
            pages::Packed::Failed => pages::Held { turn: self.turn, bytes: 0, ready: false },
        }
    }
}

pub struct Recall {
    /// the running release's globals
    places: Places,
    battle: u32,
    /// the turn whose player phase was last saved (or found already under way)
    saved: Option<u16>,
    /// whether this battle has been looked at since it appeared
    looked: bool,
    /// whether this battle's win rule has been seen set (WIN_RULE): it has started
    started: bool,
    checkpoints: Vec<Checkpoint>,
    /// the page hashes of the newest checkpoint's memories, which the next delta is taken against
    /// (a key's once its thread is done)
    hashes: Option<pages::Hashes>,
    /// the copy of memory the last key was made from, kept for the next key's copy (~135 MB, so
    /// a turn's start need not touch new memory); freed when no battle is under way
    snapshot: Option<pages::Memories>,
    /// the memories' lengths, for merging deltas
    sizes: [usize; pages::MEMORIES],
    /// actions, oldest first: (entry, the checkpoint id before it)
    actions: Vec<Entry>,
    next_id: u32,
    /// the units last frame (address -> what was seen), during a player phase
    units: HashMap<u32, Seen>,
    /// a save state was just loaded: the battle seen next is not a new one for the uses
    state_loaded: bool,
    /// the states the console had loaded when last looked at (`System::states_loaded`)
    states_loaded: u64,
}

impl Recall {
    /// None for a title that isn't Awakening. Made only while Naga's Tear is on for the game
    /// (awakening.rs): without it nothing is saved, and the game's menu has no entry for it.
    pub fn new(program_id: u64, system: &System) -> Option<Recall> {
        let places = Places::of(program_id)?;
        let recall = Recall {
            places,
            battle: 0,
            saved: None,
            looked: false,
            started: false,
            checkpoints: Vec::new(),
            actions: Vec::new(),
            hashes: None,
            snapshot: None,
            sizes: [0; pages::MEMORIES],
            next_id: 0,
            units: HashMap::new(),
            state_loaded: false,
            states_loaded: system.states_loaded,
        };
        log::info!("Recall Fate: saving each player phase and action, the last {MAX_TURNS} turns");
        Some(recall)
    }

    /// after each emulated frame: a restore the game's menu asked for is done (and the message for
    /// it given back), else checkpoints are taken
    pub fn after_frame(&mut self, system: &mut System) -> Option<String> {
        if system.states_loaded != self.states_loaded {
            self.states_loaded = system.states_loaded;
            self.reset();
        }
        let request = REQUEST.swap(0, Ordering::AcqRel);
        if request == 0 {
            self.saving(system);
            return None;
        }
        let left = USES_LEFT.load(Ordering::Acquire);
        if left == 0 {
            return Some("Naga's Tear has no uses left in this battle".into());
        }
        let outcome = self.go(system, request - 1);
        self.states_loaded = system.states_loaded;
        Some(match outcome {
            Ok(text) => {
                USES_LEFT.store(left - 1, Ordering::Release);
                format!("{text} ({}/{USES} uses left)", left - 1)
            }
            Err(error) => {
                log::error!("Recall Fate: {error}");
                error
            }
        })
    }

    fn saving(&mut self, system: &mut System) {
        let battle = system.memory.peek32(self.places.battle_info);
        if battle != self.battle {
            if !self.checkpoints.is_empty() {
                log::info!("Recall Fate: battle {:08X} -> {battle:08X}, {} checkpoints dropped", self.battle, self.checkpoints.len());
            }
            // a new battle (not the one a loaded save state reset to 0) gives the uses back
            if battle != 0 && !self.state_loaded {
                USES_LEFT.store(USES, Ordering::Release);
            }
            self.battle = battle;
            self.clear();
        }
        self.state_loaded = false;
        if battle == 0 {
            // no battle, so no key to come soon: the copy kept for one goes
            self.snapshot = None;
            return;
        }
        let flags = system.memory.peek32(battle + FLAGS);
        let word = system.memory.peek32(battle + PHASE);
        let (phase, turn) = (word as u16, (word >> 16) as u16);
        debug_assert_eq!(TURN, PHASE + 2);
        if flags & WIN_RULE != 0 {
            self.started = true;
        }
        let playing = phase == PLAYER_PHASE && turn != 0 && self.started && flags & CHANGING_PHASE == 0;
        let first_look = !self.looked;
        self.looked = true;
        if !playing {
            self.units.clear();
            COMMAND.store(0, Ordering::Release);
            return;
        }
        let units = read_units(system, self.places);
        if self.saved != Some(turn) {
            self.saved = Some(turn);
            self.units = units;
            // a battle first seen partway through a player phase (a save state or suspend loaded
            // there) is saved as it is, so the rest of that turn can be recalled too (before
            // 2026-11-19 nothing was kept until the next player phase)
            self.checkpoint(system, turn, if first_look { "loaded" } else { "turn" });
            COMMAND.store(0, Ordering::Release);
            return;
        }
        // an action has ended: a player unit has acted, or one has gone (fell in its own combat)
        let actor = units
            .iter()
            .find(|(address, now)| now.army == PLAYER_ARMY && now.acted && self.units.get(*address).is_some_and(|before| before.army == PLAYER_ARMY && !before.acted))
            .map(|(address, now)| (*address, *now))
            .or_else(|| {
                self.units.iter().find(|(address, before)| before.army == PLAYER_ARMY && !before.acted && !units.contains_key(*address)).map(|(a, s)| (*a, *s))
            });
        self.units = units;
        let Some((address, actor)) = actor else { return };
        let command = COMMAND.swap(0, Ordering::AcqRel);
        // the newest checkpoint is the moment before this action (a battle seen first mid-phase
        // has none yet)
        let Some(before) = self.checkpoints.last() else { return };
        if before.turn != turn {
            return;
        }
        let kind = named(command, kind_of(address, &before.units, &self.units));
        let entry = Entry { id: before.id, turn, unit: actor.index, kind, pad: [0; 3], person: actor.person };
        self.actions.push(entry);
        log::info!("Recall Fate: turn {turn}, unit {} {} (from checkpoint {})", actor.index, kind_name(kind), before.id);
        self.checkpoint(system, turn, "action");
    }

    /// a turn's start keeps the whole memory (a key); an action keeps the pages that changed since
    /// the checkpoint before it, which is always in the same turn
    fn checkpoint(&mut self, system: &mut System, turn: u16, why: &str) {
        // the last action's compression has had the frames since: its size counts for the trim
        self.settle(0..self.checkpoints.len());
        let start = std::time::Instant::now();
        let core = match system.save_core() {
            Ok(core) => core,
            Err(error) => {
                log::warn!("Recall Fate: turn {turn} {why} not saved: {error}");
                return;
            }
        };
        let saved = start.elapsed();
        let phys = &system.memory.phys;
        let memories: [&[u8]; pages::MEMORIES] = [&phys.fcram, &phys.vram, &phys.dsp_ram, &phys.axi_wram];
        self.sizes = memories.map(<[u8]>::len);
        let same_turn = self.checkpoints.last().is_some_and(|c| c.turn == turn);
        let id = self.next_id;
        self.next_id += 1;
        let (work, what, pending_bytes): (Box<dyn FnOnce() -> pages::Packing + Send>, String, usize) = match (&mut self.hashes, same_turn) {
            (Some(hashes), true) => {
                let changed = pages::delta(memories, hashes);
                let what = format!("delta of {:.2} MB copied", changed.bytes() as f64 / 1048576.0);
                let pending_bytes = core.len() + changed.bytes();
                (Box::new(move || pages::Packing { state: lz4_flex::compress_prepend_size(&core), pages: changed.compress(), key: None }), what, pending_bytes)
            }
            _ => {
                // the next delta goes by the key's hashes, which its thread works out
                self.hashes = None;
                let mut snapshot = self.snapshot.take().unwrap_or_default();
                pages::copy(memories, &mut snapshot);
                let copied = snapshot.iter().map(Vec::len).sum::<usize>();
                let what = format!("key, {:.2} MB of memory copied", copied as f64 / 1048576.0);
                let pending_bytes = core.len() + copied;
                (
                    Box::new(move || {
                        let (pages, hashes) = pages::key(pages::refs(&snapshot));
                        pages::Packing { state: lz4_flex::compress_prepend_size(&core), pages, key: Some((hashes, snapshot)) }
                    }),
                    what,
                    pending_bytes,
                )
            }
        };
        let thread = std::thread::Builder::new().name("recall pack".into()).spawn(move || {
            let start = std::time::Instant::now();
            let packing = work();
            log::info!(
                "Recall Fate: checkpoint {id} compressed to {:.2} MB (pages changed in FCRAM/VRAM/DSP/AXI {:?}) in {:.0} ms",
                (packing.state.len() + packing.pages.bytes()) as f64 / 1048576.0,
                packing.pages.changed(),
                start.elapsed().as_secs_f64() * 1000.0
            );
            packing
        });
        let packed = match thread {
            Ok(thread) => pages::Packed::Packing(thread),
            Err(error) => {
                log::warn!("Recall Fate: turn {turn} {why} not saved: no thread to compress it, {error}");
                return;
            }
        };
        self.checkpoints.push(Checkpoint { id, turn, packed, units: self.units.clone(), pending_bytes });
        self.trim();
        self.publish();
        log::info!(
            "Recall Fate: checkpoint {id} ({why}, turn {turn}): {what}, compressing; {:.0} ms on the emulation thread (save_core {:.0} ms), {} kept over {} turns ({:.1} MB)",
            start.elapsed().as_secs_f64() * 1000.0,
            saved.as_secs_f64() * 1000.0,
            self.checkpoints.len(),
            self.turns_kept(),
            self.kept_bytes() as f64 / 1048576.0
        );
    }

    /// waits for the checkpoints in the range still compressing. a key's hashes become the ones
    /// the next delta goes by: only the newest checkpoint can still be compressing, as each
    /// checkpoint settles those before it first
    fn settle(&mut self, range: std::ops::Range<usize>) {
        for checkpoint in &mut self.checkpoints[range] {
            match checkpoint.packed.settle() {
                Ok(Some((hashes, snapshot))) => {
                    self.hashes = Some(hashes);
                    self.snapshot = Some(snapshot);
                }
                Ok(None) => {}
                Err(error) => log::error!("Recall Fate: checkpoint {} is lost, it cannot be gone back to: {error}", checkpoint.id),
            }
        }
    }

    /// what the checkpoints hold, those still compressing by what their threads copied
    fn kept_bytes(&self) -> usize {
        self.checkpoints.iter().map(|c| c.held().bytes).sum()
    }

    /// what is kept beside the checkpoints for the next ones: the copy of memory and the hashes
    fn scratch_bytes(&self) -> usize {
        let snapshot = self.snapshot.as_ref().map_or(0, |s| s.iter().map(Vec::len).sum());
        let hashes = self.hashes.as_ref().map_or(0, |h| h.iter().map(|m| m.len() * std::mem::size_of::<u64>()).sum());
        snapshot + hashes
    }

    fn turns_kept(&self) -> usize {
        let mut turns: Vec<u16> = self.checkpoints.iter().map(|c| c.turn).collect();
        turns.dedup();
        turns.len()
    }

    /// keeps the newest MAX_TURNS turns and MAX_BYTES (next_trim): the oldest turn goes whole, so
    /// every turn kept starts with its key; in the only turn left, its oldest actions go
    fn trim(&mut self) {
        loop {
            let held: Vec<pages::Held> = self.checkpoints.iter().map(Checkpoint::held).collect();
            match pages::next_trim(&held, self.scratch_bytes(), MAX_TURNS, MAX_BYTES) {
                None => return,
                Some(pages::Trim::OldestTurn) => {
                    let oldest = self.checkpoints[0].turn;
                    let gone: Vec<u32> = self.checkpoints.iter().take_while(|c| c.turn == oldest).map(|c| c.id).collect();
                    self.checkpoints.drain(..gone.len());
                    self.actions.retain(|a| !gone.contains(&a.id));
                }
                Some(pages::Trim::MergeAction(at)) => {
                    if let Err(error) = self.merge_into_next(at) {
                        log::error!("Recall Fate: over {} MB in turn {}, and checkpoint {} cannot be merged away: {error}", MAX_BYTES >> 20, self.checkpoints[at].turn, self.checkpoints[at].id);
                        return;
                    }
                }
                Some(pages::Trim::Over) => {
                    log::warn!(
                        "Recall Fate: {:.1} MB kept (and {:.1} MB beside them), over {} MB, but only turn {}'s start and newest checkpoint are left",
                        self.kept_bytes() as f64 / 1048576.0,
                        self.scratch_bytes() as f64 / 1048576.0,
                        MAX_BYTES >> 20,
                        self.checkpoints[0].turn
                    );
                    return;
                }
            }
        }
    }

    /// drops the checkpoint at `at` (an action's), its pages merged into the next one's so the
    /// chain from the turn's key still rebuilds it; the action that started there can no longer
    /// be gone back to
    fn merge_into_next(&mut self, at: usize) -> Result<(), String> {
        let start = std::time::Instant::now();
        let (_, older) = self.checkpoints[at].packed.ready()?;
        let (_, newer) = self.checkpoints[at + 1].packed.ready()?;
        let merged = pages::merge(older, newer, self.sizes)?;
        let pages::Packed::Ready { pages, .. } = &mut self.checkpoints[at + 1].packed else { unreachable!("read above") };
        *pages = merged;
        let gone = self.checkpoints.remove(at).id;
        self.actions.retain(|a| a.id != gone);
        log::info!("Recall Fate: checkpoint {gone} merged into the next to keep under {} MB, in {:.0} ms", MAX_BYTES >> 20, start.elapsed().as_secs_f64() * 1000.0);
        Ok(())
    }

    fn clear(&mut self) {
        self.saved = None;
        self.hashes = None;
        self.looked = false;
        self.started = false;
        self.checkpoints.clear();
        self.actions.clear();
        self.units.clear();
        self.publish();
    }

    /// a save state was loaded: the history so far may be from another time line
    fn reset(&mut self) {
        self.battle = 0;
        self.state_loaded = true;
        self.clear();
    }

    /// takes the battle back to an entry (a turn's start, or the moment before an action)
    fn go(&mut self, system: &mut System, id: u32) -> Result<String, String> {
        let at = self.checkpoints.iter().find(|c| c.id == id).ok_or("That moment cannot be recalled")?;
        let turn = at.turn;
        let message = match self.actions.iter().find(|a| a.id == id) {
            Some(action) => format!("Back to turn {turn}, before that {}", kind_name(action.kind)),
            None => format!("Back to turn {turn}"),
        };
        self.restore(system, id)?;
        Ok(message)
    }

    fn restore(&mut self, system: &mut System, id: u32) -> Result<(), String> {
        let at = self.checkpoints.iter().position(|c| c.id == id).ok_or("That moment cannot be recalled")?;
        let start = std::time::Instant::now();
        // a key still compressing is not known for one until it is done
        self.settle(0..at + 1);
        let key = (0..=at).rev().find(|&i| self.checkpoints[i].packed.is_key()).ok_or("That moment's turn cannot be recalled")?;
        let chain = self.checkpoints[key..=at].iter().map(|c| c.packed.ready().map(|(_, pages)| pages)).collect::<Result<Vec<_>, _>>()?;
        let memories = pages::rebuild(&chain)?;
        let (state, _) = self.checkpoints[at].packed.ready()?;
        let core = lz4_flex::decompress_size_prepended(state).map_err(|e| format!("A checkpoint is damaged, {e}"))?;
        system.load_core(&core, [&memories[0], &memories[1], &memories[2], &memories[3]])?;
        // the next delta is taken against this moment
        self.hashes = Some([0, 1, 2, 3].map(|m| pages::hashes(&memories[m])));
        let turn = self.checkpoints[at].turn;
        self.checkpoints.truncate(at + 1);
        // the actions from this checkpoint on are undone
        self.actions.retain(|a| a.id < id);
        self.units = self.checkpoints[at].units.clone();
        // as it was when the checkpoint was taken: that turn's player phase already saved
        self.saved = Some(turn);
        self.looked = true;
        self.started = true;
        self.publish();
        log::info!("Recall Fate: back to checkpoint {id} (turn {turn}) in {:.0} ms", start.elapsed().as_secs_f64() * 1000.0);
        Ok(())
    }

    /// the history for the game's menu, newest first: each turn's start, its actions after it
    fn publish(&self) {
        let mut entries = Vec::new();
        for checkpoint in &self.checkpoints {
            // a turn's first checkpoint is its start (and also the moment before its first action)
            let is_turn_start = self.checkpoints.iter().find(|c| c.turn == checkpoint.turn).map(|c| c.id) == Some(checkpoint.id);
            if is_turn_start {
                entries.push(Entry { id: checkpoint.id, turn: checkpoint.turn, unit: 0, kind: TURN_START, pad: [0; 3], person: 0 });
            }
            if let Some(action) = self.actions.iter().find(|a| a.id == checkpoint.id) {
                entries.push(*action);
            }
        }
        entries.reverse();
        *ENTRIES.lock().unwrap_or_else(|e| e.into_inner()) = entries;
    }
}

fn peek8(system: &mut System, address: u32) -> u8 {
    (system.memory.peek32(address & !3) >> (8 * (address & 3))) as u8
}

/// the units of the first armies, by address
fn read_units(system: &mut System, places: Places) -> HashMap<u32, Seen> {
    let mut out = HashMap::new();
    let units = system.memory.peek32(places.units);
    let armies = system.memory.peek32(places.armies);
    if units == 0 || armies == 0 {
        return out;
    }
    for army in 0..ARMIES_SEEN {
        let mut unit = system.memory.peek32(armies + 12 * army);
        let mut count = 0;
        while unit != 0 && count < 128 {
            count += 1;
            out.insert(
                unit,
                Seen {
                    army,
                    hp: peek8(system, unit + UNIT_HP),
                    x: peek8(system, unit + UNIT_X),
                    y: peek8(system, unit + UNIT_X + 1),
                    acted: system.memory.peek32(unit + UNIT_STATE) & HAS_ACTED != 0,
                    person: system.memory.peek32(unit + UNIT_PERSON),
                    index: (unit.wrapping_sub(units) / UNIT_SIZE + 1) as u16,
                },
            );
            unit = system.memory.peek32(unit + UNIT_NEXT);
        }
    }
    out
}

/// what an action did, from the units before and after it
fn kind_of(actor: u32, before: &HashMap<u32, Seen>, after: &HashMap<u32, Seen>) -> u8 {
    let hurt = before.iter().any(|(address, b)| b.army != PLAYER_ARMY && after.get(address).is_none_or(|a| a.hp < b.hp));
    let healed = before.iter().any(|(address, b)| *address != actor && b.army == PLAYER_ARMY && after.get(address).is_some_and(|a| a.hp > b.hp));
    let moved = match (before.get(&actor), after.get(&actor)) {
        (Some(b), Some(a)) => (b.x, b.y) != (a.x, a.y),
        _ => false,
    };
    if hurt || !after.contains_key(&actor) {
        ATTACK
    } else if healed {
        HEAL
    } else if moved {
        MOVE
    } else {
        WAIT
    }
}

/// an action's kind from the command chosen for it (0 for none seen) and what it changed: Wait
/// (or no command) leaves it to the change, so a unit that moved first reads as a move
fn named(command: u8, changed: u8) -> u8 {
    match command {
        ATTACK | DANCE..=VISIT => command,
        _ => changed,
    }
}

fn kind_name(kind: u8) -> &'static str {
    match kind {
        TURN_START => "turn",
        ATTACK => "attack",
        HEAL => "heal",
        MOVE => "move",
        DANCE => "dance",
        STAFF => "staff",
        ITEM => "item",
        PAIR_UP => "pair up",
        SEPARATE => "separate",
        RALLY => "rally",
        TALK => "talk",
        VISIT => "visit",
        _ => "wait",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(army: u32, hp: u8, x: u8) -> Seen {
        Seen { army, hp, x, y: 0, acted: false, person: 0, index: 1 }
    }

    #[test]
    fn recall_reads_each_releases_own_globals() {
        assert_eq!(Places::of(awakening_mods::USA), Some(Places { battle_info: 0x004D_1850, units: 0x004D_1100, armies: 0x004D_1104 }));
        assert_eq!(Places::of(awakening_mods::EUR), Some(Places { battle_info: 0x004D_2850, units: 0x004D_2100, armies: 0x004D_2104 }));
        assert_eq!(Places::of(0x0004_0000_001B_4000), None);
    }

    #[test]
    fn an_action_is_named_by_what_it_changed() {
        let before = HashMap::from([(1, seen(0, 20, 1)), (2, seen(1, 20, 5)), (3, seen(0, 10, 2))]);
        let mut after = before.clone();
        assert_eq!(kind_of(1, &before, &after), WAIT);
        after.insert(1, seen(0, 20, 2));
        assert_eq!(kind_of(1, &before, &after), MOVE);
        after.insert(3, seen(0, 15, 2));
        assert_eq!(kind_of(1, &before, &after), HEAL);
        after.insert(2, seen(1, 12, 5));
        assert_eq!(kind_of(1, &before, &after), ATTACK);
        after.remove(&2);
        assert_eq!(kind_of(1, &before, &after), ATTACK);
    }

    #[test]
    fn a_chosen_command_names_the_action_unless_it_is_wait() {
        assert_eq!(named(0, MOVE), MOVE);
        assert_eq!(named(WAIT, MOVE), MOVE);
        assert_eq!(named(WAIT, WAIT), WAIT);
        assert_eq!(named(ATTACK, WAIT), ATTACK);
        assert_eq!(named(STAFF, HEAL), STAFF);
        assert_eq!(named(PAIR_UP, ATTACK), PAIR_UP);
        assert_eq!(named(99, MOVE), MOVE);
    }

    #[test]
    fn what_was_held_counts_again_once_let_go() {
        let (a, b) = (PadState::A, PadState::B);
        let mut held = Held::default();
        assert_eq!(held.filter(a, true), (a, true));
        held.hold(a, true);
        assert_eq!(held.filter(a | b, true), (b, false), "a new press goes through");
        assert_eq!(held.filter(b, false), (b, false));
        assert_eq!(held.filter(a, true), (a, true));
    }

    #[test]
    fn a_launch_forgets_the_last_runs_moments() {
        ENTRIES.lock().unwrap().push(Entry::default());
        USES_LEFT.store(3, Ordering::Release);
        forget();
        // SAFETY: no room is given and none is written to
        assert_eq!((unsafe { entries(std::ptr::null_mut(), 0) }, uses()), (0, USES));
    }

    #[test]
    fn entries_are_laid_out_as_the_override_reads_them() {
        assert_eq!(std::mem::size_of::<Entry>(), 16);
        assert_eq!(std::mem::offset_of!(Entry, kind), 8);
        assert_eq!(std::mem::offset_of!(Entry, person), 12);
    }
}
