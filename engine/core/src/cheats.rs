//! cheats, Gateway and Action Replay codes, in the file Citra and Azahar use (cheats/<title id>.txt in the data folder)
//! so theirs work here as is, enabled ones run once a frame

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use zakuro_common::memory_map::PAGE_SIZE;
use zakuro_cpu::Bus;

use crate::System;

/// one cheat, its name, whether it's on, and its code
#[derive(Debug, Clone, PartialEq)]
pub struct Cheat {
    pub name: String,
    pub enabled: bool,
    /// lines after a * in the file, besides the one turning it on
    pub notes: Vec<String>,
    /// its lines as written, "XXXXXXXX YYYYYYYY" each
    lines: Vec<String>,
    code: Vec<Option<Line>>,
    /// one of zakuro's enhancements, not the player's, stays out of the cheat file
    pub builtin: bool,
    /// what an enhancement's code overwrote by addr, put back when it's turned off
    /// a player's cheat keeps what it wrote like in Citra, free money stays free money
    pub(crate) overwrote: BTreeMap<u32, Overwrote>,
    /// why it never runs, when a line of it is one the engine can't run:
    /// the lines after that one would go on from the wrong state.
    pub unsupported: Option<String>,
}

/// a byte an enhancement changed, what it held b4 the first write and what the enhancement wrote last
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) struct Overwrote {
    pub original: u8,
    pub wrote: u8,
}

/// a line of code taken apart, its type being its first digit, or its first
/// two when that is D or F.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Line {
    kind: u8,
    first: u32,
    address: u32,
    value: u32,
}

/// the line Citra writes in an enabled cheat
const ENABLED: &str = "*citra_enabled";

/// max lines one cheat runs per frame, so an infinite loop doesn't freeze the game
const MOST_STEPS: usize = 100_000;

impl Line {
    fn parse(text: &str) -> Option<Line> {
        if text.len() != 17 || !text.is_ascii() {
            return None;
        }
        let first = u32::from_str_radix(&text[..8], 16).ok()?;
        let value = u32::from_str_radix(&text[9..], 16).ok()?;
        let kind = match (first >> 28) as u8 {
            0xD | 0xF => (first >> 24) as u8,
            kind => kind,
        };
        Some(Line { kind, first, address: first & 0x0FFF_FFFF, value })
    }

    /// Luma's last digit of a D code: which register it works on.
    fn register(&self) -> u8 {
        (self.first & 0xF) as u8
    }

    /// why the engine can't run this line, when it can't: a code Citra
    /// doesn't have and Luma's Rosalina does, that isn't done here yet.
    fn unsupported(&self) -> Option<&'static str> {
        match self.kind {
            0xC if (self.first >> 24) & 0xF != 0 => Some("a C code besides C0 (Luma counts C1 and C2 by a register)"),
            0xD0 if self.value != 0 => Some("a D0 with a value"),
            0xD2 if self.value > 1 => Some("a D2 with a value besides 0 and 1"),
            0xD3 if self.register() != 0 => Some("the second offset"),
            0xD4..=0xDB if self.register() > 2 => Some("a register besides the two"),
            0xDE => Some("a touch screen condition"),
            0xDF => match (self.register(), self.value) {
                (1, value) if value & 0x1_0000 == 0 && value & 0x2_0001 == 0x2_0001 => Some("the second offset"),
                (1, _) => None,
                (0xF, 0..=2) => None,
                _ => Some("a DF register code besides DF000001 and DFFFFFFF 0-2"),
            },
            0xF0..=0xF2 | 0xF4 | 0xF6 | 0xF7 => None,
            0xFF if self.value <= self.first & 0x00FF_FFFF => Some("a random number with no range"),
            0xFF => None,
            0xF3 | 0xF5 | 0xF8..=0xFE => Some("an F code besides F0, F1, F2, F4, F6, F7 and FF"),
            _ => None,
        }
    }
}

/// is a line a code, "XXXXXXXX YYYYYYYY"
pub fn is_code(line: &str) -> bool {
    Line::parse(line).is_some()
}

