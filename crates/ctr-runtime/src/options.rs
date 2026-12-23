//! What the player chose for the console and for one game: the console's own settings (name, birthday, country,
//! language, sound, Miis), the console model and region, and the enhancements of the game's build. The app hands the
//! choices over before a launch; the enhancements also change while the game runs.

use crate::content::Laid;
use crate::gates::ResolvedProfileEnv;
use crate::profiles::{profile_for_title, TitleProfile};
use crate::NativeTitleSession;
use anyhow::{anyhow, ensure, Context, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use zakuro_common::ConsoleModel;
use zakuro_core::cheats::Cheat;
use zakuro_core::services::mii_selector::ImportedMiis;
use zakuro_core::{enhancements, Config, System};

/// The enhancement that widens a game's 3D, which only looks right on a top screen shown as wide.
const WIDE: &str = "16:9";
pub(crate) const WIDE_TOP: f32 = 240.0 * 16.0 / 9.0;
/// What the engine's list tells a player to do by hand, which `Screens::top_width` does.
const SET_THE_SHAPE: [&str; 2] = [": set the top screen shape to 16:9 too", " Set the top screen shape to 16:9 too."];
/// Left in the engine's list for its own tests, no choice for a player.
const TEST_CODES: [&str; 1] = ["Combat 30 baseline test"];

/// A 3DS's user name, in UTF-16 units.
const NAME_UNITS: usize = 10;
const DEFAULT_NAME: &str = "Cal";
const DAYS: [u8; 12] = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
/// The console's last language (traditional Chinese), sound output (surround) and region (Taiwan).
const LAST_LANGUAGE: u8 = 11;
const LAST_SOUND: u8 = 2;
const LAST_REGION: u8 = 6;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlayerOptions {
    pub username: String,
    pub birth_month: u8,
    pub birth_day: u8,
    /// A 3DS country number, 0 for the one that follows the game's region.
    pub country: u8,
    pub language: u8,
    pub sound_output: u8,
    /// The file of the imported Mii the player plays as, empty for the console's own.
    pub mii: String,
    /// None follows the game's own region.
    pub region: Option<u8>,
    /// None follows the game's profile.
    pub new_3ds: Option<bool>,
    /// By name; none follows the game's profile.
    pub enhancements: Option<Vec<String>>,
    /// Whether an installed texture pack is used; none follows the game's profile.
    pub texture_packs: Option<bool>,
    /// The number of this console once the player asked for a new one, its bits as a signed number. Without it the
    /// console stays the one it always was, whose number a save may be tied to.
    pub console_id: Option<i64>,
}

impl Default for PlayerOptions {
    fn default() -> Self {
        PlayerOptions {
            username: DEFAULT_NAME.to_owned(),
            birth_month: 1,
            birth_day: 1,
            country: 0,
            language: zakuro_core::services::cfg::LANGUAGE_ENGLISH,
            sound_output: zakuro_core::services::cfg::SOUND_STEREO,
            mii: String::new(),
            region: None,
            new_3ds: None,
            enhancements: None,
            texture_packs: None,
            console_id: None,
        }
    }
}

static NEXT_LAUNCH: Mutex<Option<PlayerOptions>> = Mutex::new(None);

/// Keeps the choices for the next [`NativeTitleSession::launch`].
pub fn set_next_launch(json: &str) -> Result<()> {
    *NEXT_LAUNCH.lock() = None;
    let options = PlayerOptions::parse(json)?;
    *NEXT_LAUNCH.lock() = Some(options);
    Ok(())
}

/// The choices of the launch that comes now, which are gone then.
pub fn take_next_launch() -> PlayerOptions {
    NEXT_LAUNCH.lock().take().unwrap_or_default()
}

impl PlayerOptions {
    pub fn parse(json: &str) -> Result<Self> {
        let mut options: PlayerOptions = serde_json::from_str(json).context("the console settings can't be read")?;
        options.username = console_name(&options.username);
        let days = usize::from(options.birth_month).checked_sub(1).and_then(|month| DAYS.get(month));
        ensure!(days.is_some_and(|days| (1..=*days).contains(&options.birth_day)), "{}/{} is no birthday", options.birth_month, options.birth_day);
        ensure!(options.language <= LAST_LANGUAGE, "a 3DS has no language {}", options.language);
        ensure!(options.sound_output <= LAST_SOUND, "a 3DS has no sound output {}", options.sound_output);
        ensure!(options.region.is_none_or(|region| region <= LAST_REGION), "a 3DS has no region {:?}", options.region);
        Ok(options)
    }

    /// Sets the console up. `resolved` says where the profile's enhancements came from.
    pub(crate) fn apply(&self, config: &mut Config, title_id: u64, data_dir: &Path, laid: &Laid, profile: Option<&TitleProfile>, resolved: &ResolvedProfileEnv) {
        let hacks_model = laid.old3ds().then_some(false);
        config.new3ds = self.new_3ds.or(hacks_model).or(profile.and_then(|profile| profile.new_3ds)).unwrap_or(true);
        config.model = if config.new3ds { ConsoleModel::New3ds } else { ConsoleModel::Old3ds };
        config.username = self.username.clone();
        config.birthday = (self.birth_month, self.birth_day);
        config.country = Some(self.country).filter(|&country| country != 0);
        config.language = self.language;
        config.sound_output = self.sound_output;
        config.texture_packs = self.texture_packs.unwrap_or(config.texture_packs);
        config.console_id = self.console_id.map_or(config.console_id, |id| id as u64);
        let console = console_dir(data_dir, laid);
        config.miis = self.imported_miis(&console);
        if laid.hack.is_some() {
            config.mii_resource = Some(crate::console_files::system_file(&console, crate::console_files::MII_RESOURCE)).filter(|path| path.is_file());
            config.shared_font = Some(crate::console_files::system_file(&console, crate::console_files::SHARED_FONT)).filter(|path| path.is_file());
        }
        let from_profile = resolved.active_switches.iter().any(|switch| switch.key == "ZAKURO_ENHANCE" && switch.source == "profile");
        let on = chosen_enhancements(std::env::var("ZAKURO_ENHANCE").ok(), from_profile, self.enhancements.as_deref());
        if !on.is_empty() {
            config.enhancements.insert(title_id, on);
        }
    }

    /// The Miis imported into the console's folder, and the one of them the player plays as.
    pub fn imported_miis(&self, console: &Path) -> ImportedMiis {
        ImportedMiis::load(&crate::console_files::mii_folder(console), &self.mii)
    }

    /// What can only be set once the game is loaded, as loading takes the region from the game and the renderer that
    /// started decides the resolution.
    pub(crate) fn apply_loaded(&self, system: &mut System) {
        if let Some(region) = self.region {
            system.config.region = region;
        }
        follow_resolution(system);
    }
}

/// Where the console's own files are: beside the hacks' data folders for a ROM hack (`hacks/<key>`), which has a
/// data folder of its own for its saves.
fn console_dir(data_dir: &Path, laid: &Laid) -> PathBuf {
    match data_dir.ancestors().nth(2) {
        Some(files) if laid.hack.is_some() => files.join("data"),
        _ => data_dir.to_path_buf(),
    }
}

/// A user name as a 3DS holds it, never cut inside a character. A blank one is the default.
fn console_name(name: &str) -> String {
    let mut units = 0;
    let name: String = name
        .trim()
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= NAME_UNITS
        })
        .collect();
    if name.is_empty() { DEFAULT_NAME.to_owned() } else { name }
}

