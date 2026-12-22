//! Fire Emblem Awakening's extras, each off until the player turns it on: feet for the characters,
//! Naga's Tear (the item that lets Recall Fate go back to an earlier moment of a battle) and the
//! Bonus Box's SpotPass content.
//!
//! The first two are files made on the device from the player's own copy, put into the game's mods
//! folder. `mods/<title ID>/extras/<extra>.files` lists what an extra put there and is what says
//! that it is on, so turning it off takes away its own files and never the player's.

use awakening_mods::{feet, is_awakening, naga, OVERRIDES_TITLE};
use serde::Serialize;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, TryLockError};
use zakuro_core::mods;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extra {
    Feet,
    NagasTear,
    BonusBox,
}

impl Extra {
    pub const ALL: [Extra; 3] = [Extra::NagasTear, Extra::Feet, Extra::BonusBox];

    pub fn id(self) -> &'static str {
        match self {
            Extra::Feet => "feet",
            Extra::NagasTear => "nagas_tear",
            Extra::BonusBox => "bonus_box",
        }
    }

    pub fn from_id(id: &str) -> Option<Extra> {
        Extra::ALL.into_iter().find(|extra| extra.id() == id)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ExtraState {
    pub id: &'static str,
    pub on: bool,
}

/// Every extra the title has and whether it is on, none for a title that isn't Awakening.
pub fn states(data_dir: &Path, program_id: u64) -> Vec<ExtraState> {
    if !is_awakening(program_id) {
        return Vec::new();
    }
    Extra::ALL.into_iter().map(|extra| ExtraState { id: extra.id(), on: is_on(data_dir, program_id, extra) }).collect()
}

pub fn is_on(data_dir: &Path, program_id: u64, extra: Extra) -> bool {
    is_awakening(program_id) && Placed::of(&mods::dir(data_dir, program_id), extra).list.is_file()
}

/// Turns an extra on, making its files from the dump at `dump`, or off. The game must not be running.
pub fn set(data_dir: &Path, dump: &Path, program_id: u64, extra: Extra, on: bool) -> Result<(), String> {
    if !is_awakening(program_id) {
        return Err(format!("{program_id:016X} is not Fire Emblem Awakening"));
    }
    // one at a time: the launcher can be left and asked again while the feet are still being made
    static BUSY: Mutex<()> = Mutex::new(());
    let _busy = match BUSY.try_lock() {
        Ok(busy) => busy,
        Err(TryLockError::Poisoned(left)) => left.into_inner(),
        Err(TryLockError::WouldBlock) => return Err("An extra is still being changed. Try again in a moment.".into()),
    };
    let mods = mods::dir(data_dir, program_id);
    let placed = Placed::of(&mods, extra);
    placed.remove()?;
    if !on {
        return Ok(());
    }
    let staged = placed.staging();
    // what an interrupted run left
    let _ = fs::remove_dir_all(&staged);
    fs::create_dir_all(&staged).map_err(|e| format!("{}: {e}", staged.display()))?;
    let result = make(&mods, dump, program_id, extra, &staged).and_then(|()| placed.place(&staged, extra == Extra::NagasTear));
    let _ = fs::remove_dir_all(&staged);
    result
}

/// The extra's files, written to `staged` as they go into the mods folder.
fn make(mods: &Path, dump: &Path, program_id: u64, extra: Extra, staged: &Path) -> Result<(), String> {
    if extra == Extra::BonusBox {
        return Ok(());
    }
    let title = zakuro_fs::Title::load(dump).map_err(|e| format!("The game file can't be read: {e}"))?;
    if title.program_id() != program_id {
        return Err(format!("The game file is {:016X}, not {program_id:016X}", title.program_id()));
    }
    match extra {
        Extra::Feet => {
            let made = feet::build(&title, staged, &|_, _| {})?;
            log::info!("Awakening: feet for {made} bodies");
        }
        Extra::NagasTear => {
            // only a pack in the game's own folder: one file there would stand in for a shared one
            let pack = mods.join("textures");
            naga::layer(&title, staged, pack.is_dir().then_some(pack.as_path()))?;
        }
        Extra::BonusBox => {}
    }
    Ok(())
}

/// What an extra put into the mods folder.
struct Placed<'a> {
    mods: &'a Path,
    /// one line a file, `<bytes>\t<path in the mods folder>`
    list: PathBuf,
    /// the list while its files are being put there, so an interrupted run can be cleaned up
    partial: PathBuf,
}