impl Cheat {
    pub fn new(name: &str, lines: Vec<String>, notes: Vec<String>) -> Cheat {
        let code: Vec<Option<Line>> = lines.iter().map(|line| Line::parse(line)).collect();
        let unsupported = unsupported(&lines, &code);
        Cheat { name: name.to_owned(), enabled: false, notes, lines, code, builtin: false, overwrote: BTreeMap::new(), unsupported }
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// the memory its code writes whenever it runs, each range its address
    /// and bytes: the writes and E patches at an offset the code sets
    /// itself. a write at an offset read from memory is left out, where it
    /// lands can't be told without running the code.
    pub(crate) fn fixed_writes(&self) -> Vec<(u32, u32)> {
        let mut writes = Vec::new();
        let mut offset = Some(0u32);
        let mut n = 0;
        while n < self.code.len() {
            let Some(line) = self.code[n] else {
                n += 1;
                continue;
            };
            match line.kind {
                0x0..=0x2 => writes.extend(offset.map(|offset| (line.address.wrapping_add(offset), [4, 2, 1][line.kind as usize]))),
                0xB => offset = None,
                0xD2 => offset = Some(0),
                0xD3 => offset = Some(line.value),
                0xD6..=0xD8 => {
                    let size = [4, 2, 1][(line.kind - 0xD6) as usize];
                    writes.extend(offset.map(|offset| (line.value.wrapping_add(offset), size)));
                    offset = offset.map(|offset| offset.wrapping_add(size));
                }
                0xDC => offset = offset.map(|offset| offset.wrapping_add(line.value)),
                // the offset taken from a register
                0xDF if line.value & 0x3_0000 == 0x2_0000 => offset = None,
                0xE => {
                    writes.extend(offset.map(|offset| (line.address.wrapping_add(offset), line.value)));
                    // its data, which is not code
                    n += line.value.div_ceil(8) as usize;
                }
                _ => {}
            }
            n += 1;
        }
        writes
    }
}

/// why a cheat's code can't run, the first line the engine can't run and
/// its number, or none. an E patch's data is not code.
fn unsupported(lines: &[String], code: &[Option<Line>]) -> Option<String> {
    let mut n = 0;
    while n < code.len() {
        let Some(line) = code[n] else {
            return Some(format!("line {} \"{}\" is not a code like 00000000 00000000", n + 1, lines[n]));
        };
        if let Some(why) = line.unsupported() {
            return Some(format!("line {} \"{}\" is {why}, which is not supported", n + 1, lines[n]));
        }
        if line.kind == 0xE {
            n += line.value.div_ceil(8) as usize;
        }
        n += 1;
    }
    None
}

/// a title's cheat file
pub fn path(data_dir: &Path, program_id: u64) -> PathBuf {
    data_dir.join("cheats").join(format!("{program_id:016X}.txt"))
}

/// the cheats in a Citra cheat file, none when there's no file
pub fn load(path: &Path) -> Vec<Cheat> {
    std::fs::read(path).map(|bytes| parse(&String::from_utf8_lossy(&bytes))).unwrap_or_default()
}

/// cheats as Citra writes them, a name in brackets, the notes and whether it
/// is on after a *, then the code. a file with no name in brackets is Luma's
/// (Rosalina's cheats/<title id>.txt): # starts a comment, and a line that
/// is not a code names the cheat whose code follows.
pub fn parse(text: &str) -> Vec<Cheat> {
    if !text.lines().any(|line| line.trim().starts_with('[')) {
        return parse_luma(text);
    }
    let mut cheats = Vec::new();
    let (mut name, mut notes, mut lines, mut enabled) = (String::new(), Vec::new(), Vec::new(), false);
    let mut finish = |name: &str, notes: &mut Vec<String>, lines: &mut Vec<String>, enabled: &mut bool| {
        if !lines.is_empty() {
            let mut cheat = Cheat::new(name, std::mem::take(lines), std::mem::take(notes));
            cheat.enabled = *enabled;
            cheats.push(cheat);
        }
        notes.clear();
        *enabled = false;
    };
    for line in text.lines() {
        let line = line.replace('\0', "");
        let line = line.trim();
        if line.len() >= 2 && line.starts_with('[') {
            finish(&name, &mut notes, &mut lines, &mut enabled);
            name = line[1..line.len() - 1].to_owned();
        } else if let Some(note) = line.strip_prefix('*') {
            if line == ENABLED {
                enabled = true;
            } else {
                notes.push(note.to_owned());
            }
        } else if !line.is_empty() {
            lines.push(line.to_owned());
        }
    }
    finish(&name, &mut notes, &mut lines, &mut enabled);
    cheats
}

/// cheats as Luma's Rosalina reads them. two names in a row name one cheat,
/// the later one, and code before any name is dropped, as there.
fn parse_luma(text: &str) -> Vec<Cheat> {
    let mut cheats = Vec::new();
    let (mut name, mut lines) = (None::<String>, Vec::new());
    for line in text.lines() {
        let line = line.replace('\0', "");
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if is_code(line) {
            if name.is_some() {
                lines.push(line.to_owned());
            }
            continue;
        }
        if let Some(name) = name.take().filter(|_| !lines.is_empty()) {
            cheats.push(Cheat::new(&name, std::mem::take(&mut lines), Vec::new()));
        }
        name = Some(line.to_owned());
    }
    if let Some(name) = name.filter(|_| !lines.is_empty()) {
        cheats.push(Cheat::new(&name, lines, Vec::new()));
    }
    cheats
}

/// cheats as Citra writes them, for its file.
pub fn to_text(cheats: &[Cheat]) -> String {
    let mut text = String::new();
    for cheat in cheats.iter().filter(|cheat| !cheat.builtin) {
        text += &format!("[{}]\n", cheat.name);
        if cheat.enabled {
            text += ENABLED;
            text += "\n";
        }
        for note in &cheat.notes {
            text += &format!("*{note}\n");
        }
        for line in &cheat.lines {
            text += line;
            text += "\n";
        }
        text += "\n";
    }
    text
}

/// writes the cheats to their file (and its folder)
pub fn save(path: &Path, cheats: &[Cheat]) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(path, to_text(cheats))
}

