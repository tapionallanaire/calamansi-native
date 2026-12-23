// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf `ExternalMods.kt`. Copyright Azahar Emulator Project contributors.
//! Unit `rf-delta-external-mods`: Managed external mods: import, inspection, several at once, conflict checks.
//!
//! Mods the user imports, in `load/mods/<title>/external/<id>`. The setting `external_mods` holds the ids that are
//! on, joined by `+`, in the order of their RomFS layers.
//!
//! Each mod has a folder of its own, so it can be looked at, turned on and removed without touching the others.
//! `cal3ds_fs::ncch::ModSources` is what puts those that are on into the game. A conflict is a warning: the app asks
//! before it turns such a mod on, and the user may do it all the same.

use crate::bundled_mods::{BundledMod, Hash};
use cal3ds_common::files::{self, UserDirs, UserPath};
use cal3ds_fs::ncch::{mod_id, ranges_overlap};
use cal3ds_fs::patch::ips_ranges;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

#[cfg(test)]
mod tests;

const MOD_FILES: [&str; 8] =
    ["code.ips", "code.bps", "code.bin", "exheader.bin", "romfs.bin", "banner.bnr", "icon.bin", "logo.bcma.lz"];
const MOD_FOLDERS: [&str; 3] = ["exefs", "romfs", "romfs_ext"];
/// Names of folders that say nothing about the mod in them.
const GENERIC_NAMES: [&str; 7] = ["citra", "3ds", "azahar", "exefs", "romfs", "mod", "mods"];
/// The patch that a built-in mod has for the first version of its title.
const CODE_PATCH: &str = "code.ips";
const NAME_FILE: &str = "mod_name.txt";
/// The folder of the managed mods, beside the loose ones.
const MANAGED: &str = "external";
/// Files of a RomFS that are compared with other mods. Android takes long to list more.
const MAX_ROMFS_FILES: usize = 5000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModContent {
    /// Changes the program, by a patch or as a whole: [`ExternalMod::code`].
    pub code_patch: bool,
    pub exheader: bool,
    pub romfs: bool,
    pub romfs_ext: bool,
    /// A `.3gx` beside the other files. It is not loaded from here: plugins are in `luma/plugins` on the SD card.
    pub plugin: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeKind {
    Ips,
    Bps,
    /// `code.bin`, a whole program.
    Binary,
}

#[derive(Clone, Debug)]
pub struct ExternalMod {
    pub id: String,
    pub name: String,
    pub content: ModContent,
    pub code: Option<(CodeKind, PathBuf)>,
    /// Comparable with [`BundledMod::headers`]. `None` also if `exheader.bin` is too short.
    pub exheader_hash: Option<Hash>,
    /// `romfs.bin`, which takes the place of all RomFS folders.
    pub romfs_image: bool,
    /// What it changes in the RomFS: paths in small letters, without the endings of patches. At most 5000.
    pub romfs_files: BTreeSet<String>,
}

impl ExternalMod {
    fn read(id: String, folder: &Path) -> Self {
        let children = entries(folder);
        let exefs = find(&children, "exefs", true).map(|exefs| entries(&exefs.path)).unwrap_or_default();
        // As the loader does: a whole program, or else the first patch. The C++ app took `exefs/code.bps` for the one in
        // use only if there was no `code.ips` at all.
        let code =
            [&exefs, &children].iter().find_map(|folder| Some((CodeKind::Binary, find(folder, "code.bin", false)?)));
        let code = code.or_else(|| {
            [&exefs, &children].iter().find_map(|folder| {
                let ips = find(folder, "code.ips", false).map(|file| (CodeKind::Ips, file));
                ips.or_else(|| Some((CodeKind::Bps, find(folder, "code.bps", false)?)))
            })
        });
        let exheader = find(&children, "exheader.bin", false);
        let (romfs, romfs_ext) = (find(&children, "romfs", true), find(&children, "romfs_ext", true));
        let mut romfs_files = BTreeSet::new();
        for layer in [romfs, romfs_ext].into_iter().flatten() {
            collect_romfs_files(&layer.path, "", &mut romfs_files);
        }
        let name = find(&children, NAME_FILE, false).and_then(|file| files::read(&file.path).ok());
        let name = name.map(|name| String::from_utf8_lossy(&name).trim().to_owned()).filter(|name| !name.is_empty());
        Self {
            name: name.unwrap_or_else(|| id.clone()),
            id,
            content: ModContent {
                code_patch: code.is_some(),
                exheader: exheader.is_some(),
                romfs: romfs.is_some(),
                romfs_ext: romfs_ext.is_some(),
                plugin: children.iter().any(|child| !child.is_dir && child.name.to_lowercase().ends_with(".3gx")),
            },
            code: code.map(|(kind, file)| (kind, file.path.clone())),
            exheader_hash: exheader.and_then(|file| exheader_hash(&file.path)),
            romfs_image: find(&children, "romfs.bin", false).is_some(),
            romfs_files,
        }
    }

    /// One line on what is in it.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        parts.extend(self.code.as_ref().map(|(kind, _)| match kind {
            CodeKind::Ips => "Code patch (IPS)".to_owned(),
            CodeKind::Bps => "Code patch (BPS)".to_owned(),
            CodeKind::Binary => "Code binary".to_owned(),
        }));
        if self.content.exheader {
            parts.push("ExHeader".into());
        }
        if self.romfs_image {
            parts.push("RomFS image".into());
        } else if self.has_romfs_layer() {
            parts.push(format!("RomFS ({} files)", self.romfs_files.len()));
        }
        if parts.is_empty() { "Mod files".into() } else { parts.join(" \u{b7} ") }
    }

    fn has_romfs_layer(&self) -> bool {
        self.content.romfs || self.content.romfs_ext
    }
    fn ips(&self) -> Option<Vec<u8>> {
        self.code.as_ref().filter(|(kind, _)| *kind == CodeKind::Ips).and_then(|(_, path)| files::read(path).ok())
    }
}

