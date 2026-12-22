//! One game's cheats: the player's own, in the file the engine reads as the game starts (`cheats/<title id>.txt` in the
//! data folder, Citra's format), and those of a cheat database the player imported (`cheats/database.json`, codes by
//! title ID and name). The game's file holds only what the player turned on or added. No database comes with the app.

use crate::console_files::replace_file;
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use zakuro_core::cheats::{self, Cheat};

/// Cheat names and their lines, by 16-digit title ID.
type Database = HashMap<String, BTreeMap<String, Vec<String>>>;

#[derive(Debug, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
pub enum CheatRequest {
    List,
    Set { name: String, on: bool },
    /// The player's own, one "XXXXXXXX YYYYYYYY" line each; turned on.
    Add { name: String, code: String },
    Remove { name: String },
    /// A cheat file in Citra's or Luma's format, or a database.
    Import { text: String },
}

#[derive(Debug, Serialize)]
pub struct CheatRow {
    pub name: String,
    pub on: bool,
    /// The player's, not the database's.
    pub mine: bool,
    pub notes: String,
    /// Why the engine can't run it, when it can't.
    pub unsupported: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CheatAnswer {
    pub said: Option<String>,
    pub cheats: Vec<CheatRow>,
}

/// The app asks from its main thread and from its file thread; a request reads the file, changes it and writes it whole.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Does what the app asked and gives the list as it is afterwards.
pub fn run(data_dir: &Path, title_id: u64, request: CheatRequest) -> Result<CheatAnswer> {
    let _turn = ONE_AT_A_TIME.lock();
    let path = cheats::path(data_dir, title_id);
    let mut game = GameCheats {
        file: saved(&path)?,
        path,
        database: from_database(data_dir, title_id)?,
    };
    let said = match request {
        CheatRequest::List => None,
        CheatRequest::Set { name, on } => game.set(&name, on).map(|()| None)?,
        CheatRequest::Add { name, code } => game.add(&name, &code).map(|()| None)?,
        CheatRequest::Remove { name } => game.remove(&name).map(|()| None)?,
        CheatRequest::Import { text } if text.trim_start().starts_with('{') => {
            let said = import_database(data_dir, title_id, &text)?;
            game.database = from_database(data_dir, title_id)?;
            Some(said)
        }
        CheatRequest::Import { text } => Some(game.import(&text)?),
    };
    Ok(CheatAnswer { said, cheats: game.rows() })
}

fn database_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cheats").join("database.json")
}

/// A file's contents, none when there is no file.
fn read_if_there(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

/// The game's cheat file. Unlike the engine's load, one that can't be read is an error: taken for empty, the next
/// change would write over it.
fn saved(path: &Path) -> Result<Vec<Cheat>> {
    Ok(read_if_there(path)?.map_or_else(Vec::new, |text| cheats::parse(&String::from_utf8_lossy(&text))))
}

fn from_database(data_dir: &Path, title_id: u64) -> Result<Vec<Cheat>> {
    let path = database_path(data_dir);
    let Some(text) = read_if_there(&path)? else { return Ok(Vec::new()) };
    let mut all: Database = serde_json::from_slice(&text).with_context(|| format!("read {}", path.display()))?;
    let found = all.remove(&format!("{title_id:016X}")).unwrap_or_default();
    Ok(found.into_iter().map(|(name, lines)| Cheat::new(&name, lines, Vec::new())).collect())
}

fn import_database(data_dir: &Path, title_id: u64, text: &str) -> Result<String> {
    let all: Database = serde_json::from_str(text).context("This is not a cheat database: title IDs, each with cheat names and their code lines")?;
    let is_title = |id: &String| id.len() == 16 && id.bytes().all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b));
    ensure!(!all.is_empty() && all.keys().all(is_title), "This is not a cheat database: its entries are not title IDs.");
    // one turned on goes in a cheat file, where a line's end would end its name or code
    let one_line = |text: &String| !text.contains(['\n', '\r']);
    ensure!(all.values().flatten().all(|(name, lines)| one_line(name) && lines.iter().all(one_line)), "This cheat database has a name or code of more than one line.");
    replace_file(&database_path(data_dir), text.as_bytes())?;
    let here = all.get(&format!("{title_id:016X}")).map_or(0, BTreeMap::len);
    Ok(format!("The database was imported: {} games, {here} cheats for this one, all off.", all.len()))
}