/// what a cheat's code keeps between its lines
#[derive(Default)]
struct State {
    reg: u32,
    offset: u32,
    /// conditions failed and not closed yet, lines skipped meanwhile
    if_flag: u32,
    loop_count: u32,
    loop_back_line: usize,
    loop_flag: bool,
    /// Luma's second register, and whether the D codes that name no
    /// register work on it (DF000001 00000001).
    reg2: u32,
    second_reg: bool,
    /// what the conditions compare (DFFFFFFF): 0 memory with their value,
    /// 1 memory with the register, 2 the register with their value.
    compare: u32,
    /// F1 and F2 work on floats (F0).
    floats: bool,
}

impl State {
    /// a D2's: all back to the start, but for the modes Luma's codes set,
    /// which Rosalina keeps until the cheat ends.
    fn reset(&mut self) {
        *self = State { second_reg: self.second_reg, compare: self.compare, floats: self.floats, ..State::default() };
    }

    /// the register DF000001 chose, which F codes and the D codes with a
    /// last digit of 0 work on.
    fn active(&mut self) -> &mut u32 {
        if self.second_reg { &mut self.reg2 } else { &mut self.reg }
    }

    /// the register a D code names in its last digit, 1 the first, 2 the
    /// second, 0 the active one.
    fn register(&mut self, line: &Line) -> &mut u32 {
        match line.register() {
            1 => &mut self.reg,
            2 => &mut self.reg2,
            _ => self.active(),
        }
    }

    /// a DF000001 code: copies between the registers, the first register to
    /// the offset, or which register the D codes work on.
    fn registers(&mut self, value: u32) {
        let to_second = value & 1 != 0;
        if value & 0x1_0000 != 0 {
            if to_second {
                self.reg2 = self.reg;
            } else {
                self.reg = self.reg2;
            }
        } else if value & 0x2_0000 != 0 {
            // the second offset's copy is left out (Line::unsupported)
            self.offset = self.reg;
        } else {
            self.second_reg = to_second;
        }
    }

    /// a DF code, which Rosalina runs also among lines a condition skips.
    fn df(&mut self, line: &Line) {
        match line.register() {
            1 => self.registers(line.value),
            _ => self.compare = line.value,
        }
    }
}

/// the state of the random numbers FF codes take, a linear congruential
/// generator as Rosalina's, one for the whole process as there.
static RANDOM: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0x2545_F491_4F6C_DD1D);

fn random() -> u32 {
    let next = |state: u64| state.wrapping_mul(0x5D58_8B65_6C07_8965).wrapping_add(0x26_9EC3);
    let state = RANDOM.try_update(std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed, |state| Some(next(state))).unwrap();
    (next(state) >> 32) as u32
}

/// where code lives in memory, the exe's text and the modules'
struct CodeRanges {
    text: (u32, u32),
    modules: Vec<(u32, u32)>,
    /// what the cheats changed of them, the text and the modules by index
    text_changed: bool,
    modules_changed: Vec<usize>,
    /// what the running enhancement overwrote, none for a player's cheat
    overwrote: Option<BTreeMap<u32, Overwrote>>,
}

impl CodeRanges {
    fn of(system: &System) -> CodeRanges {
        let text = system.title.as_ref().map_or((0, 0), |title| {
            let text = &title.exheader.text;
            (text.address, text.address + text.num_pages * PAGE_SIZE)
        });
        let modules = system.cro.modules.iter().map(|module| (module.base, module.base + module.size)).collect();
        CodeRanges { text, modules, text_changed: false, modules_changed: Vec::new(), overwrote: None }
    }

    fn wrote(&mut self, addr: u32) {
        if (self.text.0..self.text.1).contains(&addr) {
            self.text_changed = true;
        }
        for (index, &(start, end)) in self.modules.iter().enumerate() {
            if (start..end).contains(&addr) && !self.modules_changed.contains(&index) {
                self.modules_changed.push(index);
            }
        }
    }
}