/// Of the start of an `exheader.bin`, with a .bss size of 0: that size differs between mods that are otherwise alike.
fn exheader_hash(path: &Path) -> Option<Hash> {
    const BSS_SIZE: usize = 0x3C;
    let mut raw = [0; 0x800];
    files::open_random(path).ok()?.read_exact_at(0, &mut raw).ok()?;
    raw[BSS_SIZE..][..4].fill(0);
    Some(Sha256::digest(raw).into())
}

struct Entry {
    name: String,
    path: PathBuf,
    is_dir: bool,
}
/// What is in a folder. One that cannot be read is empty.
fn entries(folder: &Path) -> Vec<Entry> {
    let names = files::list(folder).unwrap_or_default().into_iter();
    names
        .map(|name| {
            let path = folder.join(&name);
            Entry { is_dir: files::is_dir(&path), name, path }
        })
        .collect()
}
/// Android's shared storage takes `A` and `a` for one name.
fn find<'a>(entries: &'a [Entry], name: &str, is_dir: bool) -> Option<&'a Entry> {
    entries.iter().find(|entry| entry.is_dir == is_dir && entry.name.eq_ignore_ascii_case(name))
}
fn is_one_of(names: &[&str], name: &str) -> bool {
    names.iter().any(|known| known.eq_ignore_ascii_case(name))
}

fn collect_romfs_files(folder: &Path, prefix: &str, out: &mut BTreeSet<String>) {
    if out.len() >= MAX_ROMFS_FILES {
        return;
    }
    for entry in entries(folder) {
        if out.len() >= MAX_ROMFS_FILES {
            return;
        }
        if entry.is_dir {
            collect_romfs_files(&entry.path, &format!("{prefix}{}/", entry.name), out);
            continue;
        }
        // A patch for a file, or the mark that removes it, meets another mod's version of that file.
        let mut name = &*entry.name;
        for ending in [".ips", ".bps", ".stub"] {
            name = name.strip_suffix(ending).unwrap_or(name);
        }
        out.insert(format!("{prefix}{name}").to_lowercase());
    }
}

fn title_folder_name(title_id: u64) -> String {
    format!("{:016X}", mod_id(title_id))
}
fn title_folder(dirs: &UserDirs, title_id: u64) -> PathBuf {
    dirs.path(UserPath::LoadDir).join("mods").join(title_folder_name(title_id))
}
fn managed_folder(dirs: &UserDirs, title_id: u64) -> PathBuf {
    title_folder(dirs, title_id).join(MANAGED)
}

