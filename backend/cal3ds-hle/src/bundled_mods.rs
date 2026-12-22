// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/file_sys/bundled_mods.cpp. Copyright Azahar Emulator Project contributors.
//! Unit `fs-boot-mods-plugins`: Bundled game mods, boot-code restore after state load, 3GX plugin loader.
//!
//! Uses the mods that come with the app: reads `mod.ini`, picks what fits the title and the settings, and gives the
//! loader one patch. Which mods there are, and how they are made, is `cal3ds_core::bundled_mods`.
//!
//! The app unpacks them to a folder of their own: one folder per title (16 hex digits), in it one per mod, with a
//! `mod.ini` and, for most, a `code.ips`:
//!
//! ```text
//! [mod]
//! name = 120 FPS
//! refresh = 2            ; the display runs at 2 x 60 Hz while the mod is in use
//! bss = 0x80684          ; the .bss that the state of the patch needs (optional)
//! exheader = <sha256>    ; the extended header of the title, with a .bss size of 0
//! variant = <sha256> <patch file, or -> [bss]        ; another header it fits
//! code_hash = <sha256>   ; the decompressed code, whatever the header is (optional)
//! code_variant = <sha256> <patch file, or -> [bss]
//! wide = 1               ; belongs to the 16:9 top screen
//! state = 004BEEFC 4 1 2 when 004BEF00 4 2   ; a value it keeps otherwise than the game, see `ValueChange`
//! ```
//!
//! A title uses those that `Settings::fps_mod` names (folders joined by `+`), together: one patch, the largest .bss and
//! the highest refresh rate. A mod made for another version is left out, because its patch would break the title, and so
//! is one that writes where an earlier one does.

use cal3ds_api::Settings;
use cal3ds_fs::ncch::{ExHeader, mod_id, ranges_overlap};
use cal3ds_fs::patch::{apply_ips, ips_ranges};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// What the loader applies. Inactive if no mod fits.
#[derive(Clone, Debug, Default)]
pub struct Use {
    pub active: bool,
    /// As the Mods screen shows them, joined by " + ".
    pub name: String,
    /// 0 if that of the title is enough.
    pub bss_size: u32,
    /// Empty if the mods in use patch no code.
    pub ips: Vec<u8>,
}

/// Where a value of the title is: at an address, or `offset` bytes after where the pointer at that address points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub address: u32,
    pub through_pointer: bool,
    pub offset: u32,
    /// 1, 2 or 4 bytes.
    pub size: u32,
}

/// The value there is `value`, or is not if `equal` is false.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Condition {
    pub place: Place,
    pub value: u32,
    pub equal: bool,
}

/// A value to set in a state made with another choice of mods.
///
/// A mod can keep a value otherwise than the game where the game sets it only once, at boot or when a scene begins (a
/// frame rate, VBlanks per frame). That code does not run again after a load, so the value stays as the boot of the state
/// left it. The `mod.ini` names each such value, one per line, in hex:
///
/// ```text
/// state = WHERE SIZE MOD_VALUE GAME_VALUE [when WHERE SIZE VALUE [and WHERE SIZE VALUE]...]
/// ```
///
/// `WHERE` is an address, or `[ADDRESS]+OFFSET` through the pointer at `ADDRESS`.
///
/// Without `when` the value is only changed from what a mod of the state's boot, or the game, keeps there, and only if
/// that boot used other mods. Which ones is told by the bytes of their patches, so what an older version of a mod left
/// stays.
///
/// With `when` the rule belongs to the scene: wherever all conditions hold (`!` before a value: is not), the value is set
/// whatever it was and whoever saved the state, to that of the mod if this boot uses one with a rule for the place, or
/// else to the game's. Fire Emblem: Awakening keeps its VBlanks per frame beside the most steps per frame and always sets
/// both together, so the one tells what the other was. Its mods make some of these scenes run at 60 and leave others at
/// 30, and a state from an older version of a mod still gets the right one. Of several rules for a place whose conditions
/// hold, the last one counts.
#[derive(Clone, Debug, PartialEq)]
pub struct ValueChange {
    pub place: Place,
    pub when: Vec<Condition>,
    /// Any other value is the game's own for another case and stays. Not looked at if `absolute`.
    pub from: Vec<u32>,
    pub to: u32,
    /// The rule has a `when`.
    pub absolute: bool,
    pub mod_name: String,
    /// `false` if the mod is taken out. For the log.
    pub put_in: bool,
}

