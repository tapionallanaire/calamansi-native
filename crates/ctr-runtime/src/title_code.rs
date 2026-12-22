//! The C overrides compiled into a game, chosen by its title and by the build of its code.
//!
//! An override replaces the function at an address, and 3dsrecomp takes any address without a word.
//! Each cartridge revision and each update has its code elsewhere, so an override only goes into the
//! build it was made for, and a build nobody made overrides for gets none.

use std::borrow::Cow;

/// A build of a title's code, by the remaster version in its exheader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeBuild {
    /// the game file's own code
    Cartridge(u16),
    /// the code of the update installed over it
    Update(u16),
}

/// What a folder under `titles/<TITLE ID>/overrides/` says its files are made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // built by the generated table, whose titles may use one kind only
enum MadeFor {
    Build(CodeBuild),
    /// `cartridge/`: from a cartridge whose remaster version was not written down. Never an update.
    AnyCartridge,
}

impl MadeFor {
    fn fits(self, build: CodeBuild) -> bool {
        match self {
            MadeFor::Build(made_for) => made_for == build,
            MadeFor::AnyCartridge => matches!(build, CodeBuild::Cartridge(_)),
        }
    }
}

struct OverrideFile {
    title_id: u64,
    made_for: MadeFor,
    name: &'static str,
    source: &'static str,
}

include!(concat!(env!("OUT_DIR"), "/title_code_gen.rs"));

/// The overrides for a build of a title, as (file name, C source). Awakening's European release has the American
/// one's with every address moved to its place there.
pub fn overrides(title_id: u64, build: CodeBuild) -> Vec<(&'static str, Cow<'static, str>)> {
    if title_id == awakening_mods::EUR && build == CodeBuild::Cartridge(0) {
        let moved = |(name, source)| {
            let source = awakening_mods::relocate_source(title_id, name, source);
            (name, Cow::Owned(source.expect("awakening-mods' tests find a place for every address")))
        };
        return chosen(OVERRIDES, awakening_mods::OVERRIDES_TITLE, build).into_iter().map(moved).collect();
    }
    chosen(OVERRIDES, title_id, build).into_iter().map(|(name, source)| (name, Cow::Borrowed(source))).collect()
}

/// Whether the title has overrides, for this build of it or for another.
pub fn has_overrides(title_id: u64) -> bool {
    title_id == awakening_mods::EUR || OVERRIDES.iter().any(|file| file.title_id == title_id)
}

fn chosen(files: &[OverrideFile], title_id: u64, build: CodeBuild) -> Vec<(&'static str, &'static str)> {
    let fitting = |file: &&OverrideFile| file.title_id == title_id && file.made_for.fits(build);
    let exact: Vec<&str> =
        files.iter().filter(fitting).filter(|file| file.made_for != MadeFor::AnyCartridge).map(|file| file.name).collect();
    files
        .iter()
        .filter(fitting)
        // a file made for this very build takes the place of the general one of its name
        .filter(|file| file.made_for != MadeFor::AnyCartridge || !exact.contains(&file.name))
        .map(|file| (file.name, file.source))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_gets_only_the_overrides_made_for_it() {
        use CodeBuild::{Cartridge, Update};
        let file = |title_id, made_for, name, source| OverrideFile { title_id, made_for, name, source };
        let files = [
            file(1, MadeFor::AnyCartridge, "lz.c", "any"),
            file(1, MadeFor::AnyCartridge, "copy.c", "any"),
            file(1, MadeFor::Build(Cartridge(3)), "lz.c", "rev 3"),
            file(1, MadeFor::Build(Update(7)), "native60.c", "update 7"),
            file(2, MadeFor::Build(Cartridge(0)), "other.c", "other title"),
        ];
        assert_eq!(chosen(&files, 1, Cartridge(3)), [("copy.c", "any"), ("lz.c", "rev 3")]);
        assert_eq!(chosen(&files, 1, Cartridge(0)), [("lz.c", "any"), ("copy.c", "any")]);
        assert_eq!(chosen(&files, 1, Update(7)), [("native60.c", "update 7")]);
        assert!(chosen(&files, 1, Update(6)).is_empty());
        assert!(chosen(&files, 2, Cartridge(1)).is_empty());
    }

    /// An address two files of one build replace would not link, hours into a player's build.
    #[test]
    fn no_address_is_replaced_twice_in_a_build() {
        for file in OVERRIDES {
            let builds = match file.made_for {
                MadeFor::Build(build) => vec![build],
                MadeFor::AnyCartridge => vec![CodeBuild::Cartridge(u16::MAX)],
            };
            for build in builds {
                let mut seen = std::collections::HashSet::new();
                for (name, source) in overrides(file.title_id, build) {
                    for item in recomp3ds::overrides::parse(&source).unwrap_or_else(|e| panic!("{name}: {e}")) {
                        assert!(seen.insert((item.module.clone(), item.address)), "{:016X} {name}: 0x{:08X} twice", file.title_id, item.address);
                    }
                }
            }
        }
    }
}