/// Whether there are mods right in `load/mods/<title>`. They stay on whatever the setting says.
pub fn has_loose_mods(dirs: &UserDirs, title_id: u64) -> bool {
    let known = |entry: Entry| is_one_of(if entry.is_dir { &MOD_FOLDERS } else { &MOD_FILES }, &entry.name);
    entries(&title_folder(dirs, title_id)).into_iter().any(known)
}

/// All of a title, by name.
pub fn list(dirs: &UserDirs, title_id: u64) -> Vec<ExternalMod> {
    let folders = entries(&managed_folder(dirs, title_id)).into_iter().filter(|entry| entry.is_dir);
    let mut mods: Vec<_> = folders.map(|entry| ExternalMod::read(entry.name, &entry.path)).collect();
    mods.sort_by_cached_key(|m| (m.name.to_lowercase(), m.id.clone()));
    mods
}

/// The ids in a value of `external_mods`, each once.
pub fn enabled_ids(external_mods: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for id in external_mods.split('+').filter(|id| !id.is_empty()) {
        if !ids.iter().any(|known| known == id) {
            ids.push(id.into());
        }
    }
    ids
}
/// The value of `external_mods` for these ids, in their order; empty if none is left. A folder that the user made by hand
/// can have a name that the setting cannot hold or the loader refuses. That one is left out.
pub fn join_ids(ids: &[String]) -> String {
    let usable = |id: &&String| {
        let usable = !id.contains(['+', '/', '\\']) && !id.contains("..");
        if !usable {
            log::warn!("the mod {id:?} needs another folder name to be turned on");
        }
        usable
    };
    enabled_ids(&ids.iter().filter(usable).map(|id| &**id).collect::<Vec<_>>().join("+")).join("+")
}

/// Takes a mod folder, a folder named after the title, `luma/titles/<title>`, or one folder around any of these.
/// Refuses paths that lead out of the source.
///
/// `from` is copied and stays as it is. The texts of the errors are for the user. The new mod is not on yet.
pub fn import(dirs: &UserDirs, title_id: u64, from: &Path) -> io::Result<ExternalMod> {
    // The mark of a host path, see `files::storage`. The checks below ask the host themselves.
    #[cfg(target_os = "android")]
    let from = from.to_str().and_then(|from| from.strip_prefix('!')).map_or(from, Path::new);
    if !files::is_dir(from) {
        return Err(io::Error::new(io::ErrorKind::NotADirectory, "Could not open the selected folder."));
    }
    let title = title_folder_name(title_id);
    let source = content_folder(from, &title).ok_or_else(|| {
        let text = "No mod files found in this folder. Pick a folder containing code.ips, code.bps, exheader.bin, \
                    exefs/, or romfs/.";
        io::Error::new(io::ErrorKind::NotFound, text)
    })?;
    let copy_failed = |error: io::Error| {
        log::error!("could not import {}: {error}", source.display());
        io::Error::new(error.kind(), format!("Failed to copy mod files: {error}"))
    };
    if source.ancestors().take_while(|path| *path != from).any(is_link) {
        return Err(copy_failed(io::Error::new(io::ErrorKind::InvalidData, "the folder of the mod is a link")));
    }
    // All of it before the first copy: the source may be a folder around the one that is written.
    let mut plan = Vec::new();
    plan_copy(&source, Path::new(""), &mut plan).map_err(copy_failed)?;

    let managed = managed_folder(dirs, title_id);
    let name = display_name(from, &title);
    let id = unused_id(&managed, &name);
    let target = managed.join(&id);
    files::create_dir_all(&target).map_err(|error| {
        log::error!("could not create {}: {error}", target.display());
        io::Error::new(error.kind(), "Could not access the mods folder.")
    })?;
    let copied = plan.iter().try_for_each(|(from, place, is_dir)| {
        let to = target.join(place);
        if *is_dir { files::create_dir_all(&to) } else { files::copy(from, &to) }
    });
    if let Err(error) = copied.and_then(|()| files::write_atomic(&target.join(NAME_FILE), name.as_bytes())) {
        // Half a mod would be offered in the list.
        if let Err(error) = files::delete_dir_all(&target) {
            log::error!("{} is left over: {error}", target.display());
        }
        return Err(copy_failed(error));
    }
    Ok(ExternalMod::read(id, &target))
}

