// SPDX-License-Identifier: GPL-3.0-or-later
//! How long each title was played.
// Ported from azahar-rf src/common/play_time_manager.cpp. Copyright Citra / Azahar Emulator Project contributors.

use crate::files::{self, UserDirs, UserPath};
use crate::host::StopThread;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const FILE_NAME: &str = "play_time.bin";
/// So that little is lost if the system ends the app.
const SAVE_INTERVAL: Duration = Duration::from_secs(30);

/// Play time per title, in seconds. The file has two 64-bit numbers for each title, its id and the seconds, and is the
/// same as that of the C++ program.
pub struct PlayTime {
    totals: Arc<Totals>,
    /// Counts for the running title, saves, and does both once more when it is dropped.
    counter: Option<StopThread>,
}

struct Totals {
    file: PathBuf,
    seconds: Mutex<BTreeMap<u64, u64>>,
}

impl PlayTime {
    pub fn open(file: &Path) -> Self {
        let seconds = read(file).unwrap_or_else(|error| {
            log::error!(target: "Frontend", "Failed to read play time database! Resetting to default. {error}");
            BTreeMap::new()
        });
        Self { totals: Arc::new(Totals { file: file.into(), seconds: Mutex::new(seconds) }), counter: None }
    }

    /// The file of the user. An old version kept it in the folder of the logs, from where it is moved.
    pub fn open_in(dirs: &UserDirs) -> Self {
        let file = dirs.get(UserPath::SysData).join(FILE_NAME);
        let old = dirs.path(UserPath::Log).join(FILE_NAME);
        if files::exists(&old)
            && !files::exists(&file)
            && let Err(error) = files::rename(&old, &file)
        {
            log::error!(target: "Frontend", "Could not move {}: {error}", old.display());
        }
        Self::open(&file)
    }

    /// Ends the count of another title first.
    pub fn start(&mut self, title_id: u64) {
        self.stop();
        self.count(title_id, SAVE_INTERVAL);
    }

    fn count(&mut self, title_id: u64, interval: Duration) {
        let totals = self.totals.clone();
        self.counter = Some(StopThread::spawn("PlayTimeReport", move |stop| {
            let mut last = Instant::now();
            loop {
                let go_on = stop.sleep(interval);
                let now = Instant::now();
                *totals.seconds.lock().entry(title_id).or_default() += (now - last).as_secs();
                last = now;
                totals.save();
                if !go_on {
                    break;
                }
            }
        }));
    }

    /// Adds the time since `start` and saves.
    pub fn stop(&mut self) {
        self.counter = None;
    }

    /// The running title is up to [`SAVE_INTERVAL`] behind.
    pub fn seconds(&self, title_id: u64) -> u64 {
        self.totals.seconds.lock().get(&title_id).copied().unwrap_or(0)
    }

    pub fn reset(&mut self, title_id: u64) {
        self.totals.seconds.lock().remove(&title_id);
        self.totals.save();
    }
}

impl Totals {
    fn save(&self) {
        // Held while writing: two threads must not replace the file at once.
        let seconds = self.seconds.lock();
        // Homebrew without an id is not kept.
        let titles = seconds.iter().filter(|(title, _)| **title != 0);
        let data: Vec<u8> =
            titles.flat_map(|(title, time)| [title.to_le_bytes(), time.to_le_bytes()]).flatten().collect();
        if let Err(error) = files::write_atomic(&self.file, &data) {
            log::error!(target: "Frontend", "Failed to update play time database! {error}");
        }
    }
}

fn read(file: &Path) -> io::Result<BTreeMap<u64, u64>> {
    if !files::exists(file) {
        return Ok(BTreeMap::new());
    }
    let data = files::read(file)?;
    // A piece of an entry at the end is passed over.
    let numbers = data.as_chunks::<8>().0.as_chunks::<2>().0;
    let entries = numbers.iter().map(|pair| pair.map(u64::from_le_bytes));
    Ok(entries.filter(|[title, _]| *title != 0).map(|[title, time]| (title, time)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("cal3ds-play-time-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const GAME: u64 = 0x0004_0000_0003_3500;

    /// As the C++ program writes them: `struct { u64 program_id; u64 play_time; }`.
    fn entry(title: u64, seconds: u64) -> Vec<u8> {
        [title.to_le_bytes(), seconds.to_le_bytes()].concat()
    }

    #[test]
    fn totals_of_the_cpp_program_survive() {
        let dir = TempDir::new("survive");
        let file = dir.0.join(FILE_NAME);
        // Sorted by title, one without an id, and a piece of another at the end.
        let other = entry(GAME + 0x100, 7);
        std::fs::write(&file, [entry(0, 5), entry(GAME, 3600), other.clone(), vec![1, 2, 3]].concat()).unwrap();
        let mut times = PlayTime::open(&file);
        assert_eq!([times.seconds(GAME), times.seconds(0), times.seconds(1)], [3600, 0, 0]);
        times.start(GAME);
        times.stop();
        assert_eq!(std::fs::read(&file).unwrap(), [entry(GAME, 3600), other.clone()].concat());
        times.reset(GAME);
        assert_eq!(std::fs::read(&file).unwrap(), other);
    }

    #[test]
    fn time_is_counted_while_it_runs() {
        let dir = TempDir::new("count");
        let file = dir.0.join(FILE_NAME);
        let mut times = PlayTime::open(&file);
        times.count(GAME, Duration::from_millis(1050));
        let deadline = Instant::now() + Duration::from_secs(20);
        while times.seconds(GAME) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Saved without a call of `stop`; the total is there a moment before the file.
        times.start(0);
        let saved = times.seconds(GAME);
        assert!((1..20).contains(&saved), "{saved}");
        drop(times);
        assert_eq!(std::fs::read(&file).unwrap(), entry(GAME, saved));
    }

    #[test]
    fn the_file_moves_out_of_the_log_folder() {
        let dir = TempDir::new("move");
        let dirs = UserDirs::new(dir.0.clone());
        let old = dirs.get(UserPath::Log).join(FILE_NAME);
        std::fs::write(&old, entry(GAME, 42)).unwrap();
        assert_eq!(PlayTime::open_in(&dirs).seconds(GAME), 42);
        assert!(!old.exists());
        // One that is there is not replaced.
        std::fs::write(&old, entry(GAME, 1)).unwrap();
        assert_eq!(PlayTime::open_in(&dirs).seconds(GAME), 42);
        assert!(old.exists());
    }
}