struct GameCheats {
    path: PathBuf,
    file: Vec<Cheat>,
    database: Vec<Cheat>,
}

impl GameCheats {
    fn taken(&self, name: &str) -> bool {
        self.file.iter().chain(&self.database).any(|cheat| cheat.name == name)
    }

    fn save(&self) -> Result<()> {
        replace_file(&self.path, cheats::to_text(&self.file).as_bytes())
    }

    /// The player's own first, then the database's, each with whether it is on.
    fn rows(&self) -> Vec<CheatRow> {
        let row = |cheat: &Cheat, mine| CheatRow {
            name: cheat.name.clone(),
            on: cheat.enabled,
            mine,
            notes: cheat.notes.join("\n"),
            unsupported: cheat.unsupported.clone(),
        };
        let mine = self.file.iter().filter(|cheat| !self.database.iter().any(|other| other.name == cheat.name)).map(|cheat| row(cheat, true));
        let database = self.database.iter().map(|cheat| row(self.file.iter().find(|saved| saved.name == cheat.name).unwrap_or(cheat), false));
        mine.chain(database).collect()
    }

    /// A database cheat goes into the file when turned on and leaves it when turned off; the player's own stay in it.
    fn set(&mut self, name: &str, on: bool) -> Result<()> {
        let known = self.database.iter().find(|cheat| cheat.name == name);
        let index = match self.file.iter().position(|cheat| cheat.name == name) {
            Some(index) => index,
            None => {
                self.file.push(known.cloned().ok_or_else(|| anyhow!("No cheat named {name} for this game."))?);
                self.file.len() - 1
            }
        };
        let cheat = &mut self.file[index];
        if let Some(why) = cheat.unsupported.as_ref().filter(|_| on) {
            bail!("{name} can't run: {why}.");
        }
        cheat.enabled = on;
        if !on && known.is_some_and(|known| known.lines() == cheat.lines()) {
            self.file.remove(index);
        }
        self.save()
    }

    fn add(&mut self, name: &str, code: &str) -> Result<()> {
        let name = name.trim();
        // a cheat file's [name] and *note lines
        ensure!(!name.is_empty() && !name.contains(['\n', '\r']), "Give the cheat a name on one line.");
        ensure!(!self.taken(name), "A cheat named {name} is already in the list.");
        let lines: Vec<String> = code.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect();
        ensure!(!lines.is_empty(), "Type the cheat's code, one line like 00000000 00000000 each.");
        let mut cheat = Cheat::new(name, lines, Vec::new());
        if let Some(why) = &cheat.unsupported {
            bail!("This code can't run: {why}.");
        }
        cheat.enabled = true;
        self.file.push(cheat);
        self.save()
    }

    fn remove(&mut self, name: &str) -> Result<()> {
        let before = self.file.len();
        self.file.retain(|cheat| cheat.name != name);
        ensure!(self.file.len() < before, "No cheat named {name} to remove.");
        self.save()
    }

    /// Adds a cheat file's cheats, off, but for those whose names are already in the list.
    fn import(&mut self, text: &str) -> Result<String> {
        let found = cheats::parse(text);
        ensure!(!found.is_empty(), "No cheats were found in that file. The app reads text files with each cheat's name in [brackets] over its codes, and JSON lists.");
        let (mut added, mut there, mut cant_run) = (0, 0, 0);
        for mut cheat in found {
            if self.taken(&cheat.name) {
                there += 1;
                continue;
            }
            cheat.enabled = false;
            cant_run += usize::from(cheat.unsupported.is_some());
            added += 1;
            self.file.push(cheat);
        }
        if added > 0 {
            self.save()?;
        }
        let mut said = format!("Cheats added: {added}.");
        if there > 0 {
            said += &format!(" Left out, their names are already in the list: {there}.");
        }
        if cant_run > 0 {
            said += &format!(" With codes that can't run here: {cant_run}.");
        }
        Ok(said)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAME: u64 = 0x0004_0000_0012_3400;
    const DB: &str = r#"{
        "0004000000123400": {"Max money": ["00100000 0001869F"], "Bad": ["D3000001 00000000"]},
        "0004000000999900": {"Other game": ["00100000 00000000"]}
    }"#;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("calamansi-cheats-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn ask(data: &Path, request: &str) -> Result<CheatAnswer> {
        run(data, GAME, serde_json::from_str(request).unwrap())
    }