/// Deletes the copy that [`import`] made. The caller takes the id out of the setting.
pub fn remove(dirs: &UserDirs, title_id: u64, id: &str) -> io::Result<()> {
    if !is_file_name(id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not the id of a mod"));
    }
    files::delete_dir_all(&managed_folder(dirs, title_id).join(id))
}

/// Whether this names something right in a folder: no path, no `..`, no drive. Windows drops points and spaces at the end,
/// so a name of nothing else could be the folder itself or the one around it.
fn is_file_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    let is_empty = name.trim_end_matches([' ', '.']).is_empty();
    !is_empty
        && !name.contains(['/', '\\'])
        && matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None))
}

/// A path that is not the host's is none.
fn is_link(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|data| data.is_symlink())
}

/// Whether a mod may start here. An empty folder does not count.
fn has_mod_content(folder: &Path) -> bool {
    entries(folder).iter().any(|entry| {
        if entry.is_dir {
            is_one_of(&MOD_FOLDERS, &entry.name) && files::list(&entry.path).is_ok_and(|names| !names.is_empty())
        } else {
            is_one_of(&MOD_FILES, &entry.name)
        }
    })
}

/// The folder of the mod in the one that the user picked.
fn content_folder(picked: &Path, title: &str) -> Option<PathBuf> {
    if has_mod_content(picked) {
        return Some(picked.into());
    }
    let children = entries(picked);
    let below = |children: &[Entry]| {
        find(children, title, true).filter(|entry| has_mod_content(&entry.path)).map(|entry| entry.path.clone())
    };
    let luma = || {
        let luma = entries(&find(&children, "luma", true)?.path);
        below(&entries(&find(&luma, "titles", true)?.path))
    };
    below(&children).or_else(luma).or_else(|| match &*children {
        [only] if only.is_dir && has_mod_content(&only.path) => Some(only.path.clone()),
        _ => None,
    })
}

/// Everything below `folder`, folders before what is in them: where it is, its place in the mod, and whether it is a
/// folder.
fn plan_copy(folder: &Path, place: &Path, plan: &mut Vec<(PathBuf, PathBuf, bool)>) -> io::Result<()> {
    /// No mod goes this deep. A storage provider that takes a folder for the one around it would never end.
    const MAX_DEPTH: usize = 64;
    let refused = |name: &str, why| io::Error::new(io::ErrorKind::InvalidData, format!("{name:?} {why}"));
    if place.components().count() > MAX_DEPTH {
        return Err(refused(&place.to_string_lossy(), "is too deep"));
    }
    for name in files::list(folder)? {
        // Android's storage providers are other apps, and give any name they like.
        if !is_file_name(&name) {
            return Err(refused(&name, "is not a file name"));
        }
        let (from, place) = (folder.join(&name), place.join(&name));
        // It could lead to files that are not the mod's, or back to a folder around it.
        if is_link(&from) {
            return Err(refused(&name, "is a link"));
        }
        let is_dir = files::is_dir(&from);
        // The user may pick `load/mods/<title>` itself to manage its loose mods. The managed ones are not part of them.
        if is_dir && place == Path::new(MANAGED) {
            continue;
        }
        plan.push((from.clone(), place.clone(), is_dir));
        if is_dir {
            plan_copy(&from, &place, plan)?;
        }
    }
    Ok(())
}