/// The enhancements a launch turns on: an override from outside the profile, else the player's, else the profile's.
fn chosen_enhancements(switch: Option<String>, from_profile: bool, player: Option<&[String]>) -> Vec<String> {
    let names = match (switch, player) {
        (Some(names), _) if !from_profile => listed(&names),
        (_, Some(player)) => player.to_vec(),
        (Some(names), None) => listed(&names),
        (None, None) => Vec::new(),
    };
    one_rate(names)
}

fn listed(names: &str) -> Vec<String> {
    names.split(',').map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).collect()
}

/// Whether an enhancement sets how fast a game draws. Two at once run it at the wrong speed.
fn sets_rate(name: &str) -> bool {
    name == "60 FPS" || name.starts_with("Combat ")
}

/// Drops every frame rate enhancement after the first.
fn one_rate(mut names: Vec<String>) -> Vec<String> {
    let mut rated = false;
    names.retain(|name| !sets_rate(name) || !std::mem::replace(&mut rated, true));
    names
}

/// One enhancement as the app lists it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EnhancementRow {
    pub name: String,
    pub note: String,
    pub on: bool,
    /// One of the game's frame rates, of which only one is on.
    pub rate: bool,
}

/// The enhancements that are the player's to choose.
fn rows(cheats: &[Cheat]) -> Vec<EnhancementRow> {
    cheats
        .iter()
        .filter(|cheat| cheat.builtin && enhancements::players_choice(&cheat.name) && !TEST_CODES.contains(&cheat.name.as_str()))
        .map(|cheat| EnhancementRow {
            name: cheat.name.clone(),
            note: SET_THE_SHAPE.iter().fold(cheat.notes.first().cloned().unwrap_or_default(), |note, said| note.replace(said, "")),
            on: cheat.enabled,
            rate: sets_rate(&cheat.name),
        })
        .collect()
}