/// A `state` line.
#[derive(Debug, PartialEq)]
struct KeptValue {
    place: Place,
    when: Vec<Condition>,
    mod_value: u32,
    game_value: u32,
}

/// A mod made for this version of the title.
struct Known {
    id: String,
    name: String,
    /// What its patch writes, by offset in the code.
    bytes: Vec<(usize, Vec<u8>)>,
    values: Vec<KeptValue>,
    wide: bool,
    in_use: bool,
}

/// The mods in use. An extension of the machine, made by the loader; the C++ keeps this in globals.
pub struct BundledMods {
    root: PathBuf,
    refresh_multiplier: u32,
    notice: Option<String>,
    /// Whether chosen or not: a state may come from a boot that used any of them.
    known: Vec<Known>,
}

impl BundledMods {
    /// `root` is where the app has the mods. Empty: there are none.
    pub fn new(root: PathBuf) -> Self {
        Self { root, refresh_multiplier: 1, notice: None, known: Vec::new() }
    }

    /// At every boot: picks the mods that were chosen and fit the title. `code` is the decompressed code without patches.
    pub fn begin(&mut self, settings: &Settings, program_id: u64, exheader: &ExHeader, code: &[u8]) -> Use {
        self.refresh_multiplier = 1;
        self.known.clear();
        if self.root.as_os_str().is_empty() {
            return Use::default();
        }
        // An update has a header of its own, which leaves out what was not made for it.
        let title_id = mod_id(program_id);
        let folder = self.root.join(format!("{title_id:016X}"));
        let header_hash = exheader_hash(&exheader.raw);
        let code_hash = if code.is_empty() { String::new() } else { sha256(code) };
        // Also if none is chosen: the values of a state from a boot with one have to be put back.
        self.known = survey(&folder, &header_hash, &code_hash);

        let mut chosen: Vec<String> = Vec::new();
        let companions = self.known.iter().filter(|known| known.wide && settings.wide_top_screen);
        for id in settings.fps_mod.split('+').chain(companions.map(|known| &*known.id)) {
            if !id.is_empty() && !chosen.iter().any(|chosen| chosen == id) {
                chosen.push(id.into());
            }
        }

        let mut result = Use::default();
        let (mut refresh, mut written, mut records) = (1, Vec::new(), Vec::new());
        let (mut names, mut left_out) = (Vec::<String>::new(), Vec::new());
        for id in chosen {
            let folder = folder.join(&id);
            let Some(ini) = Ini::read(&folder) else {
                log::warn!("Built-in mod {id} chosen for {title_id:016X} is not there");
                continue;
            };
            let name = ini.last("name").unwrap_or(&id);
            if ini.is_wide() && !settings.wide_top_screen {
                log::info!("Built-in mod {id} ({name}) skipped: 16:9 top screen is off");
                continue;
            }
            let Some(variant) = ini.variant(&header_hash, &code_hash) else {
                log::warn!(
                    "Built-in mod {id} ({name}) left out: made for another version of {title_id:016X} (header \
                     {header_hash}, code {code_hash}, the mod's {})",
                    ini.last("exheader").unwrap_or_default()
                );
                left_out.push(format!(
                    "{name} was not used: it is for another version of this game (region, revision or update data)."
                ));
                continue;
            };
            let ips = variant.read_ips(&folder);
            let stretches = ips_ranges(&ips);
            if stretches.is_empty() && !ips.is_empty() && !ips.starts_with(b"PATCHEOF") {
                // The C++ puts it together with the others all the same, whose records it can swallow.
                log::error!("Built-in mod {id} ({name}) left out: its patch is damaged");
                left_out.push(format!("{name} was not used: its patch is damaged."));
                continue;
            }
            if ranges_overlap(&written, &stretches) {
                // The second would undo some of the first.
                let others = names.join(" + ");
                log::warn!("Built-in mod {id} ({name}) left out: it patches code that {others} patches");
                left_out.push(format!("{name} was not used: it changes the same code as {others}."));
                continue;
            }
            written.extend(stretches);
            records.extend_from_slice(ips_records(&ips));
            names.push(name.into());
            self.known.iter_mut().filter(|known| known.id == id).for_each(|known| known.in_use = true);
            result.bss_size = result.bss_size.max(variant.bss);
            refresh = refresh.max(ini.refresh());
            log::info!(
                "Built-in mod {id} ({name}) for {title_id:016X}: code patch {} bytes, .bss {:#X}",
                ips.len(),
                variant.bss
            );
        }
        if !left_out.is_empty() {
            self.notice = Some(left_out.join(" "));
        }
        if names.is_empty() {
            return Use::default();
        }
        result.active = true;
        result.name = names.join(" + ");
        if !records.is_empty() {
            result.ips = [b"PATCH", &*records, b"EOF"].concat();
        }
        self.refresh_multiplier = refresh;
        log::info!(
            "Built-in mods for {title_id:016X}: {} (code patch {} bytes, .bss {:#X}, {} Hz)",
            result.name,
            result.ips.len(),
            result.bss_size,
            60 * refresh
        );
        result
    }
    /// The title turned out to have its own patch.
    pub fn cancel(&mut self) {
        self.refresh_multiplier = 1;
        self.known.iter_mut().for_each(|known| known.in_use = false);
    }
    /// Times 60 Hz that the title draws with its mod. The frame limiter and the vblank event use it.
    pub fn refresh_multiplier(&self) -> u32 {
        self.refresh_multiplier
    }
    /// Takes the place of one that was not shown yet.
    pub fn add_notice(&mut self, text: String) {
        self.notice = Some(text);
    }
    /// For the overlay, once.
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    /// What a state needs after its code was made as this boot made it. `state_code` is the image of its process, as the
    /// boot of the state made it.
    pub fn state_value_changes(&self, state_code: &[u8]) -> Vec<ValueChange> {
        // A mod that writes no code is not recognised, and keeps no value.
        let in_state = |known: &Known| {
            let is_there = |(at, bytes): &(usize, Vec<u8>)| state_code.get(*at..at + bytes.len()) == Some(bytes);
            !known.bytes.is_empty() && known.bytes.iter().all(is_there)
        };
        let known: Vec<(&Known, bool)> = self.known.iter().map(|known| (known, in_state(known))).collect();
        let mut changes: Vec<ValueChange> = Vec::new();

        // The rules of the scene: those of the mods in use if one has any for the place, or else the game's value of all
        // that are known, each once.
        let set_by_use = |place| {
            let mut values = self.known.iter().filter(|known| known.in_use).flat_map(|known| &known.values);
            values.any(|value| !value.when.is_empty() && value.place == place)
        };
        for known in &self.known {
            for value in known.values.iter().filter(|value| !value.when.is_empty()) {
                let put_in = set_by_use(value.place);
                if put_in && !known.in_use {
                    continue;
                }
                let to = if put_in { value.mod_value } else { value.game_value };
                if !changes.iter().any(|c| (c.place, &c.when, c.to) == (value.place, &value.when, to)) {
                    changes.push(ValueChange {
                        place: value.place,
                        when: value.when.clone(),
                        from: Vec::new(),
                        to,
                        absolute: true,
                        mod_name: if put_in { known.name.clone() } else { "no mod".into() },
                        put_in,
                    });
                }
            }
        }

        // Of the mods that `by` picks. The C++ looks at the values with conditions here too.
        let kept_by = |place, by: fn(&(&Known, bool)) -> bool| {
            let values = known.iter().filter(move |known| by(known)).flat_map(|(known, _)| &known.values);
            values.filter(move |value| value.place == place).map(|value| value.mod_value)
        };
        for &(changed, _) in known.iter().filter(|(known, in_state)| known.in_use != *in_state) {
            for value in changed.values.iter().filter(|value| value.when.is_empty()) {
                let (from, to) = if changed.in_use {
                    // From the game's value, or from that of another mod.
                    let mut from: Vec<u32> = kept_by(value.place, |(_, in_state)| *in_state).collect();
                    from.push(value.game_value);
                    (from, value.mod_value)
                } else if kept_by(value.place, |(known, _)| known.in_use).next().is_some() {
                    // A mod of this boot sets its own.
                    continue;
                } else {
                    (vec![value.mod_value], value.game_value)
                };
                changes.push(ValueChange {
                    place: value.place,
                    when: Vec::new(),
                    from,
                    to,
                    absolute: false,
                    mod_name: changed.name.clone(),
                    put_in: changed.in_use,
                });
            }
        }
        changes
    }
}