/// The names of the folders down to this one, as far as the path tells.
fn folder_names(path: &Path) -> Vec<String> {
    match path.to_str().filter(|path| path.starts_with("content://")) {
        // `content://<app>/tree/primary%3ADownload%2Fsome%20mod`: the volume, then the path on it.
        Some(uri) => {
            let id = percent_decoded(uri.trim_end_matches('/').rsplit('/').next().unwrap_or_default());
            let on_volume = id.split_once(':').map_or(&*id, |(_, path)| path);
            on_volume.split('/').filter(|name| !name.is_empty()).map(str::to_owned).collect()
        }
        None => {
            let volume = ["/storage/emulated/0", "/sdcard"].iter().find_map(|top| path.strip_prefix(top).ok());
            let names = volume.unwrap_or(path).components().filter(|part| matches!(part, Component::Normal(_)));
            names.map(|name| name.as_os_str().to_string_lossy().into_owned()).collect()
        }
    }
}
fn percent_decoded(text: &str) -> String {
    let (mut out, mut rest) = (Vec::new(), text.as_bytes());
    while let [byte, tail @ ..] = rest {
        let digits = tail.get(..2).filter(|digits| *byte == b'%' && digits.iter().all(u8::is_ascii_hexdigit));
        let code = digits.and_then(|digits| u8::from_str_radix(str::from_utf8(digits).ok()?, 16).ok());
        out.push(code.unwrap_or(*byte));
        rest = if code.is_some() { &tail[2..] } else { tail };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The name of the folder, with the one around it if it says nothing: `v110 (citra)`.
fn display_name(picked: &Path, title: &str) -> String {
    let names = folder_names(picked);
    let name = names.last().map(|name| name.trim()).unwrap_or_default();
    let is_title = name.eq_ignore_ascii_case(title);
    if (is_title || is_one_of(&GENERIC_NAMES, name))
        && let [.., around, _] = &*names
        && !is_one_of(&["Download", "Downloads", "Documents"], around)
    {
        return if is_title { around.clone() } else { format!("{around} ({name})") };
    }
    if name.is_empty() { "External Mod".into() } else { name.into() }
}

/// A folder name for a mod that is not in use. It has no `+`, which divides the ids in the setting.
fn unused_id(managed: &Path, name: &str) -> String {
    let allowed = |c: char| if c.is_ascii_alphanumeric() || "._ -".contains(c) { c } else { '_' };
    // The loader refuses ids with `..`; the C++ app made such ids, and then the mod did nothing. Windows and Android's
    // shared storage drop spaces and points at the end.
    let id: String = name.chars().map(allowed).collect::<String>().replace("..", "__").chars().take(64).collect();
    let id = id.trim_start().trim_end_matches([' ', '.']);
    let id = if id.is_empty() { "mod" } else { id };
    let numbered = (2..).map(|number| format!("{id}_{number}"));
    std::iter::once(id.to_owned()).chain(numbered).find(|id| !files::exists(&managed.join(id))).unwrap_or_default()
}

/// Why two mods do not go together. [`fmt::Display`] has the text for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    ExHeaders,
    /// Two patches write the same bytes.
    CodeOverlap,
    /// One of them has a BPS patch, which is for the unchanged program, or a whole program.
    CodeBinary,
    RomFsImages,
    RomFsImageOverLayer,
    RomFsFiles {
        count: usize,
        /// One of them.
        example: String,
    },
    /// This built-in mod does not know the extended header of the other mod.
    BuiltInExHeader(String),
    /// The other mod changes the program under this built-in one.
    BuiltInCodeBinary(String),
}
impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::ExHeaders => f.write_str("Both mods include exheader.bin; only one can be loaded."),
            Self::CodeOverlap => f.write_str("Both mods patch overlapping parts of the game's code."),
            Self::CodeBinary => {
                f.write_str("Both mods modify the game executable (code.bps / code.bin) and cannot be combined safely.")
            }
            Self::RomFsImages => f.write_str("Both mods replace the entire RomFS (romfs.bin); only one can be loaded."),
            Self::RomFsImageOverLayer => {
                f.write_str("A full romfs.bin overrides LayeredFS (romfs/) files from the other mod.")
            }
            Self::RomFsFiles { count, example } => {
                write!(f, "Both mods modify {count} of the same RomFS file(s) (e.g. {example}).")
            }
            Self::BuiltInExHeader(name) => {
                write!(f, "{name} does not support this mod's exheader.bin and will be skipped at boot.")
            }
            Self::BuiltInCodeBinary(name) => {
                write!(f, "This mod replaces or BPS-patches the game executable and may break {name}.")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// The name of the mod that is on already.
    pub other: String,
    pub reason: Reason,
}

/// Pairs of ids that do not go together, among these: any [`Reason`] counts.
pub fn conflicts(dirs: &UserDirs, title_id: u64, enabled: &[String]) -> Vec<(String, String)> {
    let mods = list(dirs, title_id);
    let enabled: Vec<_> = enabled.iter().filter_map(|id| mods.iter().find(|m| m.id == *id)).collect();
    let mut pairs = Vec::new();
    for (i, a) in enabled.iter().enumerate() {
        for b in &enabled[i + 1..] {
            if a.id != b.id && !between(a, b).is_empty() {
                pairs.push((a.id.clone(), b.id.clone()));
            }
        }
    }
    pairs
}

/// What speaks against turning `candidate` on beside the mods that are on.
pub fn conflicts_of(candidate: &ExternalMod, enabled: &[ExternalMod], built_in: &[BundledMod]) -> Vec<Conflict> {
    let external = enabled.iter().filter(|other| other.id != candidate.id).flat_map(|other| {
        between(candidate, other).into_iter().map(|reason| Conflict { other: other.name.clone(), reason })
    });
    let built_in = built_in
        .iter()
        .filter_map(|other| Some(Conflict { other: other.name.clone(), reason: with_built_in(other, candidate)? }));
    external.chain(built_in).collect()
}

/// The same for a built-in mod. `built_in` are the others that stay on, so without the frame-rate mod that a new one
/// replaces.
pub fn conflicts_of_built_in(
    candidate: &BundledMod,
    built_in: &[BundledMod],
    enabled: &[ExternalMod],
) -> Vec<Conflict> {
    let external = enabled
        .iter()
        .filter_map(|other| Some(Conflict { other: other.name.clone(), reason: with_built_in(candidate, other)? }));
    let patch = candidate.patch(CODE_PATCH);
    let built_in =
        built_in.iter().filter(|other| other.id != candidate.id && overlap(&patch, &other.patch(CODE_PATCH)));
    external.chain(built_in.map(|other| Conflict { other: other.name.clone(), reason: Reason::CodeOverlap })).collect()
}

/// Whether two IPS patches write the same bytes. One that is missing or damaged writes nothing.
fn overlap(a: &Option<Vec<u8>>, b: &Option<Vec<u8>>) -> bool {
    let ranges = |patch: &Option<Vec<u8>>| {
        let mut ranges = patch.as_deref().map(ips_ranges).unwrap_or_default();
        ranges.retain(|&(_, len)| len != 0);
        ranges
    };
    ranges_overlap(&ranges(a), &ranges(b))
}

fn between(a: &ExternalMod, b: &ExternalMod) -> Vec<Reason> {
    let mut reasons = Vec::new();
    if a.content.exheader && b.content.exheader {
        reasons.push(Reason::ExHeaders);
    }
    match (&a.code, &b.code) {
        (Some((CodeKind::Ips, _)), Some((CodeKind::Ips, _))) => {
            if overlap(&a.ips(), &b.ips()) {
                reasons.push(Reason::CodeOverlap);
            }
        }
        (Some(_), Some(_)) => reasons.push(Reason::CodeBinary),
        _ => {}
    }
    if a.romfs_image && b.romfs_image {
        reasons.push(Reason::RomFsImages);
    } else if a.romfs_image && b.has_romfs_layer() || b.romfs_image && a.has_romfs_layer() {
        reasons.push(Reason::RomFsImageOverLayer);
    } else {
        let mut shared = a.romfs_files.intersection(&b.romfs_files);
        if let Some(example) = shared.next() {
            reasons.push(Reason::RomFsFiles { count: 1 + shared.count(), example: example.clone() });
        }
    }
    reasons
}

fn with_built_in(built_in: &BundledMod, external: &ExternalMod) -> Option<Reason> {
    let overlaps = |file: &str| overlap(&built_in.patch(file), &external.ips()).then_some(Reason::CodeOverlap);
    if external.content.exheader && !built_in.headers.is_empty() {
        // With a header it knows it brings a patch made for that mod, so a BPS patch or a whole program is fine
        // (Project Restoration with 60 FPS).
        return match external.exheader_hash.and_then(|hash| built_in.headers.get(&hash)) {
            None => Some(Reason::BuiltInExHeader(built_in.name.clone())),
            Some(file) => overlaps(file),
        };
    }
    let patches_code = built_in.headers.values().any(|file| !file.is_empty()) && built_in.patch(CODE_PATCH).is_some();
    match external.code.as_ref()?.0 {
        _ if !patches_code => None,
        CodeKind::Ips => overlaps(CODE_PATCH),
        CodeKind::Bps | CodeKind::Binary => Some(Reason::BuiltInCodeBinary(built_in.name.clone())),
    }
}
