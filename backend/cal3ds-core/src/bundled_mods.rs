// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf `BundledMods.kt`. Copyright Azahar Emulator Project contributors.
//! Unit `rf-delta-bundled-mods`: Built-in game mods (60/120 FPS, 16:9, wide fade, free camera, no-LOD): assets, matching, conflict rules, save-state fix-up.
//!
//! The mods that come with the app: which there are for a title, and whether they go together.
//! `cal3ds_hle::bundled_mods` applies them. The folder holds `<title>/<id>/mod.ini` and, for most, `code.ips`.
//!
//! They are in the program, and [`install`] writes them to where the other functions and the loader read them. Who made
//! them, and which of the C++ app are missing, is in `bundled_mods/NOTICE.txt`.
//!
//! The setting `fps_mod` of a title names those in use by their folders, joined by `+` ("fps60+freecam"): at most one
//! frame-rate mod, and any add-ons.

use cal3ds_fs::ncch::{mod_id, ranges_overlap};
use cal3ds_fs::patch::ips_ranges;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

mod files;
#[cfg(test)]
mod tests;

/// By the name of the folder.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Kind {
    Fps30,
    Fps60,
    Fps120,
    Wide,
    WideFade,
    FreeCamera,
    NoLod,
    /// A mod that was not there when this was written. The other fields say what it does.
    Other,
}

impl Kind {
    fn of(id: &str) -> Self {
        match id {
            "fps30" => Self::Fps30,
            "fps60" => Self::Fps60,
            "fps120" => Self::Fps120,
            "wide169" => Self::Wide,
            "widefade" => Self::WideFade,
            "freecam" => Self::FreeCamera,
            "nolod" => Self::NoLod,
            _ => Self::Other,
        }
    }
}

/// SHA-256.
pub type Hash = [u8; 32];

#[derive(Clone, Debug)]
pub struct BundledMod {
    pub kind: Kind,
    /// The name of the folder: what `fps_mod` holds.
    pub id: String,
    pub name: String,
    /// The frame rate it gives.
    pub fps: u32,
    /// Refreshes per 60 Hz frame of the console it needs.
    pub refresh_multiplier: u32,
    /// The release of the title it is for. Empty if the mod does not say.
    pub version: String,
    pub description: String,
    /// Whose work or research it builds on, to be shown with it.
    pub credit: String,
    /// Goes with or without a frame-rate mod. Those that are none are frame-rate mods, of which a title has one at a time.
    pub addon: bool,
    /// Comes and goes with the setting `wide_top_screen`.
    pub wide: bool,
    /// Code hashes it is for.
    pub builds: Vec<Hash>,
    /// The extended headers it is for, hashed with a .bss size of 0, and the patch for each, see [`Self::patch`]. The
    /// name is empty if that one needs none.
    pub headers: BTreeMap<Hash, String>,
    folder: PathBuf,
}

impl BundledMod {
    fn read(folder: PathBuf, id: &str) -> Option<Self> {
        let text = fs::read(folder.join("mod.ini")).ok()?;
        let text = String::from_utf8_lossy(&text);
        let mut values = BTreeMap::new();
        let (mut builds, mut headers) = (Vec::new(), BTreeMap::new());
        for line in text.lines() {
            let line = line.split([';', '#']).next().unwrap_or_default();
            let Some((key, value)) = line.split_once('=').map(|(key, value)| (key.trim(), value.trim())) else {
                continue;
            };
            let mut words = value.split_whitespace();
            match (key, words.next().and_then(parse_hash), words.next()) {
                ("variant", Some(hash), Some(file)) => {
                    headers.insert(hash, if file == "-" { String::new() } else { file.into() });
                }
                ("code_variant", Some(hash), Some(_)) => builds.push(hash),
                ("variant" | "code_variant", ..) => {}
                _ => {
                    values.insert(key, value);
                }
            }
        }
        if let Some(hash) = values.get("exheader").copied().and_then(parse_hash) {
            headers.entry(hash).or_insert_with(|| CODE_PATCH.into());
        }
        builds.splice(0..0, values.get("code_hash").copied().and_then(parse_hash));
        let number = |key| values.get(key).and_then(|value| value.parse::<u32>().ok());
        let text = |key| values.get(key).copied().unwrap_or_default().to_owned();
        let flag = |key| values.get(key).is_some_and(|&value| value != "0");
        Some(Self {
            kind: Kind::of(id),
            id: id.into(),
            name: values.get("name").copied().unwrap_or(id).into(),
            fps: number("fps").unwrap_or(60),
            refresh_multiplier: number("refresh").unwrap_or(1).clamp(1, 2),
            version: text("version"),
            description: text("description"),
            credit: text("credit"),
            addon: flag("addon"),
            wide: flag("wide"),
            builds,
            headers,
            folder,
        })
    }

    /// One of its IPS files. `None` if it has no such file, or the name is empty.
    pub fn patch(&self, file: &str) -> Option<Vec<u8>> {
        if file.is_empty() { None } else { fs::read(self.folder.join(file)).ok() }
    }
}

/// The patch for the first of the headers and builds a mod is for.
const CODE_PATCH: &str = "code.ips";