/// The mods in the folder that were made for this version of the title, by name.
fn survey(folder: &Path, header_hash: &str, code_hash: &str) -> Vec<Known> {
    // The app's own storage, so not through `cal3ds_common::files`, whose paths are the user's.
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut folders: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).filter(|path| path.is_dir()).collect();
    folders.sort();
    let known = |folder: PathBuf| {
        let id = folder.file_name()?.to_string_lossy().into_owned();
        let ini = Ini::read(&folder)?;
        let variant = ini.variant(header_hash, code_hash)?;
        let values = ini.all("state").filter_map(|line| {
            let value = parse_value(line);
            if value.is_none() {
                log::warn!("Built-in mod {id} in {}: state line not understood: {line}", folder.display());
            }
            value
        });
        Some(Known {
            name: ini.last("name").unwrap_or(&id).into(),
            bytes: ips_bytes(&variant.read_ips(&folder)),
            values: values.collect(),
            wide: ini.is_wide(),
            in_use: false,
            id,
        })
    };
    folders.into_iter().filter_map(known).collect()
}

/// The `key = value` lines of a `mod.ini`, in order. Comments start with `;` or `#`.
struct Ini(Vec<(String, String)>);

impl Ini {
    /// Of a mod's folder. `None` if there is none.
    fn read(folder: &Path) -> Option<Self> {
        Some(Self::parse(&String::from_utf8_lossy(&std::fs::read(folder.join("mod.ini")).ok()?)))
    }
    fn parse(text: &str) -> Self {
        let lines = text.lines().map(|line| line.split([';', '#']).next().unwrap_or_default());
        let pair = |(key, value): (&str, &str)| (key.trim_ascii().into(), value.trim_ascii().into());
        Self(lines.filter_map(|line| line.split_once('=')).map(pair).collect())
    }
    fn all<'a>(&'a self, key: &'a str) -> impl DoubleEndedIterator<Item = &'a str> {
        self.0.iter().filter(move |(other, _)| other == key).map(|(_, value)| &**value)
    }
    fn last(&self, key: &str) -> Option<&str> {
        self.0.iter().rfind(|(other, _)| other == key).map(|(_, value)| &**value)
    }
    fn is_wide(&self) -> bool {
        self.last("wide").is_some_and(|value| value != "0")
    }
    fn refresh(&self) -> u32 {
        let Some(text) = self.last("refresh") else { return 1 };
        let refresh = number(text, 0);
        if refresh.is_none() {
            log::warn!("Built-in mod: refresh {text:?} is not a number");
        }
        refresh.unwrap_or(1).clamp(1, 2)
    }