/// runs enabled cheats once a frame and puts back what a disabled enhancement overwrote
/// a cheat that changes code gets its recompiled bits rechecked,
/// so the interpreter runs the funcs it changed and recompiled code those put back
pub fn run(system: &mut System) {
    if !system.cheats.iter().any(|cheat| cheat.enabled || !cheat.overwrote.is_empty()) {
        return;
    }
    let mut ranges = CodeRanges::of(system);
    let pad = system.services.hid.previous.bits();
    // all that went off first: one turned on in its place may change the same bytes, and would else take the other's
    // for the game's own and put them back later
    for index in 0..system.cheats.len() {
        let cheat = &mut system.cheats[index];
        if !cheat.enabled && !cheat.overwrote.is_empty() {
            let overwrote = std::mem::take(&mut cheat.overwrote);
            log::info!("enhancement {} is off, {} bytes it changed go back", cheat.name, overwrote.len());
            restore(system, &mut ranges, overwrote);
        }
    }
    for index in 0..system.cheats.len() {
        let cheat = &mut system.cheats[index];
        if cheat.enabled && cheat.unsupported.is_none() {
            let code = std::mem::take(&mut cheat.code);
            ranges.overwrote = cheat.builtin.then(|| std::mem::take(&mut cheat.overwrote));
            execute(system, &code, pad, &mut ranges);
            let cheat = &mut system.cheats[index];
            cheat.code = code;
            if let Some(overwrote) = ranges.overwrote.take() {
                cheat.overwrote = overwrote;
            }
        }
    }
    if let Some(library) = system.recompiled.as_mut() {
        if ranges.text_changed && !library.checks_itself() {
            log::warn!("cheats changed the game's code, which its recompiled code, made by an older 3dsrecomp, can't tell, recompiling the game again makes them work");
        } else if ranges.text_changed {
            let stale = library.check(&mut system.memory);
            log::info!("cheats changed the game's code, {stale} functions run in the interpreter");
        }
        for index in ranges.modules_changed {
            let module = &system.cro.modules[index];
            library.place(&module.name, module.base, &mut system.memory);
        }
    }
}

/// writes back the bytes an enhancement overwrote where memory still holds what it wrote, so the game's own changes since stay
fn restore(system: &mut System, ranges: &mut CodeRanges, overwrote: BTreeMap<u32, Overwrote>) {
    for (addr, Overwrote { original, wrote }) in overwrote {
        if mapped(system, addr, 1) && system.memory.read8(addr) == wrote {
            write(system, ranges, addr, 1, original as u32);
        }
    }
}

fn mapped(system: &System, addr: u32, size: u32) -> bool {
    system.memory.mapping_at(addr).is_some() && system.memory.mapping_at(addr.wrapping_add(size - 1)).is_some()
}

fn read(system: &mut System, addr: u32, size: u32) -> u32 {
    if !mapped(system, addr, size) {
        return 0;
    }
    match size {
        1 => system.memory.read8(addr) as u32,
        2 => system.memory.read16(addr) as u32,
        _ => system.memory.read32(addr),
    }
}

/// writes value at addr when it's mapped and holds smth else
/// code the game can't write gets written anyway, like a Gateway does
fn write(system: &mut System, ranges: &mut CodeRanges, addr: u32, size: u32, value: u32) {
    if !mapped(system, addr, size) || read(system, addr, size) == value & (u32::MAX >> (32 - size * 8)) {
        return;
    }
    if let Some(overwrote) = ranges.overwrote.as_mut() {
        for (i, byte) in value.to_le_bytes().into_iter().take(size as usize).enumerate() {
            let at = addr.wrapping_add(i as u32);
            let original = system.memory.read8(at);
            overwrote.entry(at).or_insert(Overwrote { original, wrote: byte }).wrote = byte;
        }
    }
    let writable = system.memory.mapping_at(addr).is_some_and(|mapping| mapping.permission.contains(crate::memory::Permission::WRITE));
    match size {
        _ if !writable => {
            // the words the bytes live in, each written whole
            for (i, byte) in value.to_le_bytes().into_iter().take(size as usize).enumerate() {
                let at = addr.wrapping_add(i as u32);
                let (word_at, shift) = (at & !3, (at & 3) * 8);
                let word = system.memory.read32(word_at) & !(0xFF << shift) | (byte as u32) << shift;
                system.memory.write32_privileged(word_at, word);
            }
        }
        1 => system.memory.write8(addr, value as u8),
        2 => system.memory.write16(addr, value as u16),
        _ => system.memory.write32(addr, value),
    }
    ranges.wrote(addr);
}