impl<'a> Placed<'a> {
    fn of(mods: &'a Path, extra: Extra) -> Placed<'a> {
        let dir = mods.join("extras");
        Placed { mods, list: dir.join(format!("{}.files", extra.id())), partial: dir.join(format!("{}.partial", extra.id())) }
    }

    fn staging(&self) -> PathBuf {
        self.list.with_extension("new")
    }

    /// Moves the staged files into the mods folder. A file the player's own mods already have there
    /// stays theirs, or with `whole`, for an extra that is nothing without all its files, refuses.
    fn place(&self, staged: &Path, whole: bool) -> Result<(), String> {
        let mut files = Vec::new();
        walk(staged, staged, &mut files)?;
        files.sort();
        if let Some((taken, _)) = files.iter().find(|(file, _)| whole && self.mods.join(file).exists()) {
            return Err(format!("Another mod already replaces {}. Remove that mod first.", taken.display()));
        }
        files.retain(|(file, _)| !self.mods.join(file).exists());
        let list: String = files.iter().map(|(file, bytes)| format!("{bytes}\t{}\n", file.display())).collect();
        fs::write(&self.partial, list).map_err(|e| format!("{}: {e}", self.partial.display()))?;
        for (file, _) in &files {
            let target = self.mods.join(file);
            let moved = target.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::rename(staged.join(file), &target));
            if let Err(error) = moved {
                self.remove()?;
                return Err(format!("{}: {error}", target.display()));
            }
        }
        fs::rename(&self.partial, &self.list).map_err(|e| format!("{}: {e}", self.list.display()))
    }

    /// Takes the extra's files away again, but for one that is another size by now: the player's.
    fn remove(&self) -> Result<(), String> {
        for list in [&self.list, &self.partial] {
            let Ok(text) = fs::read_to_string(list) else { continue };
            for (bytes, file) in text.lines().filter_map(|line| line.split_once('\t')) {
                let file = Path::new(file);
                if !file.components().all(|part| matches!(part, Component::Normal(_))) {
                    continue;
                }
                let path = self.mods.join(file);
                if fs::metadata(&path).is_ok_and(|found| found.is_file() && found.len().to_string() == bytes) {
                    fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                }
                // the folders it leaves empty go too; one with files in it can't be removed this way
                for folder in file.ancestors().skip(1).filter(|folder| !folder.as_os_str().is_empty()) {
                    if fs::remove_dir(self.mods.join(folder)).is_err() {
                        break;
                    }
                }
            }
            fs::remove_file(list).map_err(|e| format!("{}: {e}", list.display()))?;
        }
        Ok(())
    }
}

/// Every file under `dir`, by its path in `root`, and its size.
fn walk(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, u64)>) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{}: {e}", dir.display());
    for entry in fs::read_dir(dir).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let path = entry.path();
        if path.is_dir() {
            walk(root, &path, out)?;
        } else if let Ok(file) = path.strip_prefix(root) {
            out.push((file.to_owned(), entry.metadata().map_err(failed)?.len()));
        }
    }
    Ok(())
}