    /// How the mod goes with this title. The header comes first, because a header of the user's (Project Restoration)
    /// says more than the code. The code is the same in every dump: cartridge, eShop, CIA or decrypted.
    ///
    /// A .bss size that is not a number makes the mod unfit: its patch would write past the end. The C++ throws.
    fn variant(&self, header_hash: &str, code_hash: &str) -> Option<Variant<'_>> {
        let find = |key, others, hash: &str| {
            if hash.is_empty() {
                return None;
            }
            if self.last(key) == Some(hash) {
                return Some(("code.ips", None));
            }
            self.all(others).find_map(|line| {
                let mut words = line.split_ascii_whitespace();
                let (other, ips_file) = (words.next()?, words.next()?);
                (other == hash).then(|| (if ips_file == "-" { "" } else { ips_file }, words.next()))
            })
        };
        let (ips_file, bss) =
            find("exheader", "variant", header_hash).or_else(|| find("code_hash", "code_variant", code_hash))?;
        let bss = match bss.or(self.last("bss")) {
            Some(text) => number(text, 0).or_else(|| {
                log::error!("Built-in mod: .bss size {text:?} is not a number");
                None
            })?,
            None => 0,
        };
        Some(Variant { ips_file, bss })
    }
}

struct Variant<'a> {
    /// Empty if it needs none.
    ips_file: &'a str,
    bss: u32,
}
impl Variant<'_> {
    /// Empty if there is none: not every mod changes code.
    fn read_ips(&self, folder: &Path) -> Vec<u8> {
        if self.ips_file.is_empty() {
            Vec::new()
        } else {
            std::fs::read(folder.join(self.ips_file)).unwrap_or_default()
        }
    }
}