/// runs a cheat's code, the way Citra and Azahar run it, with the codes of
/// Luma's Rosalina that Citra lacks (its second register, DF, F).
fn execute(system: &mut System, code: &[Option<Line>], pad: u32, ranges: &mut CodeRanges) {
    let mut s = State::default();
    let (mut n, mut steps) = (0usize, 0usize);
    while n < code.len() && steps < MOST_STEPS {
        steps += 1;
        // a cheat with a line that is not a code never runs (Cheat::unsupported)
        let Some(line) = code[n] else {
            n += 1;
            continue;
        };
        let addr = line.address.wrapping_add(s.offset);
        if s.if_flag > 0 {
            // skipped, but conditions inside still nest and patches still skip their data
            match line.kind {
                0x3..=0xA | 0xDD => s.if_flag += 1,
                0xE => n = patch(system, ranges, &line, &s, code, n),
                0xD0 => s.if_flag -= 1,
                0xD2 if line.value == 1 => {}
                0xD2 if s.loop_flag => {
                    n = s.loop_back_line;
                    continue;
                }
                0xD2 => s.reset(),
                0xDF => s.df(&line),
                _ => {}
            }
            n += 1;
            continue;
        }
        // a condition's two sides, by Luma's DFFFFFFF mode: holds(value,
        // memory) where the mode compares the register, it stands in for
        // the one it replaces. a 16 bit one's value has its mask on top,
        // the bits it clears, from memory and the register both.
        let compare = |system: &mut System, s: &mut State, size: u32, holds: fn(u32, u32) -> bool| {
            let (value, mask) = match size {
                2 => (line.value & 0xFFFF, !(line.value >> 16)),
                _ => (line.value, u32::MAX),
            };
            let active = *s.active() & mask;
            let (value, against) = match s.compare {
                0 => (value, read(system, addr, size) & mask),
                1 => (active, read(system, addr, size) & mask),
                _ => (value, active),
            };
            if !holds(value, against) {
                s.if_flag += 1;
            }
        };
        match line.kind {
            0x0 => write(system, ranges, addr, 4, line.value),
            0x1 => write(system, ranges, addr, 2, line.value),
            0x2 => write(system, ranges, addr, 1, line.value),
            0x3 => compare(system, &mut s, 4, |value, memory| value > memory),
            0x4 => compare(system, &mut s, 4, |value, memory| value < memory),
            0x5 => compare(system, &mut s, 4, |value, memory| value == memory),
            0x6 => compare(system, &mut s, 4, |value, memory| value != memory),
            0x7 => compare(system, &mut s, 2, |value, memory| value > memory),
            0x8 => compare(system, &mut s, 2, |value, memory| value < memory),
            0x9 => compare(system, &mut s, 2, |value, memory| value == memory),
            0xA => compare(system, &mut s, 2, |value, memory| value != memory),
            0xB => s.offset = read(system, addr, 4),
            0xC => {
                s.loop_flag = s.loop_count < line.value;
                s.loop_count += 1;
                s.loop_back_line = n;
            }
            0xD0 => s.if_flag = s.if_flag.saturating_sub(1),
            // Luma's D2000000 00000001: the cheat ends here
            0xD2 if line.value == 1 => return,
            0xD1 | 0xD2 if s.loop_flag => {
                n = s.loop_back_line;
                continue;
            }
            0xD1 => s.loop_count = 0,
            0xD2 => s.reset(),
            0xD3 => s.offset = line.value,
            // Luma's D4000001 and D4000002 add the other register too
            0xD4 => match line.register() {
                1 => s.reg = s.reg.wrapping_add(line.value).wrapping_add(s.reg2),
                2 => s.reg2 = s.reg2.wrapping_add(line.value).wrapping_add(s.reg),
                _ => *s.active() = s.active().wrapping_add(line.value),
            },
            0xD5 => *s.register(&line) = line.value,
            0xD6..=0xD8 => {
                let size = [4, 2, 1][(line.kind - 0xD6) as usize];
                let value = *s.register(&line);
                write(system, ranges, line.value.wrapping_add(s.offset), size, value);
                s.offset = s.offset.wrapping_add(size);
            }
            0xD9..=0xDB => {
                let size = [4, 2, 1][(line.kind - 0xD9) as usize];
                *s.register(&line) = read(system, line.value.wrapping_add(s.offset), size);
            }
            0xDC => s.offset = s.offset.wrapping_add(line.value),
            // held buttons
            0xDD => {
                if pad & line.value != line.value {
                    s.if_flag += 1;
                }
            }
            0xDF => s.df(&line),
            0xE => n = patch(system, ranges, &line, &s, code, n),
            0xF0 => s.floats = line.value & 1 != 0,
            // the word at the offset and the code's lower 24 bits, added
            // to or multiplied by the value, as floats after an F0
            0xF1 | 0xF2 => {
                let at = (line.first & 0x00FF_FFFF).wrapping_add(s.offset);
                let word = read(system, at, 4);
                let result = match (line.kind, s.floats) {
                    (0xF1, false) => word.wrapping_add(line.value),
                    (_, false) => word.wrapping_mul(line.value),
                    (0xF1, true) => (f32::from_bits(word) + f32::from_bits(line.value)).to_bits(),
                    (_, true) => (f32::from_bits(word) * f32::from_bits(line.value)).to_bits(),
                };
                write(system, ranges, at, 4, result);
            }
            // on the register the D codes work on, as integers: Rosalina
            // takes it as a float only after a DF00000E, not supported
            0xF4 => *s.active() = s.active().wrapping_mul(line.value),
            0xF6 => *s.active() &= line.value,
            0xF7 => *s.active() |= line.value,
            // a random number from the code's lower 24 bits up to the value,
            // not the value itself
            0xFF => {
                let low = line.first & 0x00FF_FFFF;
                *s.active() = low + random() % (line.value - low);
            }
            _ => {}
        }
        n += 1;
    }
}