    fn names(answer: &CheatAnswer) -> Vec<(&str, bool, bool)> {
        answer.cheats.iter().map(|cheat| (cheat.name.as_str(), cheat.on, cheat.mine)).collect()
    }

    #[test]
    fn cheats_turned_on_and_added_go_in_the_games_file() {
        let data = folder("file");
        assert!(ask(&data, r#"{"do": "list"}"#).unwrap().cheats.is_empty());
        let import = serde_json::json!({ "do": "import", "text": DB }).to_string();
        assert_eq!(names(&ask(&data, &import).unwrap()), [("Bad", false, false), ("Max money", false, false)]);

        ask(&data, r#"{"do": "set", "name": "Max money", "on": true}"#).unwrap();
        let file = cheats::load(&cheats::path(&data, GAME));
        assert_eq!((file.len(), file[0].enabled, file[0].lines()), (1, true, &["00100000 0001869F".to_owned()][..]));
        assert!(ask(&data, r#"{"do": "set", "name": "Bad", "on": true}"#).unwrap_err().to_string().contains("can't run"));
        assert!(ask(&data, r#"{"do": "set", "name": "Nothing", "on": true}"#).is_err());

        let added = ask(&data, r#"{"do": "add", "name": "Mine", "code": "00100010 00000005\n"}"#).unwrap();
        assert_eq!(names(&added), [("Mine", true, true), ("Bad", false, false), ("Max money", true, false)]);
        assert!(ask(&data, r#"{"do": "add", "name": "Max money", "code": "00100010 00000005"}"#).is_err(), "the name is taken");
        assert!(ask(&data, r#"{"do": "add", "name": "Broken", "code": "0010001 5"}"#).is_err());

        ask(&data, r#"{"do": "set", "name": "Max money", "on": false}"#).unwrap();
        ask(&data, r#"{"do": "set", "name": "Mine", "on": false}"#).unwrap();
        let file = cheats::load(&cheats::path(&data, GAME));
        assert_eq!((file.len(), file[0].name.as_str(), file[0].enabled), (1, "Mine", false));
        ask(&data, r#"{"do": "remove", "name": "Mine"}"#).unwrap();
        assert!(ask(&data, r#"{"do": "remove", "name": "Mine"}"#).is_err());
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_cheat_file_is_imported_off() {
        let data = folder("import");
        let import = |text: &str| ask(&data, &serde_json::json!({ "do": "import", "text": text }).to_string());
        import(DB).unwrap();
        let answer = import("Infinite HP\n00100000 00000063\nMax money\n00100000 00000001\nOdd\nF9000000 00000000\n").unwrap();
        assert_eq!(answer.said.as_deref(), Some("Cheats added: 2. Left out, their names are already in the list: 1. With codes that can't run here: 1."));
        assert!(answer.cheats.iter().all(|cheat| !cheat.on));
        assert!(import("nothing here").is_err());
        assert!(import(r#"{"settings": {}}"#).is_err(), "some other JSON");
        assert!(import(r#"{"0004000000123400": {"Two\nlines": ["00100000 00000001"]}}"#).is_err());
        assert_eq!(ask(&data, r#"{"do": "list"}"#).unwrap().cheats.len(), 4, "a refused file changes nothing");

        // a folder in the file's place can't be read, as a file of another owner can't
        let path = cheats::path(&data, GAME);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(ask(&data, r#"{"do": "add", "name": "Mine", "code": "00100010 00000005"}"#).is_err(), "not taken for no cheats");
        std::fs::remove_dir_all(&data).unwrap();
    }
}