/// The folder of the title's overrides under `titles`: its own, or for Awakening's European
/// release the American one's, written into `work` with every address moved to its place.
pub fn overrides(titles: &Path, program_id: u64, work: &Path) -> Result<Option<PathBuf>, String> {
    let own = titles.join(format!("{program_id:016X}")).join("overrides");
    if own.is_dir() || !is_awakening(program_id) {
        return Ok(own.is_dir().then_some(own));
    }
    let source = titles.join(format!("{OVERRIDES_TITLE:016X}")).join("overrides");
    if !source.is_dir() {
        return Ok(None);
    }
    let moved = work.join("moved-overrides");
    let failed = |e: std::io::Error| format!("the European release's overrides: {e}");
    fs::create_dir_all(&moved).map_err(failed)?;
    for entry in fs::read_dir(&source).map_err(failed)? {
        let path = entry.map_err(failed)?.path();
        if path.extension().is_none_or(|extension| extension != "c") {
            continue;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let text = fs::read_to_string(&path).map_err(failed)?;
        fs::write(moved.join(&name), awakening_mods::relocate_source(program_id, &name, &text)?).map_err(failed)?;
    }
    Ok(Some(moved))
}

/// Whether the running game's Bonus Box gets its content, set at launch.
static BONUS_BOX: AtomicBool = AtomicBool::new(false);

/// For the override in `bonus_box.c`: 1 when every SpotPass bonus goes into the Bonus Box.
pub extern "C" fn bonus_box() -> u32 {
    BONUS_BOX.load(Ordering::Acquire) as u32
}

/// Reads the extras' switches for the game about to run, and drops what the one before it left.
pub fn launch(data_dir: &Path, program_id: u64) {
    crate::recall::forget();
    BONUS_BOX.store(is_on(data_dir, program_id, Extra::BonusBox), Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use awakening_mods::{EUR, USA};

    fn folder(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ctr-awakening-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn an_extra_takes_away_its_own_files_and_leaves_the_players() {
        let mods = folder("files");
        write(mods.join("romfs/b/one.lz"), "the player's");
        let placed = Placed::of(&mods, Extra::Feet);
        let staged = placed.staging();
        for (file, text) in [("romfs/b/one.lz", "ours"), ("romfs/b/two.lz", "ours"), ("romfs/c/three.lz", "ours"), ("romfs/c/four.lz", "ours")] {
            write(staged.join(file), text);
        }
        assert!(placed.place(&staged, true).unwrap_err().contains("one.lz"), "an extra that needs all its files");
        assert!(!mods.join("romfs/b/two.lz").exists() && !placed.list.exists());
        placed.place(&staged, false).unwrap();
        assert_eq!(fs::read_to_string(mods.join("romfs/b/one.lz")).unwrap(), "the player's");
        assert!(mods.join("romfs/b/two.lz").exists() && placed.list.exists());
        // the player puts another file in one's place
        write(mods.join("romfs/c/four.lz"), "the player's");
        placed.remove().unwrap();
        assert!(mods.join("romfs/b/one.lz").exists() && mods.join("romfs/c/four.lz").exists());
        assert!(!mods.join("romfs/b/two.lz").exists() && !mods.join("romfs/c/three.lz").exists() && !placed.list.exists());
        // an interrupted run's files go as well
        write(mods.join("romfs/d/five.lz"), "ours");
        write(placed.partial.clone(), "4\tromfs/d/five.lz\n4\tromfs/d/never.lz\n4\t../outside\n");
        write(mods.parent().unwrap().join("outside"), "ours");
        placed.remove().unwrap();
        assert!(!mods.join("romfs/d").exists() && !placed.partial.exists());
        assert!(mods.parent().unwrap().join("outside").exists());
        fs::remove_file(mods.parent().unwrap().join("outside")).unwrap();
        fs::remove_dir_all(mods).unwrap();
    }

    #[test]
    fn the_bonus_box_is_off_until_turned_on_and_only_awakening_has_it() {
        let data = folder("bonus");
        assert!(states(&data, USA).iter().all(|extra| !extra.on));
        launch(&data, USA);
        assert_eq!(bonus_box(), 0);
        set(&data, Path::new(""), USA, Extra::BonusBox, true).unwrap();
        launch(&data, EUR);
        assert_eq!(bonus_box(), 0, "each release has its own");
        launch(&data, USA);
        assert_eq!(bonus_box(), 1);
        assert_eq!(states(&data, USA).iter().filter(|extra| extra.on).map(|extra| extra.id).collect::<Vec<_>>(), ["bonus_box"]);
        set(&data, Path::new(""), USA, Extra::BonusBox, false).unwrap();
        assert!(!is_on(&data, USA, Extra::BonusBox));
        assert!(states(&data, 0x0004_0000_001B_4000).is_empty());
        assert!(set(&data, Path::new(""), 0x0004_0000_001B_4000, Extra::BonusBox, true).is_err());
        fs::remove_dir_all(data).unwrap();
    }
}
