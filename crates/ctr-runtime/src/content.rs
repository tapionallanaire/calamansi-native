//! What a player adds to a game: its update, its DLC, and what makes a copy of it a ROM hack.
//!
//! `<data_dir>/content/<TID>/content.json` says which CIAs. They are read where the player keeps them; one that is
//! encrypted is decrypted once, with the player's own `aes_keys.txt`, into that folder. Mods are not listed there: the
//! engine reads them from `<data_dir>/mods/<TID>` (`zakuro_core::mods`), and here they only count for what is compiled.

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use zakuro_core::recompile_changes::{is_module, Changes};
use zakuro_fs::{Cia, Dlc, RomImage, TitleKind, Update};

const UPDATE_HIGH: u64 = 0x0004_000E;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Content {
    pub update: Option<Added>,
    pub dlc: Vec<Added>,
    pub hack: Option<Hack>,
}

/// An update's or DLC's CIA.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Added {
    pub path: PathBuf,
    /// The name of the file the player picked.
    pub name: String,
    pub title_id: u64,
    pub version: u16,
    pub version_name: String,
    /// The exheader's remaster version of an update, which our overrides and enhancements for one go by.
    #[serde(default)]
    pub remaster: u16,
    /// The contents of the DLC this file holds.
    #[serde(default)]
    pub contents: Vec<u16>,
}

/// A copy of a game a mod turns into another one, with its own data folder.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hack {
    pub name: String,
    /// Runs as the first 3DS, for a hack that breaks on the New one.
    pub old3ds: bool,
    /// The update (remaster version) it is made for: any when none, 0 for the game without one.
    pub needs_update: Option<u16>,
}

/// What a game runs with, checked.
#[derive(Debug, Default)]
pub struct Laid {
    pub update: Option<PathBuf>,
    pub remaster: Option<u16>,
    pub dlc: Vec<PathBuf>,
    pub hack: Option<Hack>,
    /// Names the update and mods that change the code, empty when nothing does.
    pub identity: String,
}

pub fn dir(data_dir: &Path, title_id: u64) -> PathBuf {
    data_dir.join("content").join(format!("{title_id:016X}"))
}

