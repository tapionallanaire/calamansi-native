// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-cheats-movie-y2r`: Gateway cheats, CTM movies and the Y2R converter.
// Ported from azahar-rf src/core/cheats/. Copyright Citra / Azahar Emulator Project contributors.
//!
//! Gateway cheats. An extension of the machine with an event of its own, about five times per second.
//!
//! The file of a title, `cheats/<title id>.txt`, looks like this, with as many cheats as one likes:
//!
//! ```text
//! [Name]
//! *citra_enabled
//! *A comment
//! 12345678 90ABCDEF
//! 12345678 90ABCDEF
//! ```

use cal3ds_common::files::{self, UserDirs, UserPath};
use cal3ds_hle::hid::Hid;
use cal3ds_kernel::process::Process;
use cal3ds_kernel::{EventId, Machine};
use std::io;
use std::path::PathBuf;

use gateway::Line;

mod gateway;

/// The interval of Luma3DS, in ticks. Cheats rely on it.
const INTERVAL: i64 = 50_000_000;
/// Marks a cheat that is on.
const ENABLED: &str = "*citra_enabled";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cheat {
    pub name: String,
    pub comments: String,
    /// Lines as the user typed them, also the wrong ones.
    pub code: String,
    pub enabled: bool,
}

impl Cheat {
    /// Number of the first line that is no code, counted from 1. An empty one is none either.
    pub fn first_error(&self) -> Option<usize> {
        self.code.split_terminator('\n').position(|line| !Line::parse(line).is_code()).map(|index| index + 1)
    }
    /// Without the empty lines.
    fn lines(&self) -> impl Iterator<Item = &str> {
        self.code.split_terminator('\n').filter(|line| !line.is_empty())
    }
}

fn parse_file(text: &str) -> Vec<Cheat> {
    let mut list = Vec::new();
    let mut cheat = Cheat { name: String::new(), comments: String::new(), code: String::new(), enabled: false };
    for line in text.split('\n') {
        let line = line.replace('\0', "");
        let line = line.trim_matches([' ', '\t', '\r', '\n']);
        if line.len() >= 2 && line.starts_with('[') {
            // The mark of a cheat without code stays for the next one, as in the C++.
            let enabled = cheat.enabled && cheat.code.is_empty();
            // The last character goes, whatever it is.
            let mut name = line[1..].chars();
            name.next_back();
            let next = Cheat { name: name.as_str().into(), comments: String::new(), code: String::new(), enabled };
            let done = std::mem::replace(&mut cheat, next);
            list.extend((!done.code.is_empty()).then_some(done));
        } else if line == ENABLED {
            cheat.enabled = true;
        } else if let Some(comment) = line.strip_prefix('*') {
            cheat.comments += comment;
            cheat.comments.push('\n');
        } else if !line.is_empty() {
            cheat.code += line;
            cheat.code.push('\n');
        }
    }
    list.extend((!cheat.code.is_empty()).then_some(cheat));
    list
}

fn write_file(cheats: &[Cheat]) -> String {
    let mut text = String::new();
    for cheat in cheats {
        text += &format!("[{}]\n", cheat.name);
        if cheat.enabled {
            text += ENABLED;
            text.push('\n');
        }
        for comment in cheat.comments.split_terminator('\n') {
            text += &format!("*{comment}\n");
        }
        for line in cheat.lines() {
            text += line;
            text.push('\n');
        }
        text.push('\n');
    }
    text
}

fn path(dirs: &UserDirs, title_id: u64) -> PathBuf {
    dirs.path(UserPath::Cheats).join(format!("{title_id:016X}.txt"))
}

#[derive(Default)]
pub struct Cheats {
    pub list: Vec<Cheat>,
    /// The process they change.
    pub process: Option<u32>,
    /// The title that `list` belongs to.
    title: Option<u64>,
    event: Option<EventId>,
}

impl Cheats {
    /// Without a running title too, for the editor. A title without a file has no cheats.
    pub fn load(dirs: &UserDirs, title_id: u64) -> io::Result<Vec<Cheat>> {
        let path = path(dirs, title_id);
        log::info!("Attempting to load cheats file: {}", path.display());
        match files::read(&path) {
            Ok(text) => Ok(parse_file(&String::from_utf8_lossy(&text))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }
    pub fn save(dirs: &UserDirs, title_id: u64, cheats: &[Cheat]) -> io::Result<()> {
        let path = path(dirs, title_id);
        log::info!("Attempting to save cheats file: {}", path.display());
        files::write_atomic(&path, write_file(cheats).as_bytes())
    }
    /// Reads the list and starts the event. At each boot, after `Machine::title_id` is known, and before
    /// [`Self::connect`]. A `Cheats` that is in the machine already, from the boot before, keeps its list if the title is
    /// the same.
    ///
    /// A state has the event in it. So this comes before one is loaded and not again after it.
    pub fn install(m: &mut Machine) {
        let mut cheats = m.ext.take::<Self>().unwrap_or_default();
        if cheats.title != Some(m.title_id) {
            cheats.reload(&m.dirs, m.title_id);
        }
        let event = m.register_event("CheatCore::run_event", run_event);
        m.timing.schedule(INTERVAL, event, 0, None);
        cheats.event = Some(event);
        m.ext.insert(*cheats);
    }
    /// For `HostCommand::ReloadCheats`: the editor has written the file.
    pub fn reload(&mut self, dirs: &UserDirs, title_id: u64) {
        self.list = Self::load(dirs, title_id).unwrap_or_else(|error| {
            log::error!("the cheats of {title_id:016X} cannot be read: {error}");
            Vec::new()
        });
        self.title = Some(title_id);
        if self.list.iter().any(|cheat| cheat.enabled) {
            log::warn!("Cheats enabled. This might lead to weird behaviour or crashes");
        }
    }
    /// The process of the title, also after a state was loaded.
    pub fn connect(&mut self, process: u32) {
        self.process = Some(process);
    }

    pub fn add(&mut self, cheat: Cheat) {
        self.list.push(cheat);
    }
    /// An index that is none is logged.
    pub fn remove(&mut self, index: usize) {
        if index < self.list.len() {
            self.list.remove(index);
        } else {
            log::error!("Invalid index {index}");
        }
    }
    /// The same.
    pub fn update(&mut self, index: usize, cheat: Cheat) {
        match self.list.get_mut(index) {
            Some(old) => *old = cheat,
            None => log::error!("Invalid index {index}"),
        }
    }

    fn run(&self, m: &mut Machine) {
        let process = self.process.and_then(|id| m.kernel.process_by_id(id));
        let Some(process) = process.and_then(|process| m.kernel.get::<Process>(process)) else { return };
        let space = process.vm.space.clone();
        // As the game sees it.
        let pad = m.with::<Hid, _>(|hid, _| hid.pad()).unwrap_or(0);
        for cheat in self.list.iter().filter(|cheat| cheat.enabled) {
            let lines: Vec<_> = cheat.lines().map(Line::parse).collect();
            if !gateway::run(&lines, &space, pad, &mut m.kernel.code_changes) {
                log::error!("the cheat {:?} does not end", cheat.name);
            }
        }
    }
}

fn run_event(m: &mut Machine, _user: u64, late: i64) {
    let event = m.with_ext::<Cheats, _>(|cheats, m| {
        cheats.run(m);
        cheats.event
    });
    if let Some(event) = event.flatten() {
        m.timing.schedule(INTERVAL - late, event, 0, None);
    }
}

#[cfg(test)]
mod tests;
