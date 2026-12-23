//! Save state files: `<data_dir>/states/<TITLE_ID>/<slot>.state`, slot 0 being the quick state.
//!
//! They sit beside `user/`, the only folder Save Sync reads, so a state never leaves the device:
//! it only loads in the engine version that saved it. The app shows the slots under the same names
//! (`StateFiles.kt`) and leaves a new state's picture as `<slot>.new.jpg` for the save to take.

use crate::NativeTitleSession;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use zakuro_core::state::Files;
pub use zakuro_core::state::LoadError;

pub const SLOTS: u8 = 10;
const QUICK: u8 = 0;
const MAX_BYTES: u64 = 512 * 1024 * 1024;
const STATE: &str = "state";
const PICTURE: &str = "jpg";

/// One title's saved states.
#[derive(Debug, Clone)]
pub struct StateFiles {
    dir: PathBuf,
}

impl StateFiles {
    pub fn new(data_dir: &Path, title_id: u64) -> Self {
        Self { dir: data_dir.join("states").join(format!("{title_id:016X}")) }
    }

    fn of(&self, slot: u8, kind: &str) -> PathBuf {
        self.dir.join(format!("{slot}.{kind}"))
    }

    /// What the last quick save wrote over.
    fn previous(&self, kind: &str) -> PathBuf {
        self.of(QUICK, &format!("previous.{kind}"))
    }

    fn fresh(&self, slot: u8, kind: &str) -> PathBuf {
        self.of(slot, &format!("new.{kind}"))
    }

    /// Write a slot; a save that fails leaves the slot as it was. The quick slot is written over
    /// without asking, so what it held is kept as the previous quick state.
    pub fn save(&self, slot: u8, bytes: &[u8]) -> Result<(), String> {
        let temporary = self.of(slot, "tmp");
        let written = (|| {
            fs::create_dir_all(&self.dir)?;
            let mut file = File::create(&temporary)?;
            file.write_all(bytes)?;
            file.sync_all()
        })();
        if let Err(error) = written {
            let _ = fs::remove_file(&temporary);
            return Err(format!("Could not save state: {error}"));
        }
        self.take(slot, &temporary)
    }

    /// As [`Self::save`], for a state that is in the file `from` already, which is gone then. It must be on the same volume.
    pub fn take(&self, slot: u8, from: &Path) -> Result<(), String> {
        let fresh = self.fresh(slot, STATE);
        let moved = fs::create_dir_all(&self.dir).and_then(|()| fs::rename(from, &fresh)).and_then(|()| self.put_in_place(slot));
        if moved.is_err() {
            let _ = fs::remove_file(from);
            let _ = fs::remove_file(&fresh);
        }
        moved.map_err(|e| format!("Could not save state: {e}"))
    }

    /// The whole state written as `new.state` takes its slot. Also finishes one the app died in.
    fn put_in_place(&self, slot: u8) -> io::Result<()> {
        let path = self.of(slot, STATE);
        let kept = slot == QUICK && path.exists();
        if kept {
            fs::rename(&path, self.previous(STATE))?;
            // straight after its state, so dying before the new one is in place mixes up no pictures
            move_picture(&self.of(slot, PICTURE), &self.previous(PICTURE));
        }
        if let Err(error) = fs::rename(self.fresh(slot, STATE), &path) {
            if kept {
                let _ = fs::rename(self.previous(STATE), &path);
                move_picture(&self.previous(PICTURE), &self.of(slot, PICTURE));
            }
            return Err(error);
        }
        move_picture(&self.fresh(slot, PICTURE), &self.of(slot, PICTURE));
        Ok(())
    }

    /// The bytes of a slot, or of the quick state the last quick save wrote over.
    pub fn load(&self, slot: u8, previous: bool) -> Result<Vec<u8>, String> {
        read_capped(&self.path(slot, previous), MAX_BYTES)
    }

    /// Where a slot is, or the quick state the last quick save wrote over.
    pub fn path(&self, slot: u8, previous: bool) -> PathBuf {
        if previous { self.previous(STATE) } else { self.of(slot, STATE) }
    }