fn sha256(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
/// Without the size of the .bss, which the mod itself raises.
fn exheader_hash(raw: &[u8]) -> String {
    let mut raw = raw.to_vec();
    if let Some(bss_size) = raw.get_mut(0x3C..0x40) {
        bss_size.fill(0);
    }
    sha256(&raw)
}

/// `std::stoul`: what comes after the number is ignored. With a base of 0 its prefix says which one it has.
fn number(text: &str, base: u32) -> Option<u32> {
    let hex = text.strip_prefix("0x").or(text.strip_prefix("0X"));
    let (digits, base) = match (hex, base) {
        (Some(hex), 0 | 16) => (hex, 16),
        (_, 0) => (text, if text.starts_with('0') { 8 } else { 10 }),
        _ => (text, base),
    };
    let end = digits.find(|digit: char| !digit.is_digit(base)).unwrap_or(digits.len());
    u64::from_str_radix(&digits[..end], base).ok().map(|number| number as u32)
}

/// `WHERE SIZE` of a `state` line.
fn parse_place(place: &str, size: &str) -> Option<Place> {
    let (address, offset) = match place.strip_prefix('[') {
        Some(rest) => {
            let (address, offset) = rest.split_once(']')?;
            let offset = offset.split_once('+').map_or(Some(0), |(_, offset)| number(offset, 16))?;
            (address, Some(offset))
        }
        None => (place, None),
    };
    let size = number(size, 10).filter(|size| matches!(size, 1 | 2 | 4))?;
    let (through_pointer, offset) = (offset.is_some(), offset.unwrap_or(0));
    Some(Place { address: number(address, 16)?, through_pointer, offset, size })
}
/// A whole `state` line, see [`ValueChange`].
fn parse_value(line: &str) -> Option<KeptValue> {
    let words: Vec<&str> = line.split_ascii_whitespace().collect();
    let ([place, size, mod_value, game_value], conditions) = words.split_first_chunk()?;
    let (conditions, []) = conditions.as_chunks::<4>() else { return None };
    let condition = |(i, [word, place, size, value]): (usize, &[&str; 4])| {
        let other = value.strip_prefix('!');
        let value = number(other.unwrap_or(value), 16)?;
        let condition = Condition { place: parse_place(place, size)?, value, equal: other.is_none() };
        (*word == if i == 0 { "when" } else { "and" }).then_some(condition)
    };
    Some(KeptValue {
        place: parse_place(place, size)?,
        when: conditions.iter().enumerate().map(condition).collect::<Option<_>>()?,
        mod_value: number(mod_value, 16)?,
        game_value: number(game_value, 16)?,
    })
}

/// The records of a patch that is not damaged, without what is around them.
fn ips_records(ips: &[u8]) -> &[u8] {
    let Some(records) = ips.strip_prefix(b"PATCH") else { return &[] };
    let mut end = 0;
    while let Some(&[a, b, c, high, low]) = records.get(end..end + 5)
        && [a, b, c] != *b"EOF"
    {
        end += match u16::from_be_bytes([high, low]) {
            0 => 8,
            len => 5 + usize::from(len),
        };
    }
    &records[..end.min(records.len())]
}
/// What is there once the patch is applied, in runs that do not touch: a record may write over an earlier one.
fn ips_bytes(ips: &[u8]) -> Vec<(usize, Vec<u8>)> {
    let mut image = Vec::new();
    let ranges = ips_ranges(ips);
    image.resize(ranges.iter().map(|(at, len)| (at + len) as usize).max().unwrap_or(0), 0);
    if apply_ips(ips, &mut image).is_none() {
        return Vec::new();
    }
    let mut ranges: Vec<_> = ranges.into_iter().map(|(at, len)| at as usize..(at + len) as usize).collect();
    ranges.retain(|range| !range.is_empty());
    ranges.sort_by_key(|range| range.start);
    ranges.dedup_by(|next, range| {
        let joins = next.start <= range.end;
        if joins {
            range.end = range.end.max(next.end);
        }
        joins
    });
    ranges.into_iter().map(|range| (range.start, image[range].to_vec())).collect()
}

#[cfg(test)]
pub(crate) mod tests;