pub fn load(data_dir: &Path, title_id: u64) -> Result<Content> {
    let path = dir(data_dir, title_id).join("content.json");
    match fs::read(&path) {
        Ok(raw) => serde_json::from_slice(&raw).with_context(|| format!("{} is damaged", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Content::default()),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

fn save(data_dir: &Path, title_id: u64, content: &Content) -> Result<()> {
    let dir = dir(data_dir, title_id);
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let partial = dir.join("content.json.partial");
    fs::write(&partial, serde_json::to_vec_pretty(content)?).with_context(|| format!("write {}", partial.display()))?;
    fs::File::open(&partial).and_then(|file| file.sync_all()).ok();
    fs::rename(&partial, dir.join("content.json")).context("save the list of the game's update and DLC")
}

/// Adds the update or DLC at `file` to a game. A copy the caller left in the game's content folder is taken over.
pub fn add(data_dir: &Path, title_id: u64, file: &Path, name: &str, keys: Option<&Path>) -> Result<Content> {
    let mut content = load(data_dir, title_id)?;
    let picked = {
        let image = RomImage::open(file).with_context(|| format!("open {name}"))?;
        if !Cia::detect(image.data()) {
            bail!("{name} is not a .cia file; updates and DLC come as .cia files");
        }
        Cia::read(image.data()).with_context(|| format!("{name} can't be read"))?
    };
    let kind = picked.kind();
    match kind {
        TitleKind::Update if picked.title_id == UPDATE_HIGH << 32 | title_id & 0xFFFF_FFFF => {}
        TitleKind::Dlc if zakuro_core::loader::is_dlc_of(picked.title_id, title_id) => {}
        TitleKind::Update | TitleKind::Dlc => bail!(
            "{name} is for another game or another region ({:016X}), this game is {title_id:016X}",
            picked.title_id
        ),
        _ => bail!("{name} is a game, not an update or DLC"),
    }
    let folder = dir(data_dir, title_id);
    fs::create_dir_all(&folder).with_context(|| format!("create {}", folder.display()))?;
    let ours = file.parent().is_some_and(|parent| parent == folder);
    let kept = folder.join(format!("{:016X}-v{}-{}.cia", picked.title_id, picked.version, contents_tag(&picked)));
    let path = if recomp3ds::decrypt::encrypted_cia(file).map_err(|e| anyhow!("{name}: {e}"))? {
        decrypt(file, &kept, name, keys)?;
        if ours {
            let _ = fs::remove_file(file);
        }
        kept
    } else if ours {
        fs::rename(file, &kept).context("keep the file")?;
        kept
    } else {
        file.to_path_buf()
    };
    let old: Vec<PathBuf> = files(&content).cloned().collect();
    let added = check(&path, kind).map(|(remaster, contents)| Added {
        path: path.clone(),
        name: name.to_owned(),
        title_id: picked.title_id,
        version: picked.version,
        version_name: zakuro_fs::version_name(picked.version),
        remaster,
        contents,
    });
    let added = match added {
        Ok(added) => added,
        Err(e) => {
            if path.starts_with(&folder) && !old.contains(&path) {
                let _ = fs::remove_file(&path);
            }
            return Err(e.context(format!("{name} can't be used")));
        }
    };
    if kind == TitleKind::Update {
        content.update = Some(added);
    } else {
        // the same contents again replace the file they came from
        content.dlc.retain(|dlc| dlc.path != added.path && dlc.contents != added.contents);
        content.dlc.push(added);
    }
    save(data_dir, title_id, &content)?;
    drop_unlisted(&folder, &old, &content);
    Ok(content)
}

/// Takes the update (`index` none) or a DLC file off a game.
pub fn remove(data_dir: &Path, title_id: u64, index: Option<usize>) -> Result<Content> {
    let mut content = load(data_dir, title_id)?;
    let old: Vec<PathBuf> = files(&content).cloned().collect();
    match index {
        None => content.update = None,
        Some(i) if i < content.dlc.len() => drop(content.dlc.remove(i)),
        Some(_) => bail!("that DLC is no longer listed"),
    }
    save(data_dir, title_id, &content)?;
    drop_unlisted(&dir(data_dir, title_id), &old, &content);
    Ok(content)
}

/// Makes the game whose data is in `data_dir` a ROM hack.
pub fn set_hack(data_dir: &Path, title_id: u64, hack: Hack) -> Result<Content> {
    let mut content = load(data_dir, title_id)?;
    content.hack = Some(hack);
    save(data_dir, title_id, &content)?;
    Ok(content)
}

/// The file to play for a game's `.cia`: itself, or its decrypted copy at `kept`.
pub fn game_file(file: &Path, kept: &Path, keys: Option<&Path>) -> Result<PathBuf> {
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let cia = { Cia::read(RomImage::open(file)?.data())? };
    if cia.kind() != TitleKind::Game {
        bail!("{name} is an update or DLC: add it from its game's page");
    }
    if !recomp3ds::decrypt::encrypted_cia(file).map_err(|e| anyhow!("{name}: {e}"))? {
        return Ok(file.to_path_buf());
    }
    // decrypted before, from this very file
    let made = |path: &Path| fs::metadata(path).and_then(|m| Ok((m.len(), m.modified()?)));
    if let (Ok((size, from)), Ok((kept_size, to))) = (made(file), made(kept)) {
        let same = RomImage::open(kept).ok().and_then(|image| Cia::read(image.data()).ok()).is_some_and(|k| k.title_id == cia.title_id);
        if size == kept_size && to >= from && same {
            return Ok(kept.to_path_buf());
        }
    }
    if let Some(parent) = kept.parent() {
        fs::create_dir_all(parent)?;
    }
    decrypt(file, kept, &name, keys)?;
    Ok(kept.to_path_buf())
}

fn decrypt(file: &Path, kept: &Path, name: &str, keys: Option<&Path>) -> Result<()> {
    let Some(keys) = keys.filter(|path| path.is_file()) else {
        bail!("{name} is encrypted: add the aes_keys.txt dumped from your own console first, or use a decrypted file");
    };
    let keys = recomp3ds::decrypt::load_keys(keys).map_err(|e| anyhow!(e))?;
    let partial = kept.with_extension("cia.partial");
    let done = recomp3ds::decrypt::cia(file, &partial, &keys)
        .map_err(|e| anyhow!("{name} could not be decrypted: {e}"))
        .and_then(|()| fs::rename(&partial, kept).context("keep the decrypted file"));
    if done.is_err() {
        let _ = fs::remove_file(&partial);
    }
    done
}

fn files(content: &Content) -> impl Iterator<Item = &PathBuf> {
    content.update.iter().chain(&content.dlc).map(|added| &added.path)
}

/// Deletes copies of ours no longer listed; never the player's own files.
fn drop_unlisted(folder: &Path, old: &[PathBuf], content: &Content) {
    for path in old.iter().filter(|path| path.starts_with(folder) && !files(content).any(|kept| kept == *path)) {
        let _ = fs::remove_file(path);
    }
}

fn contents_tag(cia: &Cia) -> String {
    let held: Vec<u8> = cia.contents.iter().filter(|c| c.offset.is_some()).flat_map(|c| c.index.to_be_bytes()).collect();
    hex(&Sha256::digest(held))[..8].to_owned()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Reads an update or DLC whole enough to know the game can: (remaster version, contents held).
fn check(path: &Path, kind: TitleKind) -> Result<(u16, Vec<u16>)> {
    if kind == TitleKind::Update {
        let update = Update::load(path)?;
        update.title.code().context("its code can't be read")?;
        return Ok((update.title.exheader.remaster_version, Vec::new()));
    }
    let dlc = Dlc::load(path)?;
    let held: Vec<u16> = dlc.contents.iter().filter(|c| c.offset.is_some()).map(|c| c.index).collect();
    if !held.iter().any(|&index| dlc.romfs(index).is_some()) {
        bail!("it holds no content that can be read");
    }
    Ok((0, held))
}

/// What the game runs with now. Content that went missing or changed is an error: playing on without an update can
/// break the saves made with it.
pub fn laid(data_dir: &Path, title_id: u64) -> Result<Laid> {
    let content = load(data_dir, title_id)?;
    let mut hash = Sha256::new();
    let mut changed = false;
    if let Some(added) = &content.update {
        let again = |why: String| anyhow!("the update {} {why}; add it again, or remove it from the game's page", added.name);
        let update = Update::load(&added.path).map_err(|e| again(format!("can't be read ({e})")))?;
        if (update.title_id, update.version) != (added.title_id, added.version) {
            return Err(again("is now another file".to_owned()));
        }
        hash.update(added.title_id.to_le_bytes());
        hash.update(added.version.to_le_bytes());
        hash.update(update.title.exheader_bytes());
        hash.update(update.title.code().map_err(|e| again(format!("can't be read ({e})")))?);
        changed = true;
    }
    for added in &content.dlc {
        let dlc = Dlc::load(&added.path)
            .map_err(|e| anyhow!("the DLC {} can't be read ({e}); add it again, or remove it from the game's page", added.name))?;
        if !zakuro_core::loader::is_dlc_of(dlc.title_id, title_id) {
            bail!("the DLC {} is now another file; add it again, or remove it from the game's page", added.name);
        }
    }
    let remaster = content.update.as_ref().map(|update| update.remaster);
    if let Some(hack) = &content.hack {
        if !zakuro_core::mods::present(data_dir, title_id) {
            bail!("{} has none of its files yet: add them, and turn them on, from its page", hack.name);
        }
        match hack.needs_update {
            Some(0) if remaster.is_some() => bail!("{} is made for the game without an update: remove the update", hack.name),
            Some(needed) if needed != 0 && remaster != Some(needed) => {
                bail!("{} needs the game's update {needed}: add it from its page", hack.name)
            }
            _ => {}
        }
    }
    for (name, path) in code_files(&zakuro_core::mods::dir(data_dir, title_id))? {
        let bytes = fs::read(&path).with_context(|| format!("read the mod file {}", path.display()))?;
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
        changed = true;
    }
    Ok(Laid {
        remaster,
        update: content.update.map(|update| update.path),
        dlc: content.dlc.into_iter().map(|dlc| dlc.path).collect(),
        hack: content.hack,
        identity: if changed { hex(&hash.finalize()) } else { String::new() },
    })
}

/// The files of a mods folder that change what is compiled, by name.
fn code_files(mods: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut found = Vec::new();
    let mut pending: Vec<(String, PathBuf)> = ["exefs", "ips", "romfs", "romfs_ext"]
        .into_iter()
        .map(|part| (part.to_owned(), mods.join(part)))
        .filter(|(_, path)| path.is_dir())
        .collect();
    for name in ["code.bin", "code.ips", "code.bps", "exheader.bin"] {
        found.extend(Some((name.to_owned(), mods.join(name))).filter(|(_, path)| path.is_file()));
    }
    while let Some((name, folder)) = pending.pop() {
        for entry in fs::read_dir(&folder).with_context(|| format!("read the mods in {}", folder.display()))? {
            let entry = entry?;
            let name = format!("{name}/{}", entry.file_name().to_string_lossy());
            if entry.path().is_dir() {
                pending.push((name, entry.path()));
            } else if changes_code(&name) {
                found.push((name, entry.path()));
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Whether a file at `name` in a mods folder is compiled in: a module may also be patched (`x.cro.ips`) or removed.
fn changes_code(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    match name.split_once('/') {
        Some(("exefs", rest)) => rest.starts_with("code."),
        Some(("ips", rest)) => rest.ends_with(".ips"),
        Some((_, rest)) => {
            let target = [".ips", ".bps", ".stub"].iter().find_map(|end| rest.strip_suffix(end)).unwrap_or(rest);
            is_module(target)
        }
        None => false,
    }
}

impl Laid {
    pub fn old3ds(&self) -> bool {
        self.hack.as_ref().is_some_and(|hack| hack.old3ds)
    }

    /// Refuses native code made for another update or other mods than the game now has.
    pub fn check_built(&self, identity: &str) -> Result<()> {
        if self.identity != identity {
            bail!("the game's update or code mods changed since it was prepared; prepare it again");
        }
        Ok(())
    }

    /// What the update and mods change in the code to compile.
    pub fn changes(&self, dump: &Path, title_id: u64, data_dir: &Path) -> Result<Option<Changes>> {
        Changes::read(dump, self.update.as_deref(), title_id, Some(data_dir)).map_err(|e| anyhow!(e))
    }

    /// The folder of a title's overrides for the code it runs: `overrides` are written for the cartridge's,
    /// `overrides-update<remaster version>` for one update's.
    pub fn overrides_folder(&self) -> String {
        self.remaster.map_or_else(|| "overrides".to_owned(), |remaster| format!("overrides-update{remaster}"))
    }

    /// The override files of `folder` whose functions the mods left alone, copied to `out`: one written for the
    /// game's own function must not replace a hack's.
    pub fn overrides_that_fit(&self, folder: &Path, dump: &Path, changes: &Changes, out: &Path) -> Result<Option<PathBuf>> {
        let mut title = zakuro_fs::Title::load(dump)?;
        if let Some(update) = &self.update {
            zakuro_core::loader::attach_update(&mut title, update);
        }
        let own = title.code()?;
        let ours = changes.code.as_ref().unwrap_or(&own);
        let base = title.exheader.text.address;
        // an update's overrides are written for its own modules, which are always listed: only a mod's differ from them
        let updates = match &self.update {
            Some(update) => Changes::read(dump, Some(update), title.program_id(), None).map_err(|e| anyhow!(e))?,
            None => None,
        };
        let same = |address: u32| {
            let at = (address & !1).wrapping_sub(base) as usize;
            // enough of a function's start to tell a hook or moved code
            own.get(at..at + 16).is_some_and(|bytes| ours.get(at..at + 16) == Some(bytes))
        };
        fs::create_dir_all(out)?;
        let mut kept = 0;
        for file in recomp3ds::overrides::load(folder).map_err(|e| anyhow!(e))? {
            let fits = file.overrides.iter().all(|o| match &o.module {
                None => same(o.address),
                Some(module) => !changes.modules.iter().any(|(path, bytes)| {
                    let name = path.rsplit('/').next().unwrap_or(path);
                    name.rsplit_once('.').is_some_and(|(stem, _)| stem.eq_ignore_ascii_case(module))
                        && updates.as_ref().and_then(|own| own.module(path)).as_ref() != Some(bytes)
                }),
            });
            let name = file.path.file_name().unwrap_or_default();
            if fits {
                fs::copy(&file.path, out.join(name))?;
                kept += 1;
            } else {
                log::warn!("a mod changes what {} replaces, it is left out", file.path.display());
            }
        }
        // an override's own headers sit beside it
        for entry in fs::read_dir(folder)?.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "h")) {
            fs::copy(entry.path(), out.join(entry.file_name()))?;
        }
        Ok((kept > 0).then(|| out.to_path_buf()))
    }
}

/// The paths of the files in a game's RomFS.
pub fn rom_files(dump: &Path) -> Result<Vec<String>> {
    let title = zakuro_fs::Title::load(dump).with_context(|| format!("open {}", dump.display()))?;
    Ok(title.romfs.as_ref().map(|romfs| romfs.file_paths()).transpose()?.unwrap_or_default())
}

/// What a game's page shows: its content, and whether its native code has to be made again (`rebuild`) or something
/// keeps it from starting (`error`).
pub fn status(data_dir: &Path, title_id: u64, build_dir: &Path) -> serde_json::Value {
    let content = match load(data_dir, title_id) {
        Ok(content) => content,
        Err(e) => return serde_json::json!({ "error": format!("{e:#}") }),
    };
    let built = crate::builder::load_build_manifest(build_dir).ok().map(|manifest| manifest.content_identity);
    let (rebuild, error) = match laid(data_dir, title_id) {
        Ok(laid) => (built.is_some_and(|built| built != laid.identity), None),
        Err(e) => (false, Some(format!("{e:#}"))),
    };
    serde_json::json!({ "content": content, "rebuild": rebuild, "error": error })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zakuro_fs::testing::{cia, ncch, write};

    const GAME: u64 = 0x0004_0000_00AB_CD00;
    const UPDATE: u64 = 0x0004_000E_00AB_CD00;
    const DLC: u64 = 0x0004_008C_00AB_CD00;

    fn data(test: &str) -> PathBuf {
        let data = std::env::temp_dir().join(format!("ctr-content-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        data
    }

    fn update(test: &str, name: &str, title_id: u64, code: u8) -> PathBuf {
        let program = ncch(GAME, Some(&[code; 32]), &[("a.bin", b"new")]);
        write(test, name, &cia(title_id, 0x0410, &[(0, Some(&program))]))
    }

    #[test]
    fn an_update_and_dlc_are_checked_kept_and_taken_off() {
        let data = data("add");
        let mine = update("add", "update.cia", UPDATE, 7);
        let content = add(&data, GAME, &mine, "update.cia", None).unwrap();
        assert_eq!(content.update.as_ref().unwrap().version_name, zakuro_fs::version_name(0x0410));
        let part = ncch(DLC, None, &[("b.bin", b"dlc")]);
        let dlc = write("add", "dlc.cia", &cia(DLC, 1, &[(0, Some(&part)), (1, None)]));
        add(&data, GAME, &dlc, "dlc.cia", None).unwrap();
        // the same contents again are not listed twice
        assert_eq!(add(&data, GAME, &dlc, "dlc.cia", None).unwrap().dlc.len(), 1);
        let laid = laid(&data, GAME).unwrap();
        assert_eq!((laid.update.as_deref(), laid.dlc.as_slice()), (Some(mine.as_path()), &[dlc.clone()][..]));

        let other = update("add", "other.cia", UPDATE + 0x100, 7);
        let refused = add(&data, GAME, &other, "other.cia", None).unwrap_err().to_string();
        assert!(refused.contains("another game"), "{refused}");
        let game = update("add", "game.cia", GAME, 7);
        assert!(add(&data, GAME, &game, "game.cia", None).is_err());

        assert!(remove(&data, GAME, Some(4)).is_err());
        remove(&data, GAME, Some(0)).unwrap();
        assert_eq!(remove(&data, GAME, None).unwrap(), Content::default());
        // the player's own files stay
        assert!(mine.is_file() && dlc.is_file());
        for path in [mine, dlc, other, game] {
            let _ = fs::remove_file(path);
        }
        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn an_encrypted_update_asks_for_the_players_keys() {
        let data = data("sealed");
        let sealed = update("sealed", "sealed.cia", UPDATE, 7);
        let mut bytes = fs::read(&sealed).unwrap();
        bytes[0x2040 + 0x140 + 0x9C4 + 7] |= 1;
        fs::write(&sealed, bytes).unwrap();
        let refused = add(&data, GAME, &sealed, "sealed.cia", None).unwrap_err().to_string();
        assert!(refused.contains("aes_keys.txt"), "{refused}");
        assert_eq!(load(&data, GAME).unwrap(), Content::default());
        let _ = fs::remove_file(sealed);
        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn only_what_changes_the_code_asks_for_a_new_build() {
        let data = data("identity");
        let now = || laid(&data, GAME).unwrap().identity;
        assert_eq!(now(), "");
        let mods = zakuro_core::mods::dir(&data, GAME);
        fs::create_dir_all(mods.join("romfs/cro")).unwrap();
        fs::write(mods.join("romfs/a.bin"), b"a texture").unwrap();
        assert_eq!(now(), "");
        fs::write(mods.join("romfs/cro/Battle.cro"), b"a module").unwrap();
        let module = now();
        fs::write(mods.join("code.ips"), b"PATCHEOF").unwrap();
        let both = now();
        assert!(!module.is_empty() && both != module);
        assert!(laid(&data, GAME).unwrap().check_built(&module).is_err());

        let first = update("identity", "first.cia", UPDATE, 7);
        add(&data, GAME, &first, "first.cia", None).unwrap();
        let updated = now();
        assert_ne!(updated, both);
        // the same version with other code is another build
        fs::copy(update("identity", "second.cia", UPDATE, 8), &first).unwrap();
        assert_ne!(now(), updated);
        fs::remove_file(&first).unwrap();
        assert!(laid(&data, GAME).unwrap_err().to_string().contains("add it again"));
        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn a_hack_needs_its_files_and_its_update() {
        let data = data("hack");
        let hack = Hack { name: "Some Hack".into(), old3ds: true, needs_update: Some(2) };
        set_hack(&data, GAME, hack).unwrap();
        assert!(laid(&data, GAME).unwrap_err().to_string().contains("none of its files"));
        let mods = zakuro_core::mods::dir(&data, GAME);
        fs::create_dir_all(&mods).unwrap();
        fs::write(mods.join("code.ips"), b"PATCHEOF").unwrap();
        assert!(laid(&data, GAME).unwrap_err().to_string().contains("needs the game's update 2"));
        set_hack(&data, GAME, Hack { name: "Some Hack".into(), old3ds: true, needs_update: Some(0) }).unwrap();
        assert!(laid(&data, GAME).unwrap().old3ds());
        let _ = fs::remove_dir_all(data);
    }

    /// An override of a function a hack changed is left out, one of a function it left alone stays.
    #[test]
    fn overrides_of_changed_functions_are_left_out() {
        let data = data("overrides");
        let dump = write("overrides", "game.cxi", &ncch(GAME, Some(&[0; 64]), &[]));
        let folder = data.join("titles");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("a.c"), "RECOMP_OVERRIDE(0x00100000) {}").unwrap();
        fs::write(folder.join("b.c"), "RECOMP_OVERRIDE(0x00100020) {}").unwrap();
        let mods = zakuro_core::mods::dir(&data, GAME);
        fs::create_dir_all(&mods).unwrap();
        fs::write(mods.join("code.ips"), b"PATCH\0\0\x21\0\x01\xFFEOF").unwrap();
        let laid = laid(&data, GAME).unwrap();
        let changes = laid.changes(&dump, GAME, &data).unwrap().unwrap();
        let out = laid.overrides_that_fit(&folder, &dump, &changes, &data.join("out")).unwrap().unwrap();
        assert!(out.join("a.c").is_file() && !out.join("b.c").exists());

        // one for a module of the update's stays until a mod puts another in its place
        let _ = fs::remove_file(&dump);
        let _ = fs::remove_dir_all(&mods);
        let dump = write("overrides", "game.cxi", &ncch(GAME, Some(&[0; 64]), &[("Battle.cro", b"game's")]));
        let newer = write("overrides", "update.cia", &cia(UPDATE, 0x0410, &[(0, Some(&ncch(GAME, Some(&[0; 64]), &[("Battle.cro", b"update's")])))]));
        add(&data, GAME, &newer, "update.cia", None).unwrap();
        fs::write(folder.join("c.c"), "RECOMP_OVERRIDE_IN(Battle, 0x10) {}").unwrap();
        let kept = |out: &str| {
            let laid = super::laid(&data, GAME).unwrap();
            let changes = laid.changes(&dump, GAME, &data).unwrap().unwrap();
            laid.overrides_that_fit(&folder, &dump, &changes, &data.join(out)).unwrap().unwrap().join("c.c").is_file()
        };
        assert!(kept("updated"));
        fs::create_dir_all(mods.join("romfs")).unwrap();
        fs::write(mods.join("romfs/Battle.cro"), b"a mod's").unwrap();
        assert!(!kept("modded"));
        let _ = fs::remove_file(newer);
        let _ = fs::remove_file(dump);
        let _ = fs::remove_dir_all(data);
    }
}