fn parse_hash(text: &str) -> Option<Hash> {
    let mut hash = Hash::default();
    if text.len() != 64 || !text.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    for (i, byte) in hash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..][..2], 16).ok()?;
    }
    Some(hash)
}

/// Writes the mods below `files_dir`, the app's own storage, and returns their folder, which is the `root` of the other
/// functions and `OpenRequest::bundled_mods`. To be called when the app starts.
///
/// Does nothing if they are there already. The C++ app asks for its version and the time of its installation, because a
/// build put over another with the same version brings its own mods. Here the stamp is a hash of the mods themselves.
pub fn install(files_dir: &Path) -> PathBuf {
    let root = files_dir.join("bundled_mods");
    if let Err(error) = unpack(&root, files::FILES) {
        log::error!("Could not unpack the built-in mods: {error}");
    }
    root
}

fn unpack(root: &Path, files: &[(&str, &[u8])]) -> io::Result<()> {
    let mut stamp = Sha256::new();
    for (name, data) in files {
        stamp.update((name.len() as u64).to_le_bytes());
        stamp.update(name);
        stamp.update((data.len() as u64).to_le_bytes());
        stamp.update(data);
    }
    let stamp = format!("{:x}", stamp.finalize());
    let stamp_file = root.join(".version");
    if fs::read(&stamp_file).is_ok_and(|old| old == stamp.as_bytes()) {
        return Ok(());
    }
    match fs::remove_dir_all(root) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    fs::create_dir_all(root)?;
    for (name, data) in files {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap_or(root))?;
        fs::write(path, data)?;
    }
    // Last, so that a stop half way is made good at the next start.
    fs::write(stamp_file, stamp)
}

fn title_folder(root: &Path, title_id: u64) -> PathBuf {
    root.join(format!("{:016X}", mod_id(title_id)))
}

/// The mods there are for a title, slowest frame rate first.
pub fn list(root: &Path, title_id: u64) -> Vec<BundledMod> {
    let Ok(entries) = fs::read_dir(title_folder(root, title_id)) else { return Vec::new() };
    let read = |entry: fs::DirEntry| BundledMod::read(entry.path(), entry.file_name().to_str()?);
    let mut mods: Vec<_> = entries.flatten().filter_map(read).collect();
    mods.sort_by(|a, b| (a.fps, &a.id).cmp(&(b.fps, &b.id)));
    mods
}

/// Those that a value of `fps_mod` names, in its order. The app sets the display to 60 Hz times the largest
/// `refresh_multiplier` of them: a 120 Hz screen left at 60 Hz shows only every other picture.
pub fn chosen(root: &Path, title_id: u64, fps_mod: &str) -> Vec<BundledMod> {
    let folder = title_folder(root, title_id);
    let ids = fps_mod.split('+').filter(|id| !id.is_empty());
    ids.filter_map(|id| BundledMod::read(folder.join(id), id)).collect()
}

/// Mods that cannot run together, among the chosen ones: two frame-rate mods, or two that patch the same code.
pub fn conflicts(mods: &[BundledMod]) -> Vec<(Kind, Kind)> {
    let ranges: Vec<_> = mods.iter().map(|m| ips_ranges(&m.patch(CODE_PATCH).unwrap_or_default())).collect();
    let mut conflicts = Vec::new();
    for (i, a) in mods.iter().enumerate() {
        for (j, b) in mods.iter().enumerate().skip(i + 1) {
            if a.id != b.id && (!a.addon && !b.addon || ranges_overlap(&ranges[i], &ranges[j])) {
                conflicts.push((a.kind, b.kind));
            }
        }
    }
    conflicts
}

/// Keeps the 16:9 companions of a title in step with its own `wide_top_screen`: they are in its own `fps_mod` if that is
/// on. If the title has no such setting of its own they are not, and it follows the global one when it starts.
///
/// `mods` are all of the title. `fps_mod` and `wide_top_screen` are what the title has for itself, `None` if it follows
/// the global settings. Returns its new `fps_mod`, `None` to take it out. To be called when its settings are saved.
pub fn sync_wide_mods(mods: &[BundledMod], fps_mod: Option<&str>, wide_top_screen: Option<bool>) -> Option<String> {
    if !mods.iter().any(|m| m.wide) {
        return fps_mod.map(str::to_owned);
    }
    let named = || fps_mod.unwrap_or_default().split('+').filter_map(|id| mods.iter().find(|m| m.id == id));
    let mut addons: BTreeSet<&str> = named().filter(|m| m.addon && !m.wide).map(|m| &*m.id).collect();
    if wide_top_screen == Some(true) {
        addons.extend(mods.iter().filter(|m| m.wide).map(|m| &*m.id));
    }
    let frame_rate = named().find(|m| !m.addon).map(|m| &*m.id);
    let ids: Vec<&str> = frame_rate.into_iter().chain(addons).collect();
    (!ids.is_empty()).then(|| ids.join("+"))
}

/// Whether a screen with these modes (in Hz) shows what a mod with a `refresh_multiplier` of 2 does.
pub fn screen_does_120_hz(refresh_rates: &[f32]) -> bool {
    refresh_rates.iter().any(|&rate| rate >= 119.0)
}