/// an E code, value bytes to write at its addr taken from the following lines (both their words)
/// returns the last data line, where the code continues after
fn patch(system: &mut System, ranges: &mut CodeRanges, line: &Line, s: &State, code: &[Option<Line>], n: usize) -> usize {
    let word = |n: usize, first: bool| code.get(n).copied().flatten().map_or(0, |line| if first { line.first } else { line.value });
    if s.if_flag > 0 {
        return n + line.value.div_ceil(8) as usize;
    }
    let (mut left, mut addr) = (line.value, line.address.wrapping_add(s.offset));
    let (mut at, mut first, mut shift) = (n, true, 0);
    if left > 0 {
        at += 1;
    }
    while left >= 4 {
        let value = word(at, first);
        if !first && left > 4 {
            at += 1;
        }
        first = !first;
        write(system, ranges, addr, 4, value);
        addr = addr.wrapping_add(4);
        left -= 4;
    }
    while left > 0 {
        write(system, ranges, addr, 1, word(at, first) >> shift);
        addr = addr.wrapping_add(1);
        left -= 1;
        shift += 8;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "[Infinite health]\n*citra_enabled\n*by someone\n00123456 00000063\n\n[Walk through walls]\nD3000000 00100000\n20000004 000000FF\nD2000000 00000000\n";

    #[test]
    fn a_file_of_citras_reads_and_writes_back_the_same() {
        let cheats = parse(FILE);
        assert_eq!(cheats.len(), 2);
        assert_eq!((cheats[0].name.as_str(), cheats[0].enabled), ("Infinite health", true));
        assert_eq!(cheats[0].notes, ["by someone"]);
        assert_eq!(cheats[1].lines().len(), 3);
        assert!(!cheats[1].enabled);
        assert_eq!(parse(&to_text(&cheats)), cheats);
    }

    /// each line kind does to memory what it does in Citra
    #[test]
    fn codes_write_compare_loop_and_patch() {
        use zakuro_fs::testing::{ncch, write as write_file};
        let rom = write_file("cheats", "game.cxi", &ncch(0x0004_0000_0FF3_DE02, Some(&[0; 0x80]), &[]));
        let mut system = crate::loader::load(&rom, crate::Config::default()).unwrap();
        let text = "\
[write]\n00100010 12345678\n\
[true condition]\n50100010 12345678\n20100020 000000AA\nD0000000 00000000\n\
[false condition]\n50100010 00000000\n20100021 000000BB\nD0000000 00000000\n\
[loop]\nD3000000 00100030\nD5000000 00000007\nC0000000 00000003\nD8000000 00000000\nD1000000 00000000\nD2000000 00000000\n\
[patch]\nE0100040 00000006\n11223344 55667788\n\
[button]\nDD000000 00000001\n20100050 000000CC\nD0000000 00000000\n";
        system.cheats = parse(text);
        for cheat in &mut system.cheats {
            cheat.enabled = true;
        }
        run(&mut system);
        let mut memory = [0; 0x60];
        system.memory.read_bytes(0x0010_0000, &mut memory);
        assert_eq!(&memory[0x10..0x14], &0x1234_5678u32.to_le_bytes());
        assert_eq!((memory[0x20], memory[0x21]), (0xAA, 0));
        assert_eq!(&memory[0x30..0x35], &[7, 7, 7, 7, 0]);
        assert_eq!(&memory[0x40..0x47], &[0x44, 0x33, 0x22, 0x11, 0x88, 0x77, 0]);
        assert_eq!(memory[0x50], 0, "A is not held");
        system.services.hid.previous = crate::services::hid::PadState::from_bits_truncate(1);
        run(&mut system);
        system.memory.read_bytes(0x0010_0050, &mut memory[..1]);
        assert_eq!(memory[0], 0xCC, "A is held");
        std::fs::remove_file(rom).unwrap();
    }

    /// the writes a code makes wherever it runs are told from its lines,
    /// at the offsets it sets, an E patch's data not taken for code, and
    /// none past an offset it reads from memory.
    #[test]
    fn the_writes_at_offsets_a_code_sets_itself_are_told() {
        let lines = ["00100000 11111111", "D3000000 00200000", "10000010 00002222", "E0000020 00000009", "00300000 00300000", "20300000 00000000", "DC000000 00000100", "20000000 00000033", "D2000000 00000000", "B0400000 00000000", "00000000 44444444"];
        let cheat = Cheat::new("writes", lines.map(str::to_owned).to_vec(), Vec::new());
        assert_eq!(cheat.fixed_writes(), [(0x0010_0000, 4), (0x0020_0010, 2), (0x0020_0020, 9), (0x0020_0100, 1)]);
    }

    /// an enhancement turned off puts back what it overwrote, but not a
    /// byte the game changed since, and a player's cheat keeps what it wrote.
    #[test]
    fn an_enhancement_turned_off_puts_back_what_it_overwrote() {
        use crate::memory::{MemoryRegion, MemoryState, Permission};
        let (mut system, _) = crate::services::tests::system_with_thread();
        let page = system.memory.phys.allocate(MemoryRegion::Application, 0x1000).unwrap();
        system.memory.map(0x0800_0000, page.addr, 0x1000, Permission::RW, MemoryState::Private);
        system.memory.write_bytes(0x0800_0010, &[1, 2, 3, 4, 5, 6, 7, 8]);
        let mut enhancement = Cheat::new("60 FPS", vec!["08000010 AABBCCDD".into(), "28000015 00000066".into()], Vec::new());
        enhancement.builtin = true;
        enhancement.enabled = true;
        let mut cheat = Cheat::new("Money", vec!["28000017 00000077".into()], Vec::new());
        cheat.enabled = true;
        system.cheats = vec![enhancement, cheat];
        run(&mut system);
        run(&mut system);
        let mut memory = [0; 8];
        system.memory.read_bytes(0x0800_0010, &mut memory);
        assert_eq!(memory, [0xDD, 0xCC, 0xBB, 0xAA, 5, 0x66, 7, 0x77]);
        assert!(system.cheats[1].overwrote.is_empty(), "a player's cheat remembers nothing");

        for cheat in &mut system.cheats {
            cheat.enabled = false;
        }
        // the game wrote one of the enhancement's bytes meanwhile
        system.memory.write_bytes(0x0800_0011, &[0x99]);
        run(&mut system);
        system.memory.read_bytes(0x0800_0010, &mut memory);
        assert_eq!(memory, [1, 0x99, 3, 4, 5, 6, 7, 0x77]);
        assert!(system.cheats[0].overwrote.is_empty());
    }

    /// two enhancements changing the same bytes, as a game's frame rates do: whichever way one takes the other's
    /// place, the game's own bytes are what goes back in the end.
    #[test]
    fn an_enhancement_in_anothers_place_puts_back_the_games_bytes() {
        use crate::memory::{MemoryRegion, MemoryState, Permission};
        let (mut system, _) = crate::services::tests::system_with_thread();
        let page = system.memory.phys.allocate(MemoryRegion::Application, 0x1000).unwrap();
        system.memory.map(0x0800_0000, page.addr, 0x1000, Permission::RW, MemoryState::Private);
        system.memory.write_bytes(0x0800_0010, &[1, 2, 3, 4]);
        system.cheats = ["AABBCCDD", "AABBCCEE"].map(|value| Cheat { builtin: true, ..Cheat::new(value, vec![format!("08000010 {value}")], Vec::new()) }).to_vec();
        let mut memory = [0; 4];
        for (first, last) in [(1, 0), (0, 1)] {
            for on in [Some(first), Some(last), None] {
                for (index, cheat) in system.cheats.iter_mut().enumerate() {
                    cheat.enabled = Some(index) == on;
                }
                run(&mut system);
                system.memory.read_bytes(0x0800_0010, &mut memory);
                assert_eq!(memory, on.map_or([1, 2, 3, 4], |on| [[0xDD, 0xEE][on], 0xCC, 0xBB, 0xAA]), "{first} then {last}, {on:?} on");
            }
        }
    }

    #[test]
    fn lines_take_their_type_from_the_first_digits() {
        assert_eq!(Line::parse("D3000000 00100000").map(|line| line.kind), Some(0xD3));
        let write = Line::parse("1234ABCD 0000FFFF").unwrap();
        assert_eq!((write.kind, write.address, write.value), (0x1, 0x0234_ABCD, 0xFFFF));
        assert!(Line::parse("1234ABCD 0000FFF").is_none());
        assert!(Line::parse("ZZZZZZZZ 00000000").is_none());
    }

    /// Luma's file: no brackets, # comments, a name on its own line, the
    /// later of two names in a row, and code before any name dropped.
    #[test]
    fn a_file_of_lumas_reads() {
        let cheats = parse("# made by someone\n00000000 00000001\nInfinite HP\n00123456 00000063\n\nName A\nName B\n10000000 00000002\n");
        let names: Vec<_> = cheats.iter().map(|cheat| cheat.name.as_str()).collect();
        assert_eq!(names, ["Infinite HP", "Name B"]);
        assert_eq!(cheats[1].lines(), ["10000000 00000002"]);
        assert!(cheats.iter().all(|cheat| !cheat.enabled && cheat.unsupported.is_none()));
    }

    /// a line the engine can't run is told, with its number, and an E
    /// patch's data is not taken for code.
    #[test]
    fn a_cheat_with_a_line_the_engine_cant_run_is_told() {
        let cheat = |lines: &[&str]| Cheat::new("c", lines.iter().map(|line| line.to_string()).collect(), Vec::new()).unsupported;
        assert_eq!(cheat(&["E0100000 00000008", "F9FFFFFF C8FFFFFF", "D2000000 00000001"]), None);
        assert!(cheat(&["00100000 00000001", "D3000001 00000000"]).unwrap().starts_with("line 2 \"D3000001 00000000\""));
        assert!(cheat(&["B05C5D0 00000000"]).unwrap().contains("is not a code"));
        for line in ["C8000000 00000001", "D2000000 00000002", "DE000000 00FF0000", "DF00000E 00000000", "DFFFFFFF 00000003", "DF000001 00020001", "F9000000 00000000", "FF000010 00000010"] {
            assert!(cheat(&[line]).is_some(), "{line}");
        }
        for line in ["DF000001 00020000", "DF000001 00010001", "DFFFFFFF 00000002", "D7000002 00000000", "F2000000 00000002", "FF000001 000000FF"] {
            assert_eq!(cheat(&[line]), None, "{line}");
        }
    }

    /// Luma's codes do to memory what they do in Rosalina: the second
    /// register, DF000001's copies and choice, DFFFFFFF's comparisons, F
    /// arithmetic, integer and float, random numbers, and D2000000 00000001.
    #[test]
    fn lumas_codes_work_on_its_registers() {
        use zakuro_fs::testing::{ncch, write as write_file};
        let rom = write_file("cheats", "luma.cxi", &ncch(0x0004_0000_0FF3_DE03, Some(&[0; 0x80]), &[]));
        let mut system = crate::loader::load(&rom, crate::Config::default()).unwrap();
        let text = "\
[registers]\nD5000001 00000011\nD5000002 00000022\nD4000001 00000001\nDF000001 00000001\nD4000000 00000003\nD3000000 00100100\nD6000001 00000000\nD6000000 00000000\n\
[copies]\nD3000000 00100100\nDA000001 00000000\nDF000001 00010001\nD7000002 00000010\nD5000001 00100160\nDF000001 00020000\n20000008 000000CC\n\
[compare the register]\nDFFFFFFF 00000002\nD5000000 00000007\n50000000 00000007\n20100120 000000AA\nD0000000 00000000\n50000000 00000008\n20100121 000000BB\nD0000000 00000000\n\
[floats]\nD3000000 00100130\n00000000 3F800000\n00000004 00000005\nF0000001 00000001\nF1000000 40000000\nF0000000 00000000\nF2000004 00000003\n\
[math]\nD5000000 000000F0\nF6000000 0000003C\nF7000000 00000001\nF4000000 00000002\nD3000000 00100140\nD8000000 00000000\n\
[random]\nFF000010 00000020\nD3000000 00100150\nD8000000 00000000\n\
[end]\n20100160 00000001\nD2000000 00000001\n20100161 00000001\n";
        system.cheats = parse(text);
        for cheat in &mut system.cheats {
            assert_eq!(cheat.unsupported, None, "{}", cheat.name);
            cheat.enabled = true;
        }
        run(&mut system);
        let mut memory = [0; 0x70];
        system.memory.read_bytes(0x0010_0100, &mut memory);
        let word = |at: usize| u32::from_le_bytes(memory[at..at + 4].try_into().unwrap());
        assert_eq!((word(0), word(4)), (0x34, 0x25), "D4000001 adds the other register, D4000000 the chosen one");
        assert_eq!(word(0x10), 0x34, "DA000001 read the first, DF000001 00010001 copied it to the second");
        assert_eq!(memory[0x68], 0xCC, "DF000001 00020000 made the first register the offset");
        assert_eq!((memory[0x20], memory[0x21]), (0xAA, 0), "DFFFFFFF 00000002 compares the register");
        assert_eq!((word(0x30), word(0x34)), (3.0f32.to_bits(), 15));
        assert_eq!(memory[0x40], 0x62);
        assert!((0x10..0x20).contains(&memory[0x50]));
        assert_eq!((memory[0x60], memory[0x61]), (1, 0), "D2000000 00000001 ends the cheat");
        std::fs::remove_file(rom).unwrap();
    }
}