/// The enhancements for the build in a dump, or of the update `data_dir` has for it, on as the player chose or, with no choice, as its profile says.
pub fn enhancements_in_dump(dump: &Path, data_dir: &Path, chosen: Option<Vec<String>>) -> Result<Vec<EnhancementRow>> {
    let mut title = zakuro_fs::Title::load(dump).map_err(|e| anyhow!("load 3DS dump {}: {e}", dump.display()))?;
    if let Some(update) = crate::content::load(data_dir, title.program_id())?.update {
        zakuro_core::loader::attach_update(&mut title, &update.path);
    }
    let on = chosen.unwrap_or_else(|| {
        let profile = profile_for_title(title.program_id()).unwrap_or_default();
        profile.env_overrides.iter().filter(|(key, _)| key == "ZAKURO_ENHANCE").flat_map(|(_, names)| listed(names)).collect()
    });
    Ok(rows(&enhancements::cheats(title.program_id(), &enhancements::build(&title), &one_rate(on), 1)))
}

/// Whether the game draws its 3D for a 16:9 top screen.
pub(crate) fn widescreen(cheats: &[Cheat]) -> bool {
    cheats.iter().any(|cheat| cheat.builtin && cheat.enabled && cheat.name == WIDE)
}

/// Turns on the enhancements named and the ones the resolution decides, and the others off.
fn turn_on(cheats: &mut [Cheat], names: &[String], scale: u32) {
    for cheat in cheats.iter_mut().filter(|cheat| cheat.builtin) {
        cheat.enabled = enhancements::enabled(&cheat.name, names, scale);
    }
}

/// Turns on and off the enhancements that go with the resolution, by the one the game draws at now.
pub(crate) fn follow_resolution(system: &mut System) {
    let names: Vec<String> = system.cheats.iter().filter(|cheat| cheat.builtin && cheat.enabled).map(|cheat| cheat.name.clone()).collect();
    turn_on(&mut system.cheats, &names, system.gpu.scale());
}

impl NativeTitleSession {
    /// The running build's enhancements, as they are now.
    pub fn enhancements(&self) -> Vec<EnhancementRow> {
        rows(&self.system.cheats)
    }

    /// Turns on exactly these from the next frame on, and gives the top screen the shape that goes with them.
    pub fn set_enhancements(&mut self, names: Vec<String>) {
        turn_on(&mut self.system.cheats, &one_rate(names), self.system.gpu.scale());
        self.apply_screens();
    }

    /// Whether this is the title whose data is in `data_dir`: a ROM hack has its original's title ID.
    pub fn is_game(&self, title_id: u64, data_dir: &Path) -> bool {
        self.manifest.info.title_id == title_id && self.data_dir == data_dir
    }

    /// Reads the player's cheats from their file again, on and off as they are there now.
    pub fn reload_cheats(&mut self) {
        let path = zakuro_core::cheats::path(&self.data_dir, self.manifest.info.title_id);
        let mut cheats = zakuro_core::cheats::load(&path);
        cheats.extend(std::mem::take(&mut self.system.cheats).into_iter().filter(|cheat| cheat.builtin));
        self.system.cheats = cheats;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::supported_titles;

    const AWAKENING: u64 = 0x0004_0000_000A_0500;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }

    #[test]
    fn options_are_checked() {
        assert_eq!(PlayerOptions::parse("{}").unwrap(), PlayerOptions::default());
        let options = PlayerOptions::parse(r#"{"username": " Marth of Altea ", "birth_month": 2, "birth_day": 29, "language": 3, "new_3ds": false, "enhancements": []}"#).unwrap();
        assert_eq!((options.username.as_str(), options.new_3ds, options.enhancements), ("Marth of A", Some(false), Some(vec![])));
        assert_eq!(console_name("123456789\u{1F34B}"), "123456789", "a character of two units is not cut in half");
        assert_eq!(console_name("  "), DEFAULT_NAME);
        for bad in [r#"{"birth_month": 0}"#, r#"{"birth_month": 13}"#, r#"{"birth_month": 4, "birth_day": 31}"#, r#"{"language": 12}"#, r#"{"sound_output": 3}"#, r#"{"region": 7}"#, r#"{"other": 1}"#, "{"] {
            assert!(PlayerOptions::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn textures_and_the_console_number_stay_as_they_were_without_a_choice() {
        let resolved = ResolvedProfileEnv {
            title_id_hex: String::new(), profile_baseline: 0, max_epoch: 0, holds: vec![], frame_pace: String::new(), bg_pause: true, active_switches: vec![], driver_warning: None,
        };
        let applied = |json: &str| {
            let mut config = Config { texture_packs: false, ..Config::default() };
            PlayerOptions::parse(json).unwrap().apply(&mut config, AWAKENING, Path::new("none"), &Laid::default(), None, &resolved);
            (config.texture_packs, config.console_id)
        };
        assert_eq!(applied("{}"), (false, Config::default().console_id));
        assert_eq!(applied(r#"{"texture_packs": true, "console_id": -2}"#), (true, u64::MAX - 1));
    }

    #[test]
    fn a_hack_uses_the_consoles_files_of_every_game() {
        let hack = Laid { hack: Some(crate::content::Hack::default()), ..Laid::default() };
        assert_eq!(console_dir(Path::new("files/hacks/0004000000179800-vow"), &hack), Path::new("files/data"));
        assert_eq!(console_dir(Path::new("files/data"), &Laid::default()), Path::new("files/data"));
    }

    #[test]
    fn the_player_goes_before_the_profile_and_after_an_override() {
        let player = names(&["16:9"]);
        assert_eq!(chosen_enhancements(Some("60 FPS, No glow".into()), true, None), ["60 FPS", "No glow"]);
        assert_eq!(chosen_enhancements(Some("60 FPS".into()), true, Some(&player)), player);
        assert!(chosen_enhancements(Some("60 FPS".into()), true, Some(&[])).is_empty(), "all of them turned off");
        assert_eq!(chosen_enhancements(Some("60 FPS".into()), false, Some(&player)), ["60 FPS"]);
        assert_eq!(chosen_enhancements(None, false, Some(&names(&["Combat 60 fps (faster)", "16:9", "60 FPS"]))), ["Combat 60 fps (faster)", "16:9"]);
    }

    #[test]
    fn the_top_screen_is_wide_only_with_the_code_for_it() {
        let wide = |build| widescreen(&enhancements::cheats(AWAKENING, build, &names(&["16:9"]), 2));
        assert!(wide("rev0"));
        assert!(!wide("rev9"), "a build with no widescreen code");
        let mut cheats = enhancements::cheats(AWAKENING, "rev0", &names(&["16:9"]), 2);
        turn_on(&mut cheats, &names(&["No glow"]), 2);
        assert!(!widescreen(&cheats));
        assert_eq!(rows(&cheats).iter().filter(|row| row.on).map(|row| row.name.as_str()).collect::<Vec<_>>(), ["No glow"]);
    }

    #[test]
    fn a_list_leaves_out_what_is_no_choice() {
        let listed = rows(&enhancements::cheats(AWAKENING, "rev0", &[], 2));
        assert!(listed.iter().any(|row| row.name == WIDE && !row.note.contains("top screen shape")));
        assert!(listed.iter().all(|row| row.name != TEST_CODES[0]));
        let sun = rows(&enhancements::cheats(0x0004_0000_0016_4800, "rev0", &[], 2));
        assert!(sun.iter().all(|row| row.name != "No ghosting"), "the resolution decides it");
    }

    /// A misspelled name would leave a profile's enhancement off without a word.
    #[test]
    fn profiles_name_enhancements_the_engine_has() {
        let list = include_str!("../../../engine/core/src/enhancements.txt");
        for profile in supported_titles() {
            for name in profile.env_overrides.iter().filter(|(key, _)| key == "ZAKURO_ENHANCE").flat_map(|(_, names)| super::listed(names)) {
                let mut in_game = false;
                let found = list.lines().any(|line| {
                    if let Some(header) = line.strip_prefix('=') {
                        in_game = header.trim_start().starts_with(&profile.title_id_hex);
                    }
                    in_game && line.split_once('|').is_some_and(|(before, _)| before.trim() == name)
                });
                assert!(found, "{} has no enhancement {name}", profile.name);
            }
        }
    }
}