    /// Trade the quick state for the one it replaced, pictures with them.
    pub fn swap_quick(&self) -> io::Result<()> {
        for kind in [STATE, PICTURE] {
            let (quick, previous, held) = self.swap_paths(kind);
            settle(&quick, &previous, &held)?;
            move_if_there(&quick, &held)?;
            move_if_there(&previous, &quick)?;
            move_if_there(&held, &previous)?;
        }
        Ok(())
    }

    /// Finish the saves and quick state swaps the app died in. Before the game runs.
    pub fn recover(&self) {
        for kind in [STATE, PICTURE] {
            let (quick, previous, held) = self.swap_paths(kind);
            if let Err(error) = settle(&quick, &previous, &held) {
                log::warn!("could not put back {}: {error}", held.display());
            }
        }
        for slot in 0..SLOTS {
            if self.fresh(slot, STATE).exists() {
                if let Err(error) = self.put_in_place(slot) {
                    log::warn!("could not finish saving state slot {slot}: {error}");
                }
            }
        }
    }

    fn swap_paths(&self, kind: &str) -> (PathBuf, PathBuf, PathBuf) {
        (self.of(QUICK, kind), self.previous(kind), self.of(QUICK, &format!("{kind}.swap")))
    }
}

/// `held` is left by a swap the app died in: it goes back where there is no file.
fn settle(quick: &Path, previous: &Path, held: &Path) -> io::Result<()> {
    if !held.exists() {
        Ok(())
    } else if !quick.exists() {
        fs::rename(held, quick)
    } else if !previous.exists() {
        fs::rename(held, previous)
    } else {
        fs::remove_file(held)
    }
}

fn move_if_there(from: &Path, to: &Path) -> io::Result<()> {
    if from.exists() {
        fs::rename(from, to)?;
    }
    Ok(())
}

/// A picture goes where its state went, and a state without one must not show another's. Only a
/// picture, so a failure is logged and the save stands.
fn move_picture(from: &Path, to: &Path) {
    let moved = if from.exists() {
        fs::rename(from, to)
    } else if to.exists() {
        fs::remove_file(to)
    } else {
        Ok(())
    };
    if let Err(error) = moved {
        log::warn!("the picture {} was not moved to {}: {error}", from.display(), to.display());
    }
}

fn read_capped(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let fail = |e: io::Error| format!("Could not open saved state: {e}");
    let mut bytes = Vec::new();
    File::open(path).map_err(fail)?.take(limit + 1).read_to_end(&mut bytes).map_err(fail)?;
    if bytes.len() as u64 > limit {
        return Err("Saved state is too large".to_owned());
    }
    Ok(bytes)
}

impl NativeTitleSession {
    pub fn state_files(&self) -> StateFiles {
        StateFiles::new(&self.data_dir, self.manifest.info.title_id)
    }

    /// The console as it is between frames.
    pub fn save_state(&mut self) -> Result<Vec<u8>, String> {
        self.system.save_state()
    }

    /// Put the console back as `bytes` has it. `anyway` loads a state whose open files read other
    /// game, update, DLC or mod content now; everything else is still checked.
    pub fn load_state(&mut self, bytes: &[u8], anyway: bool) -> Result<(), LoadError> {
        let files = if anyway { Files::Trust } else { Files::Check };
        self.system.load_state_with(bytes, files)?;
        self.state_loaded("a save state was loaded");
        Ok(())
    }

