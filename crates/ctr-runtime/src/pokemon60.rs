//! The switches of the Gen 6 and Gen 7 Pokémon games' native 60 fps and Gen 7's Start-to-skip.
//!
//! Both are C overrides compiled into the game's library with its own code: `native60.c` and `start_skip.c` in
//! `titles/<title id>/overrides/<build>/`, written for every build by `tools/pokemon_native60.py`.

use crate::player;
use crate::title_code::{self, CodeBuild};

/// The switch each family's native 60 reads and the mask that turns all of it on (the files' `N60_DEFAULT` and
/// `G7_DEFAULT`); 0 leaves the game drawing as it does.
const GEN6: (&str, &str) = ("ORAS_NATIVE60", "0x3D87");
const GEN7: (&str, &str) = ("GEN7_NATIVE60", "0x3");

/// A title's native 60 switch and its on value, none for a title that has no native 60.
pub fn native60_switch(title_id: u64) -> Option<(&'static str, &'static str)> {
    match title_id {
        // Omega Ruby, Alpha Sapphire, X, Y, X Legacy, Y Legacy
        0x0004_0000_0011_C400 | 0x0004_0000_0011_C500 | 0x0004_0000_0005_5D00 | 0x0004_0000_0005_5E00
        | 0x0004_0000_0E4C_3100 | 0x0004_0000_0E4C_3200 => Some(GEN6),
        // Sun, Moon, Ultra Sun, Ultra Moon
        0x0004_0000_0016_4800 | 0x0004_0000_0017_5E00 | 0x0004_0000_001B_5000 | 0x0004_0000_001B_5100 => Some(GEN7),
        _ => None,
    }
}

/// Whether this build of a title's code has native 60 compiled in: not when nobody made it for its revision or
/// update. A library from another version of the app doesn't start (`builder::load_build_manifest`).
pub fn built_in(title_id: u64, build: CodeBuild) -> bool {
    native60_switch(title_id).is_some() && title_code::overrides(title_id, build).iter().any(|(name, _)| *name == "native60.c")
}

/// What the player chose for the game that starts next or runs now. Native 60 is read once, when the game
/// starts (none leaves it to the profile); Start-to-skip each time Start is pressed in a cutscene.
pub fn choose(native60: Option<bool>, start_skip: bool) {
    for (key, on) in [GEN6, GEN7] {
        player::choose(key, native60.map(|wanted| if wanted { on } else { "0" }));
    }
    player::choose("GEN7_START_SKIP", Some(if start_skip { "1" } else { "0" }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// Every (title id, folder of a build) that has a native60.c.
    fn builds() -> Vec<(u64, PathBuf)> {
        let titles = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../titles");
        let mut found = Vec::new();
        for title in std::fs::read_dir(titles).unwrap().flatten() {
            let Ok(title_id) = u64::from_str_radix(&title.file_name().to_string_lossy(), 16) else { continue };
            let Ok(folders) = std::fs::read_dir(title.path().join("overrides")) else { continue };
            found.extend(folders.flatten().map(|build| build.path()).filter(|build| build.join("native60.c").is_file()).map(|build| (title_id, build)));
        }
        found
    }

    /// The value of a mask the C file defines as `#define NAME (A | B)`, from A's and B's own definitions.
    fn mask(text: &str, name: &str) -> u32 {
        let line = text.lines().find(|line| line.starts_with(&format!("#define {name} "))).unwrap();
        let bit = |name: &str| {
            let words: Vec<&str> = text
                .lines()
                .map(|line| line.trim().trim_start_matches("#define ").split_whitespace())
                .find_map(|mut words| (words.next() == Some(name)).then(|| words.collect()))
                .unwrap_or_else(|| panic!("{name} is not defined"));
            match words.as_slice() {
                ["=", "1u", "<<", shift, ..] => 1u32 << shift.trim_end_matches(',').parse::<u32>().unwrap(),
                [value, ..] => value.trim_end_matches('u').parse().unwrap(),
                [] => panic!("{name} has no value"),
            }
        };
        line.split_once('(').unwrap().1.trim_end_matches(')').split('|').map(|name| bit(name.trim())).sum()
    }

    #[test]
    fn every_builds_files_match_its_switch() {
        let builds = builds();
        assert_eq!(builds.len(), 18);
        for (title_id, build) in builds {
            let (key, on) = native60_switch(title_id).unwrap();
            let text = std::fs::read_to_string(build.join("native60.c")).unwrap();
            assert!(text.contains(&format!("getenv(\"{key}\")")), "{}", build.display());
            let default = if key == GEN6.0 { "N60_DEFAULT" } else { "G7_DEFAULT" };
            assert_eq!(u32::from_str_radix(&on[2..], 16).unwrap(), mask(&text, default), "{}", build.display());
            assert_eq!(build.join("start_skip.c").is_file(), key == GEN7.0, "{}", build.display());

            // no address is replaced twice
            let files = recomp3ds::overrides::load(&build).unwrap();
            let marks: Vec<_> = files.iter().flat_map(|file| &file.overrides).map(|item| (&item.module, item.address)).collect();
            let distinct: std::collections::HashSet<_> = marks.iter().collect();
            assert_eq!(distinct.len(), marks.len(), "{}", build.display());
            let folder = build.file_name().unwrap().to_string_lossy().into_owned();
            let (kind, version) = folder.split_once('-').unwrap();
            let version = version.parse().unwrap();
            let made_for = if kind == "update" { CodeBuild::Update(version) } else { CodeBuild::Cartridge(version) };
            assert!(built_in(title_id, made_for), "{}", build.display());
            assert!(!built_in(title_id, CodeBuild::Update(99)));
        }
        assert!(!built_in(0x0004_0000_000A_0500, CodeBuild::Cartridge(0)));
    }
}