    /// The console is another moment's now.
    pub(crate) fn state_loaded(&mut self, why: &str) {
        self.run_inputs.stop(why);
        self.forget_presented();
        self.system.set_slider_3d(self.system.config.slider_3d); // the player's, not the state's
        self.perf.state_loaded(self.system.cpu.cycles);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("calamansi-states-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            Self(root)
        }
        fn states(&self) -> StateFiles {
            StateFiles::new(&self.0, 0x0004_0000_001B_5100)
        }
        fn write(&self, name: &str, bytes: &[u8]) {
            fs::create_dir_all(self.path("")).unwrap();
            fs::write(self.path(name), bytes).unwrap();
        }
        fn read(&self, name: &str) -> Option<Vec<u8>> {
            fs::read(self.path(name)).ok()
        }
        fn path(&self, name: &str) -> PathBuf {
            // the names StateFiles.kt reads
            self.0.join("states/00040000001B5100").join(name)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_quick_save_keeps_the_one_it_replaced_with_its_picture() {
        let folder = Folder::new("quick");
        let states = folder.states();
        states.save(0, b"first").unwrap();
        assert_eq!(folder.read("0.previous.state"), None);
        folder.write("0.new.jpg", b"one");
        states.save(0, b"second").unwrap();
        assert_eq!(states.load(0, true).unwrap(), b"first");
        assert_eq!(folder.read("0.jpg").unwrap(), b"one");
        // no picture this time: the state must not show the last one's
        states.save(0, b"third").unwrap();
        assert_eq!(states.load(0, false).unwrap(), b"third");
        assert_eq!(folder.read("0.jpg"), None);
        assert_eq!(folder.read("0.previous.jpg").unwrap(), b"one");
        // a numbered slot asks before it is written over, and keeps no copy
        states.save(3, b"a").unwrap();
        states.save(3, b"b").unwrap();
        assert_eq!(folder.read("3.state").unwrap(), b"b");
        assert_eq!(folder.read("3.previous.state"), None);
    }

    #[test]
    fn a_save_that_fails_leaves_the_slot() {
        let folder = Folder::new("fails");
        let states = folder.states();
        states.save(0, b"old").unwrap();
        fs::create_dir(folder.path("0.tmp")).unwrap();
        assert!(states.save(0, b"new").is_err());
        assert_eq!(states.load(0, false).unwrap(), b"old");
        assert_eq!(folder.read("0.previous.state"), None);
    }

    #[test]
    fn a_save_the_app_died_in_is_finished() {
        // before the old quick state was set aside, and after
        for quick_set_aside in [false, true] {
            let folder = Folder::new(if quick_set_aside { "died-after" } else { "died-before" });
            folder.write(if quick_set_aside { "0.previous.state" } else { "0.state" }, b"old");
            folder.write(if quick_set_aside { "0.previous.jpg" } else { "0.jpg" }, b"old picture");
            folder.write("0.new.state", b"new");
            folder.write("0.new.jpg", b"new picture");
            folder.states().recover();
            assert_eq!(folder.read("0.jpg").unwrap(), b"new picture");
            assert_eq!(folder.read("0.previous.jpg").unwrap(), b"old picture");
            assert_eq!(folder.read("0.state").unwrap(), b"new");
            assert_eq!(folder.read("0.previous.state").unwrap(), b"old");
            assert_eq!(folder.read("0.new.state"), None);
        }
    }

    #[test]
    fn a_swap_trades_and_one_the_app_died_in_is_put_back() {
        let folder = Folder::new("swap");
        let states = folder.states();
        states.save(0, b"older").unwrap();
        folder.write("0.new.jpg", b"picture");
        states.save(0, b"newer").unwrap();
        states.swap_quick().unwrap();
        assert_eq!(folder.read("0.state").unwrap(), b"older");
        assert_eq!(folder.read("0.previous.state").unwrap(), b"newer");
        assert_eq!(folder.read("0.jpg"), None);
        assert_eq!(folder.read("0.previous.jpg").unwrap(), b"picture");
        // died after the first move, then after the second
        fs::rename(folder.path("0.state"), folder.path("0.state.swap")).unwrap();
        states.recover();
        assert_eq!(folder.read("0.state").unwrap(), b"older");
        fs::rename(folder.path("0.previous.state"), folder.path("0.state.swap")).unwrap();
        states.recover();
        assert_eq!(folder.read("0.previous.state").unwrap(), b"newer");
        assert_eq!(folder.read("0.state.swap"), None);
    }

    #[test]
    fn a_state_over_the_cap_is_turned_down() {
        let folder = Folder::new("cap");
        folder.write("1.state", b"12345");
        assert_eq!(read_capped(&folder.path("1.state"), 5).unwrap(), b"12345");
        assert!(read_capped(&folder.path("1.state"), 4).is_err());
    }
}
