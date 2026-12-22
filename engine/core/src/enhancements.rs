//! enhancements, community codes like 60 FPS for the game builds they were tested on, players turn them on by name instead of pasting code

use crate::cheats::Cheat;

/// the codes, game after game, title id and name, then each enhancement's name, build, author, notes and code
const LIST: &str = include_str!("enhancements.txt");

/// one enhancement for a game
#[derive(Debug, Clone, PartialEq)]
pub struct Enhancement {
    pub name: String,
    pub author: String,
    /// what a player should know b4 turning it on, empty if nothing
    pub note: String,
    pub lines: Vec<String>,
}

/// the build a title runs, which an enhancement's code has to be made for:
/// its update's remaster version, or else its cartridge's. the remaster
/// version comes from the update's exheader, not its TMD: a CIA rebuilt by a
/// decryptor can carry a wrong title version, and the remaster version is
/// that version's major part, which every update raises.
pub fn build(title: &zakuro_fs::Title) -> String {
    match title.update() {
        Some(update) => format!("update {}", update.title.exheader.remaster_version),
        None => format!("rev{}", title.exheader.remaster_version),
    }
}

/// enhancements for a program_id game running build
pub fn for_title(program_id: u64, build: &str) -> Vec<Enhancement> {
    let mut found: Vec<Enhancement> = Vec::new();
    let (mut game, mut taking) = (false, false);
    for line in LIST.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')) {
        if let Some(header) = line.strip_prefix('=') {
            let id = header.split_whitespace().next().and_then(|id| u64::from_str_radix(id, 16).ok());
            game = id == Some(program_id);
            taking = false;
        } else if let Some((name, rest)) = line.split_once('|').filter(|_| game) {
            let mut fields = rest.split('|').map(str::trim);
            let made_for = fields.next().unwrap_or_default();
            taking = made_for == "any" || made_for == build;
            if taking {
                found.push(Enhancement {
                    name: name.trim().to_owned(),
                    author: fields.next().unwrap_or_default().to_owned(),
                    note: fields.next().unwrap_or_default().to_owned(),
                    lines: Vec::new(),
                });
            }
        } else if game && taking {
            if let Some(enhancement) = found.last_mut() {
                enhancement.lines.push(line.to_owned());
            }
        }
    }
    found
}

/// enhancements that leave out a title's own glow and have its 3D scene brightened in its
/// place: the title, the build, the enhancement, and the copy of the scene the title still
/// makes where the glow went, which marks the moment, after the 3D and before the 2D.
const TONED: [(u64, &str, &str, zakuro_gpu::ToneCopy); 12] = [
    (
        0x0004_0000_000A_0500,
        "rev0",
        "No glow",
        // Fire Emblem Awakening's scene, 256x416 RGBA8, into its glow's buffer
        // the lift, then 133% brightness, 102% contrast and 110% more saturation, chosen by eye
        AWAKENING_TONE,
    ),
    // Awakening EUR: the same glow pass (the same code from 0x18D368, EUR's place for USA's
    // 0x18D3A0) into the same buffers
    (0x0004_0000_0009_F100, "rev0", "No glow", AWAKENING_TONE),
    (0x0004_0000_001B_4000, "rev0", "No glow", ECHOES_TONE),
    // Echoes' update: its glow pass draws into the same buffers
    (0x0004_0000_001B_4000, "update 1", "No glow", ECHOES_TONE),
    // the Gen 7 Pokémon games, Sun, Moon, Ultra Sun and Ultra Moon, cartridge and v1.2: their
    // bloom pass copies the frame onto itself in place of its blur (enhancements.txt)
    (0x0004_0000_0016_4800, "rev0", "No ghosting", GEN7_TONE),
    (0x0004_0000_0016_4800, "update 2", "No ghosting", GEN7_TONE),
    (0x0004_0000_0017_5E00, "rev0", "No ghosting", GEN7_TONE),
    (0x0004_0000_0017_5E00, "update 2", "No ghosting", GEN7_TONE),
    (0x0004_0000_001B_5000, "rev0", "No ghosting", GEN7_TONE),
    (0x0004_0000_001B_5000, "update 2", "No ghosting", GEN7_TONE),
    (0x0004_0000_001B_5100, "rev0", "No ghosting", GEN7_TONE),
    (0x0004_0000_001B_5100, "update 2", "No ghosting", GEN7_TONE),
];

// Fire Emblem Echoes' battle scene, 256x400 RGBA8, copied onto itself where the bloom
// was left out, on every frame (enhancements.txt). a bloom of its brighter parts and a
// lift fitted to the game's own glow over 16 steady battle frames (mean colour, chroma,
// brightness percentiles and edges: bloom 1.3), then the bloom taken to 1.0, softer.
// faded: through the swirls the copy's line width says how much of it to lay
const ECHOES_TONE: zakuro_gpu::ToneCopy =
    zakuro_gpu::ToneCopy { input: 0x1800_0000, output: 0x1800_0000, size: 0x6_4000, lift: 0.3, gain: 1.0, contrast: 1.0, saturation: 1.1, bloom: 1.0, threshold: 0.4, faded: true };

// the Gen 7 Pokémon games' frame, 256x512 RGBA8, where their bloom was left out: a light
// bloom of its own, only of its brighter parts, a little of the game's look kept (the
// game's own lies over the whole 3D, warm, and ghosts above 1x). chosen by eye
const GEN7_TONE: zakuro_gpu::ToneCopy =
    zakuro_gpu::ToneCopy { input: 0x1800_0000, output: 0x1800_0000, size: 0x8_0000, lift: 0.0, gain: 1.0, contrast: 1.0, saturation: 1.0, bloom: 0.2, threshold: 0.65, faded: false };

const AWAKENING_TONE: zakuro_gpu::ToneCopy =
    zakuro_gpu::ToneCopy { input: 0x1800_0000, output: 0x1838_0000, size: 0x6_8000, lift: 1.0, gain: 1.33, contrast: 1.02, saturation: 1.375, bloom: 0.0, threshold: 0.0, faded: false };

/// the buffers a title draws twice as wide as the screen and halves itself, its own
/// supersampling, which the host's GPU draws at half the scale across above 1x: the title,
/// the build, and each buffer's address and width. at 1x the title's own halving stays.
const SQUEEZED: [(u64, &str, Buffers); 2] = [
    (0x0004_0000_001B_4000, "rev0", ECHOES_SCENE),
    (0x0004_0000_001B_4000, "update 1", ECHOES_SCENE),
];

// Fire Emblem Echoes' 3D scene, 480 of 512 columns drawn, color and depth, which a
// bilinear draw halves into the 240 of the top screen's (map and battle alike)
const ECHOES_SCENE: Buffers = &[(0x1F00_0000, 512), (0x1F30_0000, 512)];

/// buffers by address and width in pixels.
type Buffers = &'static [(u32, u32)];

/// the buffers of this build drawn at half the scale across above 1x, see SQUEEZED.
pub fn squeezed(program_id: u64, build: &str) -> Vec<(u32, u32)> {
    SQUEEZED.iter().filter(|&&(id, made_for, _)| id == program_id && made_for == build).flat_map(|&(.., buffers)| buffers.iter().copied()).collect()
}

/// buffers a build works on a tile at a time through the transfer engine and draws alike,
/// which the host's GPU keeps on itself whole: the title, the build, and each buffer's
/// address, length in bytes and width in pixels (RGBA8, tiled). every transfer, copy and
/// fill inside one goes in whole tiles, so what reads it at another width sees its tiles
/// in another order, which the GPU copies as they are at any scale, rather than the CPU
/// waiting for the buffer to come down.
const HELD: [(u64, &str, Regions); 3] = [
    (0x0004_0000_001B_4000, "rev0", ECHOES_GLOW),
    (0x0004_0000_001B_4000, "update 1", ECHOES_GLOW),
    (
        0x0004_0000_0017_9800,
        "rev0",
        // Fire Emblem Fates' battle glow, the same engine's: drawn at 128x256, read back at
        // 128x200 and worked on through the transfer engine on every battle frame
        &[(0x1F0A_6280, 0x2_0000, 128)],
    ),
];

/// buffers by address, length in bytes and width in pixels.
type Regions = &'static [(u32, u32, u32)];

// Fire Emblem Echoes' battle glow (the swirls into and out of a battle, a special
// attack's flash): the scene halved into it, padded, halved twice more inside it and
// read back at 64 and 32 wide by the blur draws drawn into it at 128
const ECHOES_GLOW: Regions = &[(0x1F10_8D00, 0x2_0000, 128)];

/// the buffers of this build the GPU keeps on itself whole, see HELD.
pub fn held(program_id: u64, build: &str) -> Vec<(u32, u32, u32)> {
    HELD.iter().filter(|&&(id, made_for, _)| id == program_id && made_for == build).flat_map(|&(.., regions)| regions.iter().copied()).collect()
}

/// the depth buffers, by title and build, that a title draws over memory it showed a color
/// buffer in a moment before, as a clear: whatever the GPU drew there as color is dead once the
/// depth buffer is looked up, so the host skips writing it back (which waits for the GPU). the
/// draws that clear them are shaded on the GPU, so their coverage of the color buffer can
/// not be checked from the CPU: each entry is a measured fact about one title, never general.
const DEAD_COLORS: [(u64, &str, &[u32]); 6] = [
    // Super Smash Bros. for Nintendo 3DS: the bottom screen's 256x320 color buffer shares
    // 0x1F320C00 with the top screen's 512x400 depth/stencil buffer, which the match clears
    // with draws every frame once the bottom screen has been shown (Battlefield)
    (0x0004_0000_000E_DF00, "rev0", &[0x1F32_0C00]),
    (0x0004_0000_000E_DF00, "update 34", &[0x1F32_0C00]),
    // the European (0xEE000) and Japanese (0xB8B00) releases, same buffers at the same address on the
    // cartridge-era base (rev2) and with the update, found by replaying the Battlefield route on each
    (0x0004_0000_000E_E000, "rev2", &[0x1F32_0C00]),
    (0x0004_0000_000E_E000, "update 34", &[0x1F32_0C00]),
    (0x0004_0000_000B_8B00, "rev2", &[0x1F32_0C00]),
    (0x0004_0000_000B_8B00, "update 34", &[0x1F32_0C00]),
];

/// the depth buffers of this build over which color the GPU drew is dead, see DEAD_COLORS.
pub fn dead_colors(program_id: u64, build: &str) -> Vec<u32> {
    DEAD_COLORS.iter().filter(|&&(id, made_for, _)| id == program_id && made_for == build).flat_map(|&(.., depth)| depth.iter().copied()).collect()
}

/// titles that draw a second picture for the top screen that is not the right eye's, so the right eye's draws are
/// never left out for them (zakuro_gpu right_eye.rs). Pocket Native's list (titles/<id>/profile.toml with
/// skip_right_eye = false, at 35d84e5), every release it has; not seen here, as it only shows in play.
const RIGHT_EYE_DRAWN: [u64; 11] = [
    // Luigi's Mansion 2
    0x0004_0000_0005_5F00,
    0x0004_0000_0007_6400,
    0x0004_0000_0007_6500,
    0x0004_0000_000D_0000,
    // Rayman Origins
    0x0004_0000_0005_7600,
    0x0004_0000_0005_A500,
    0x0004_0000_0008_4400,
    // Minecraft: New Nintendo 3DS Edition (Pocket Native took 0x17CA00 off the list again)
    0x0004_0000_0017_FD00,
    0x0004_0000_001B_8700,
    // Luigi's Mansion
    0x0004_0000_001D_1900,
    0x0004_0000_001D_1A00,
];

/// whether the title always has its right eye's pictures drawn, see RIGHT_EYE_DRAWN.
pub fn right_eye_drawn(program_id: u64) -> bool {
    RIGHT_EYE_DRAWN.contains(&program_id)
}

/// the enhancements of this build that leave out a glow, and the copy marking where the scene
/// is brightened in its place.
pub fn tones(program_id: u64, build: &str) -> Vec<(String, zakuro_gpu::ToneCopy)> {
    TONED.iter().filter(|&&(id, made_for, ..)| id == program_id && made_for == build).map(|&(_, _, name, tone)| (name.to_owned(), tone)).collect()
}

/// enhancements that are not the player's choice: they fix how a game looks when the host's GPU
/// draws it above the console's resolution, so they are on at 2x and up and off at 1x, where the
/// game looks as it does on a console.
const ABOVE_1X: [&str; 1] = ["No ghosting"];

/// whether the player turns an enhancement on and off, rather than the resolution, see ABOVE_1X.
pub fn players_choice(name: &str) -> bool {
    !ABOVE_1X.contains(&name)
}

/// whether an enhancement runs: the player's choice when it is one (named in on), else
/// whether resolution is above 1x.
pub fn enabled(name: &str, on: &[String], resolution: u32) -> bool {
    if players_choice(name) { on.iter().any(|chosen| chosen == name) } else { resolution > 1 }
}

/// the game's enhancements as cheats of its own, each turned on as enabled says,
/// which go nowhere near the player's cheat file.
pub fn cheats(program_id: u64, build: &str, on: &[String], resolution: u32) -> Vec<Cheat> {
    for_title(program_id, build)
        .into_iter()
        .map(|enhancement| {
            let credit = if enhancement.author == "community" {
                "Community code.".to_owned()
            } else if enhancement.author.eq_ignore_ascii_case("Calamansi") {
                "Built-in Calamansi Native enhancement.".to_owned()
            } else {
                format!("Code by {}, from the 60 FPS thread on GBAtemp.", enhancement.author)
            };
            let notes = [enhancement.note, credit].into_iter().filter(|line| !line.is_empty()).collect();
            let mut cheat = Cheat::new(&enhancement.name, enhancement.lines, notes);
            cheat.builtin = true;
            cheat.enabled = enabled(&enhancement.name, on, resolution);
            cheat
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// each enhancement is for its own game and build, w/ its note and author, and only its own code
    #[test]
    fn a_game_gets_the_enhancements_for_its_build() {
        let enhancements = for_title(0x0004_0000_0008_C300, "rev2");
        assert_eq!(enhancements.len(), 1);
        let fps = &enhancements[0];
        assert_eq!((fps.name.as_str(), fps.author.as_str()), ("60 FPS", "Hazerou"));
        assert!(!fps.note.is_empty());
        assert_eq!(fps.lines, ["D3000000 08000000", "2020A748 0000003C", "D2000000 00000000"]);
        assert!(for_title(0x0004_0000_0008_C300, "rev0").is_empty());
        assert!(for_title(0x0004_0000_0008_C300, "update 1").is_empty());

        let cheats = cheats(0x0004_0000_0008_C300, "rev2", &["60 FPS".to_owned()], 1);
        assert!(cheats[0].enabled && cheats[0].builtin);
        assert_eq!(cheats[0].notes.len(), 2);
    }

    /// an update's build comes from its exheader's remaster version, also when
    /// a decryptor left its TMD with the remaster version in place of the title
    /// version (ORAS v1.4: 7 instead of 7280).
    #[test]
    fn an_updates_build_is_its_remaster_version() {
        use zakuro_fs::testing::{cia, ncch, write};
        const GAME: u64 = 0x0004_0000_0011_C400;
        const UPDATE: u64 = 0x0004_000E_0011_C400;
        let game = write("enhancements-build", "game.cxi", &ncch(GAME, Some(&[1; 8]), &[]));
        let mut title = zakuro_fs::Title::load(&game).unwrap();
        assert_eq!(build(&title), "rev0");
        for tmd_version in [7280, 7] {
            let path = write("enhancements-build", "update.cia", &cia(UPDATE, tmd_version, &[(0, Some(&ncch(UPDATE, Some(&[2; 8]), &[])))]));
            let mut update = zakuro_fs::Update::load(&path).unwrap();
            update.title.exheader.remaster_version = 7;
            title.attach_update(update);
            assert_eq!(build(&title), "update 7", "TMD version {tmd_version}");
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_file(game).unwrap();
    }

    #[test]
    fn gen7_outlines_patches_are_limited_to_the_builds_they_were_checked_on() {
        // Ultra Sun's setter is 4 bytes before Ultra Moon's on the cartridge and in v1.2 (update 2);
        // Sun and Moon share theirs, v1.2 being update 2. each address was read in that build's code
        let builds: [(u64, &str, &str); 8] = [
            (0x0004_0000_0016_4800, "rev0", "0041B748 E320F000"),
            (0x0004_0000_0016_4800, "update 2", "0041CFCC E320F000"),
            (0x0004_0000_0017_5E00, "rev0", "0041B748 E320F000"),
            (0x0004_0000_0017_5E00, "update 2", "0041CFCC E320F000"),
            (0x0004_0000_001B_5000, "rev0", "0042E2B4 E320F000"),
            (0x0004_0000_001B_5000, "update 2", "0042FBA4 E320F000"),
            (0x0004_0000_001B_5100, "rev0", "0042E2B8 E320F000"),
            (0x0004_0000_001B_5100, "update 2", "0042FBA8 E320F000"),
        ];
        for (id, build, line) in builds {
            let outlines: Vec<_> = for_title(id, build).into_iter().filter(|code| code.name == "No Outlines").collect();
            assert_eq!(outlines.len(), 1, "{id:016X} {build}");
            assert_eq!(outlines[0].lines, [line], "{id:016X} {build}");
            let cheats = cheats(id, build, &["No Outlines".into()], 1);
            assert!(cheats.iter().find(|cheat| cheat.name == "No Outlines").unwrap().enabled);
            assert!(cheats.iter().filter(|cheat| cheat.name != "No Outlines").all(|cheat| !cheat.enabled));
        }
        for id in [0x0004_0000_0016_4800, 0x0004_0000_0017_5E00, 0x0004_0000_001B_5000, 0x0004_0000_001B_5100] {
            for unchecked in ["rev1", "update 1", "update 3"] {
                assert!(!for_title(id, unchecked).iter().any(|code| code.name == "No Outlines"), "{id:016X} {unchecked}");
            }
        }
    }

    #[test]
    fn gen7_has_no_ghosting_above_1x_on_the_builds_it_was_checked_on() {
        // the bloom pass's body past its checks, 17 words from 0x2C into it, each build's read in its own code:
        // Ultra Moon's pass is 4 bytes after Ultra Sun's on the cartridge and in v1.2 (update 2); Sun and Moon share
        // theirs. the last word goes back to the pass's own way out
        let builds: [(u64, &str, &str, &str); 8] = [
            (0x0004_0000_0016_4800, "rev0", "0041AB3C E59500E0", "0041AB7C EA000037"),
            (0x0004_0000_0016_4800, "update 2", "0041C3C0 E59500E0", "0041C400 EA000037"),
            (0x0004_0000_0017_5E00, "rev0", "0041AB3C E59500E0", "0041AB7C EA000037"),
            (0x0004_0000_0017_5E00, "update 2", "0041C3C0 E59500E0", "0041C400 EA000037"),
            (0x0004_0000_001B_5000, "rev0", "0042D6A8 E59500E0", "0042D6E8 EA000037"),
            (0x0004_0000_001B_5000, "update 2", "0042EF98 E59500E0", "0042EFD8 EA000037"),
            (0x0004_0000_001B_5100, "rev0", "0042D6AC E59500E0", "0042D6EC EA000037"),
            (0x0004_0000_001B_5100, "update 2", "0042EF9C E59500E0", "0042EFDC EA000037"),
        ];
        for (id, build, first, last) in builds {
            let ghosting: Vec<_> = for_title(id, build).into_iter().filter(|code| code.name == "No ghosting").collect();
            assert_eq!(ghosting.len(), 1, "{id:016X} {build}");
            let lines = &ghosting[0].lines;
            assert_eq!((lines.len(), lines[0].as_str(), lines[16].as_str()), (17, first, last), "{id:016X} {build}");
            // the frame the pass copies onto itself is where the GPU lays its light bloom
            let tone = tones(id, build).into_iter().find(|(name, _)| name == "No ghosting").map(|(_, tone)| tone);
            assert_eq!(tone.map(|tone| (tone.input, tone.output, tone.size)), Some((0x1800_0000, 0x1800_0000, 0x8_0000)), "{id:016X} {build}");
            // the resolution turns it on and off, whatever the player's list says
            let on = |chosen: &[String], resolution| cheats(id, build, chosen, resolution).into_iter().find(|cheat| cheat.name == "No ghosting").unwrap().enabled;
            assert!(on(&[], 2) && on(&[], 4), "{id:016X} {build}");
            assert!(!on(&["No ghosting".into()], 1), "{id:016X} {build}");
        }
        for id in [0x0004_0000_0016_4800, 0x0004_0000_0017_5E00, 0x0004_0000_001B_5000, 0x0004_0000_001B_5100] {
            for unchecked in ["rev1", "update 1", "update 3"] {
                assert!(!for_title(id, unchecked).iter().any(|code| code.name == "No ghosting"), "{id:016X} {unchecked}");
            }
        }
        assert!(!players_choice("No ghosting") && players_choice("No Outlines"));
    }

    #[test]
    fn oras_offers_no_60_fps_code_since_native_60_is_built_in() {
        // the community code doubles the game's speed (teton-dev/3comp#10); oras-mods' native 60 keeps it
        for id in [0x0004_0000_0011_C400, 0x0004_0000_0011_C500] {
            for build in ["rev3", "update 7"] {
                assert!(for_title(id, build).iter().all(|code| code.name != "60 FPS"), "{id:016X} {build}");
            }
        }
    }

    #[test]
    fn oras_outlines_patches_are_limited_to_the_builds_they_were_checked_on() {
        // the update's constants sit 0x28C past the cartridge's; both games share the addresses. Each build also NOPs
        // the main render path's call of the edge pass, so No Outlines does not draw the (then invisible) effect at all
        for id in [0x0004_0000_0011_C400, 0x0004_0000_0011_C500] {
            for (build, first, second, edge_call) in
                [("rev3", "00379EB4", "00379EB8", "0038C1C8"), ("update 7", "0037A140", "0037A144", "0038C454")]
            {
                let outlines: Vec<_> = for_title(id, build).into_iter().filter(|code| code.name == "No Outlines").collect();
                assert_eq!(outlines.len(), 1, "{id:016X} {build}");
                let patched = [format!("{first} 00000000"), format!("{second} 00000000"), format!("{edge_call} E320F000")];
                assert_eq!(
                    outlines[0].lines,
                    ["D3000000 00000000", &patched[0], &patched[1], &patched[2], "D2000000 00000000"],
                    "{id:016X} {build}"
                );
            }
            for unchecked in ["rev2", "update 6", "update 0"] {
                assert!(!for_title(id, unchecked).iter().any(|code| code.name == "No Outlines"), "{id:016X} {unchecked}");
            }
        }
    }

    /// the Gen 6 and Gen 7 games' 16:9 in their last update: the cartridge's code unchanged in the zeros after the
    /// update's text, called from the same instruction of the perspective setter. X and Y also have No Outlines there.
    #[test]
    fn pokemon_updates_have_the_cartridges_widescreen_at_their_own_addresses() {
        let builds: [(u64, &str, &str, u32, u32); 8] = [
            (0x0004_0000_0005_5D00, "rev0", "update 5", 0x002F_E1F0, 0x0053_ED60),
            (0x0004_0000_0005_5E00, "rev0", "update 5", 0x002F_E1F0, 0x0053_ED60),
            (0x0004_0000_0011_C400, "rev3", "update 7", 0x0031_5B68, 0x0057_9900),
            (0x0004_0000_0011_C500, "rev3", "update 7", 0x0031_5B68, 0x0057_9900),
            (0x0004_0000_0016_4800, "rev0", "update 2", 0x0035_AACC, 0x0059_7700),
            (0x0004_0000_0017_5E00, "rev0", "update 2", 0x0035_AACC, 0x0059_7700),
            (0x0004_0000_001B_5000, "rev0", "update 2", 0x0036_31E4, 0x005B_B900),
            (0x0004_0000_001B_5100, "rev0", "update 2", 0x0036_31E4, 0x005B_B900),
        ];
        let words = |id, build: &str, name: &str| -> Vec<(u32, u32)> {
            let code = for_title(id, build).into_iter().find(|code| code.name == name).unwrap_or_else(|| panic!("{id:016X} {build}: no {name}"));
            code.lines.iter().map(|line| (u32::from_str_radix(&line[..8], 16).unwrap(), u32::from_str_radix(&line[9..], 16).unwrap())).collect()
        };
        let target = |(site, word): (u32, u32)| site.wrapping_add(8).wrapping_add((((word << 8) as i32) >> 6) as u32);
        for (id, cartridge, update, hook, cave) in builds {
            let (rev, updated) = (words(id, cartridge, "16:9"), words(id, update, "16:9"));
            let (call, code) = updated.split_last().unwrap();
            assert_eq!((call.0, target(*call)), (hook, cave), "{id:016X}");
            let expected: Vec<(u32, u32)> = rev[..rev.len() - 1].iter().zip((cave..).step_by(4)).map(|(&(_, word), at)| (at, word)).collect();
            assert_eq!(code, expected, "{id:016X}");
            for unchecked in ["update 1", "update 3", "update 4", "update 6"] {
                assert!(!for_title(id, unchecked).iter().any(|code| code.name == "16:9"), "{id:016X} {unchecked}");
            }
        }
        for id in [0x0004_0000_0005_5D00, 0x0004_0000_0005_5E00] {
            for (build, sites) in [("rev0", [0x0036_1D34, 0x0036_1D38, 0x0037_4818]), ("update 5", [0x0036_2ED8, 0x0036_2EDC, 0x0037_59BC])] {
                let patched = [(sites[0], 0), (sites[1], 0), (sites[2], 0xE320_F000)];
                assert_eq!(words(id, build, "No Outlines")[1..4], patched, "{id:016X} {build}");
            }
        }
    }

    /// X and Y Legacy have titles of their own and are made from X's and Y's v1.5 update, whose No Outlines they take.
    #[test]
    fn xy_legacy_have_the_updates_no_outlines() {
        let outlines = |id, build: &str| for_title(id, build).into_iter().find(|code| code.name == "No Outlines").map(|code| code.lines);
        for (hack, game) in [(0x0004_0000_0E4C_3100, 0x0004_0000_0005_5D00), (0x0004_0000_0E4C_3200, 0x0004_0000_0005_5E00)] {
            let lines = outlines(hack, "rev5");
            assert!(lines.is_some() && lines == outlines(game, "update 5"), "{hack:016X}");
            assert!(outlines(hack, "rev0").is_none(), "{hack:016X}");
        }
    }

    /// X and Y Legacy's 16:9 is the update's, hooked at the same place, with its code in the zeros Legacy leaves
    /// before 0x53F000, branched to from the hook.
    #[test]
    fn xy_legacy_widescreen_hooks_its_own_cave() {
        let wide = |id| for_title(id, "rev5").into_iter().find(|code| code.name == "16:9").map(|code| code.lines).unwrap();
        let x = wide(0x0004_0000_0E4C_3100);
        assert_eq!(x, wide(0x0004_0000_0E4C_3200));
        assert_eq!(x.len(), 11);
        assert_eq!(x[0], "0053EFD4 EEB09B41"); // the instruction the hook replaces, first
        assert_eq!(x[10], "002FE1F0 EB090377"); // bl 0x53EFD4
        assert!(x[..10].iter().all(|line| ("0053EFD4".."0053F000").contains(&&line[..8])));
    }

    /// Awakening USA's 16:9, relocated from the EUR code: its sites, and a cave in the text
    /// mapping's padding past the static-constructor table the game walks at boot.
    #[test]
    fn awakening_usa_widescreen_writes_its_relocated_sites() {
        let id = 0x0004_0000_000A_0500;
        let wide = for_title(id, "rev0").into_iter().find(|code| code.name == "16:9").unwrap();
        // Calamansi's codes are for any build
        assert!(for_title(id, "rev1").iter().all(|code| code.author == "Calamansi"));
        assert_eq!(wide.lines.len(), 43);
        let words: Vec<(u32, u32)> = wide
            .lines
            .iter()
            .map(|line| (u32::from_str_radix(&line[..8], 16).unwrap(), u32::from_str_radix(&line[9..], 16).unwrap()))
            .collect();
        let sites: Vec<u32> = words.iter().map(|&(addr, _)| addr).filter(|addr| !(0x0045_9C00..0x0045_9CE0).contains(addr)).collect();
        assert_eq!(sites, [0x002F_DCAC, 0x003D_4DFC, 0x002E_9FAC, 0x002D_13AC]);
        // the map camera's 5:3 becomes 16:9, and the hooks branch into the cave
        assert!(words.contains(&(0x003D_4DFC, (16.0f32 / 9.0).to_bits())));
        assert!(words.iter().all(|&(addr, _)| addr < 0x0010_0000 + 0x0035_A000), "inside the text mapping");
        assert!(words.iter().filter(|&&(addr, _)| addr >= 0x0045_9B88).all(|&(addr, _)| addr >= 0x0045_9C00), "past the constructor table");
    }

    /// Awakening USA without its glow: the pass makes its copy of the scene, the moment the
    /// scene is brightened in its place, and then leaves for its own return at 0x18D98C.
    #[test]
    fn awakening_usa_without_glow_copies_the_scene_and_leaves() {
        let id = 0x0004_0000_000A_0500;
        let plain = for_title(id, "rev0").into_iter().find(|code| code.name == "No glow").unwrap();
        assert_eq!(plain.lines, ["0018D3F4 EA000164"]);
        // b 0x18D98C from 0x18D3F4, right after the call that copies the scene
        assert_eq!(0x0018_D3F4 + 8 + 4 * (0xEA00_0164u32 & 0x00FF_FFFF), 0x0018_D98C);
        let found = tones(id, "rev0");
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].0.as_str(), found[0].1.input, found[0].1.output, found[0].1.size), ("No glow", 0x1800_0000, 0x1838_0000, 0x6_8000));
        assert!(tones(id, "rev1").is_empty());
    }

    /// Awakening EUR has USA's enhancements at its own addresses: 16:9 is fe-awakening-recomp's
    /// own EUR code (USA's is relocated from it), the rest relocated from USA (relocate-eur.py).
    #[test]
    fn awakening_eur_has_the_usa_enhancements_at_its_addresses() {
        let (usa, eur) = (0x0004_0000_000A_0500, 0x0004_0000_0009_F100);
        let names = |id| for_title(id, "rev0").into_iter().filter(|e| e.author != "Calamansi").map(|e| e.name).filter(|n| !n.contains("baseline")).collect::<Vec<_>>();
        assert_eq!(names(eur), names(usa));
        let lines = |name: &str| for_title(eur, "rev0").into_iter().find(|e| e.name == name).unwrap().lines;
        let wide = lines("16:9");
        assert_eq!(wide.len(), 43);
        assert_eq!(&wide[..2], ["002FE310 EB0572FA", "0045AF00 EE18CA90"]);
        assert!(wide.contains(&format!("003D57F4 {:08X}", (16.0f32 / 9.0).to_bits())));
        assert_eq!(lines("No glow"), ["0018D3BC EA000164"]);
        let original = lines("Combat 60 fps (original speed)");
        assert_eq!(&original[..2], ["00100258 E3A01000", "001008C4 E3A02001"]);
        assert!(original.contains(&"002FB610 E5900010".to_owned()) && original.contains(&"002FB670 004D295C".to_owned()));
        assert_eq!(tones(eur, "rev0"), tones(usa, "rev0"));
        assert!(for_title(eur, "rev1").is_empty());
    }

    /// Echoes USA's 16:9: three projection builders' division by the aspect each become a call
    /// into its hook in the zeros after the text, written before the calls that reach it.
    #[test]
    fn echoes_usa_widescreen_hooks_each_projection_builder() {
        let id = 0x0004_0000_001B_4000;
        let wide = for_title(id, "rev0").into_iter().find(|code| code.name == "16:9").unwrap();
        let words: Vec<(u32, u32)> = wide
            .lines
            .iter()
            .map(|line| (u32::from_str_radix(&line[..8], 16).unwrap(), u32::from_str_radix(&line[9..], 16).unwrap()))
            .collect();
        let (cave, calls) = words.split_at(words.len() - 3);
        assert!(cave.iter().all(|&(addr, _)| (0x0052_7400..0x0052_8000).contains(&addr)), "after the No glow and Combat 60 fps caves, inside the text's last page");
        // bl from each builder's vdiv to its hook: 0x527400, 0x527430, 0x527460
        let target = |(site, word): (u32, u32)| site.wrapping_add(8).wrapping_add((((word << 8) as i32) >> 6) as u32);
        assert!(calls.iter().all(|&(_, word)| word >> 24 == 0xEB));
        let reached: Vec<(u32, u32)> = calls.iter().map(|&call| (call.0, target(call))).collect();
        assert_eq!(reached, [(0x0012_BC2C, 0x0052_7400), (0x003E_2B70, 0x0052_7430), (0x0019_1DDC, 0x0052_7460)]);
        // the aspect window, 1.6 up to 1.75, and the widening, 16/15
        assert!(cave.contains(&(0x0052_7490, 0x3FCC_CCCD)) && cave.contains(&(0x0052_7494, 0x0013_3333)));
        assert_eq!(f32::from_bits(cave.iter().find(|&&(addr, _)| addr == 0x0052_7498).unwrap().1), 16.0 / 15.0);
        // the window holds 5:3 and leaves out 4:3 and 16:9
        let inside = |aspect: f32| aspect.to_bits().wrapping_sub(0x3FCC_CCCD) < 0x0013_3333;
        assert!(inside(5.0 / 3.0) && !inside(4.0 / 3.0) && !inside(16.0 / 9.0));
    }

    /// Echoes' glow pass branches into code of its own at the end of the text, which leaves
    /// the pass out on steady frames and copies the scene onto itself for the tone.
    #[test]
    fn echoes_usa_without_glow_marks_the_scene_with_a_copy_onto_itself() {
        let id = 0x0004_0000_001B_4000;
        let plain = for_title(id, "rev0").into_iter().find(|code| code.name == "No glow").unwrap();
        // the branch goes in last, once what it reaches is there: b 0x527100 from 0x19AF30
        let branch = plain.lines.last().unwrap();
        assert_eq!(branch, "0019AF30 EA0E3072");
        assert_eq!(0x0019_AF30 + 8 + 4 * (0xEA0E_3072u32 & 0x00FF_FFFF), 0x0052_7100);
        // the cave, then the glow term taken out of the composite (0x19A998, 0x19A9F4) and of
        // the radial path's (0x19ADF8, 0x19AE58)
        let composites = plain.lines.len() - 5..plain.lines.len() - 1;
        assert!(plain.lines[..composites.start].iter().all(|line| line.starts_with("00527")));
        assert_eq!(&plain.lines[composites], ["0019A998 E3A01000", "0019A9F4 E3A01001", "0019ADF8 E3A01000", "0019AE58 E3A01001"]);
        let found = tones(id, "rev0");
        assert_eq!((found.len(), found[0].0.as_str(), found[0].1.input, found[0].1.output, found[0].1.size), (1, "No glow", 0x1800_0000, 0x1800_0000, 0x6_4000));
        // the copy's line width carries the glow's strength through the swirls, up to the
        // whole copy, 0x6400 units of 16 bytes: the cave's 0x6400 / (255^2 * 128^2), so a
        // battle's glow weight of 0x80, squared, gives the whole copy, and its clamp
        assert!(found[0].1.faded);
        let units = plain.lines.iter().find(|line| line.starts_with("005271C4")).unwrap();
        let units = f32::from_bits(u32::from_str_radix(&units[9..], 16).unwrap());
        assert!((units * 255.0 * 255.0 * 128.0 * 128.0 - 0x6400 as f32).abs() < 0.5, "{units}");
        assert!(plain.lines.contains(&"0052716C 83A01B19".to_owned()), "movhi r1, #0x6400");
        // the strength taken by the scene's own glow weight squared: ldrb r1, [r12, #0x10];
        // mul r2, r1, r1, a village's 0x40 a quarter of a battle's 0x80
        assert!(plain.lines.contains(&"00527144 E5DC1010".to_owned()) && plain.lines.contains(&"00527148 E0020191".to_owned()));
        // the cave stays clear of Combat 60 fps's at 0x527200
        assert!(plain.lines.iter().filter(|line| line.starts_with("00527")).all(|line| u32::from_str_radix(&line[..8], 16).unwrap() < 0x0052_7200));
    }

    /// Echoes' update (remaster version 1) has the rev0 enhancements relocated: the same number of
    /// words, each hook's call reaching the cave moved past the update's longer text (which ends
    /// at 0x5279A0), and the same buffers kept on the GPU.
    #[test]
    fn echoes_update_has_its_enhancements_relocated_past_its_text() {
        let id = 0x0004_0000_001B_4000;
        for name in ["No glow", "Combat 60 fps", "16:9"] {
            let lines = |build| for_title(id, build).into_iter().find(|code| code.name == name).unwrap().lines;
            assert_eq!(lines("update 1").len(), lines("rev0").len(), "{name}");
        }
        let words = |name: &str| -> Vec<(u32, u32)> {
            let code = for_title(id, "update 1").into_iter().find(|code| code.name == name).unwrap();
            code.lines.iter().map(|line| (u32::from_str_radix(&line[..8], 16).unwrap(), u32::from_str_radix(&line[9..], 16).unwrap())).collect()
        };
        let target = |(site, word): (u32, u32)| site.wrapping_add(8).wrapping_add((((word << 8) as i32) >> 6) as u32);
        let wide = words("16:9");
        let (cave, calls) = wide.split_at(wide.len() - 3);
        assert!(cave.iter().all(|&(addr, _)| (0x0052_79A0..0x0052_8000).contains(&addr)), "inside the text's last page, after its end");
        let reached: Vec<(u32, u32)> = calls.iter().map(|&call| (call.0, target(call))).collect();
        assert_eq!(reached, [(0x0012_CE80, 0x0052_7CC0), (0x003E_3580, 0x0052_7CF0), (0x0019_2FF0, 0x0052_7D20)]);
        assert!(cave.contains(&(0x0052_7D54, 0x0013_3333)) && cave.contains(&(0x0052_7D58, (16.0f32 / 15.0).to_bits())));
        let plain = words("No glow");
        assert_eq!(target(*plain.last().unwrap()), 0x0052_79C0);
        assert!(plain.iter().any(|&(addr, word)| addr >= 0x0052_79C0 && word == 0x005F_0DA4), "the glow state, 8 bytes on");
        let combat = words("Combat 60 fps");
        assert!(combat.iter().all(|&(addr, _)| addr >= 0x0052_79C0 || addr < 0x0050_0000), "no word in the text's own last bytes");
        assert!(combat.contains(&(0x0052_7C14, 0x005C_84CC)), "the frame pacing, 0xC on");
        assert_eq!(tones(id, "update 1"), tones(id, "rev0"));
        assert_eq!(squeezed(id, "update 1"), squeezed(id, "rev0"));
        assert_eq!(held(id, "update 1"), held(id, "rev0"));
    }

    #[test]
    fn every_listed_code_is_code() {
        for line in LIST.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with('=') && !line.contains('|')) {
            assert!(crate::cheats::is_code(line), "{line}");
        }
    }

    /// Fates Special Edition rev0 at 60 fps in battle: the wait for one vblank in the main loop and
    /// the delta clamped from 1, the two words found in the game's pacing (0x6DCA84), and the caves
    /// that step its frame-counted battle timers by that delta
    #[test]
    fn fates_special_rev0_combat_60_patches_its_wait_its_delta_and_its_frame_counted_timers() {
        let combat = for_title(0x0004_0000_0017_9800, "rev0").into_iter().find(|code| code.name == "Combat 60 fps").unwrap();
        let words: Vec<(u32, u32)> = combat
            .lines
            .iter()
            .map(|line| (u32::from_str_radix(&line[..8], 16).unwrap(), u32::from_str_radix(&line[9..], 16).unwrap()))
            .collect();
        // The main loop's wait and the delta's floor, then the calls into the caves.
        let sites = [
            (0x0010_6190, 0xE3A0_5001),
            (0x0010_98DC, 0x33A0_2001),
            (0x001F_1A80, 0xEB10_79DE),
            (0x001C_83EC, 0xEB11_1F96),
            (0x001C_8528, 0x1B11_1F4B),
            (0x001C_852C, 0xE320_F000),
            (0x0020_6DC4, 0xCB10_2535),
            (0x0020_6E28, 0xEB10_2517),
        ];
        for site in sites {
            assert!(words.contains(&site), "{site:08X?}");
        }
        // Everything else is the caves, in the text segment's zero padding (0x61011C..0x611000).
        let caves: Vec<u32> = words.iter().filter(|word| !sites.contains(word)).map(|&(address, _)| address).collect();
        assert_eq!(caves.len(), (0x0061_02B8 - 0x0061_0200) / 4);
        assert!(caves.iter().enumerate().all(|(i, &address)| address == 0x0061_0200 + 4 * i as u32));
        assert!(for_title(0x0004_0000_0017_9800, "rev1").is_empty());
    }

    /// Fates Special Edition's 16:9: the camera's draw (0x4DB474) calls, in place of one
    /// instruction after copying its projection, a hook in the zeros after the text, past Combat
    /// 60 fps's caves, written before the call that reaches it. The camera's own projection and
    /// frustum, which its aiming reads, are left as they are.
    #[test]
    fn fates_special_rev0_widescreen_widens_only_the_cameras_drawn_projection() {
        let wide = for_title(0x0004_0000_0017_9800, "rev0").into_iter().find(|code| code.name == "16:9").unwrap();
        let words: Vec<(u32, u32)> = wide
            .lines
            .iter()
            .map(|line| (u32::from_str_radix(&line[..8], 16).unwrap(), u32::from_str_radix(&line[9..], 16).unwrap()))
            .collect();
        let (&call, cave) = words.split_last().unwrap();
        assert!(cave.iter().enumerate().all(|(i, &(address, _))| address == 0x0061_0400 + 4 * i as u32), "one run from 0x610400");
        assert!(cave.last().unwrap().0 < 0x0061_0500, "inside the text's zero padding, clear of 0x610300's and the data");
        // bl from the draw's add r0, sp, #0x50 to the hook, which ends with that add and returns
        let target = |(site, word): (u32, u32)| site.wrapping_add(8).wrapping_add((((word << 8) as i32) >> 6) as u32);
        assert_eq!(call.1 >> 24, 0xEB);
        assert_eq!((call.0, target(call)), (0x004D_B490, 0x0061_0400));
        assert!(cave.contains(&(0x0061_0438, 0xE28D_0050)) && cave.contains(&(0x0061_043C, 0xE12F_FF1E)));
        // the aspect window, 1.6 up to 1.75, and m[0][0] 15/16 as large: 16/15 as wide
        assert!(cave.contains(&(0x0061_0440, 0x3FCC_CCCD)) && cave.contains(&(0x0061_0444, 0x0013_3333)));
        assert_eq!(f32::from_bits(cave.iter().find(|&&(addr, _)| addr == 0x0061_0448).unwrap().1), 15.0 / 16.0);
        // the window holds 5:3 and leaves out 4:3 and 16:9
        let inside = |aspect: f32| aspect.to_bits().wrapping_sub(0x3FCC_CCCD) < 0x0013_3333;
        assert!(inside(5.0 / 3.0) && !inside(4.0 / 3.0) && !inside(16.0 / 9.0));
    }

    /// Smash 3DS's 16:9 for the cartridge and for its v34.30.0 update: the same cave, each
    /// hooked by a bl in place of the builder's `vmov.f32 s17, s1` (0x10 into the builder, which is
    /// at 0x372AEC and 0x380BAC), with the cave in the zero padding after the text.
    #[test]
    fn smash_widescreen_hooks_the_perspective_builder_in_the_cartridge_and_in_the_update() {
        const SMASH: u64 = 0x0004_0000_000E_DF00;
        let words = |build: &str| -> Vec<(u32, u32)> {
            let wide = for_title(SMASH, build).into_iter().find(|code| code.name == "16:9").unwrap();
            wide.lines.iter().map(|line| (u32::from_str_radix(&line[..8], 16).unwrap(), u32::from_str_radix(&line[9..], 16).unwrap())).collect()
        };
        let target = |(site, word): (u32, u32)| site.wrapping_add(8).wrapping_add((((word << 8) as i32) >> 6) as u32);
        let mut caves = Vec::new();
        for (build, builder, cave_start, text_pages_end) in [("rev0", 0x0037_2AEC, 0x00A8_1500, 0x00A8_2000), ("update 34", 0x0038_0BAC, 0x00B6_1200, 0x00B6_2000)] {
            let all = words(build);
            let (&call, cave) = all.split_last().unwrap();
            assert!(cave.iter().enumerate().all(|(i, &(address, _))| address == cave_start + 4 * i as u32), "{build}: one run from the cave start");
            assert!(cave.last().unwrap().0 < text_pages_end, "{build}: inside the text's last page");
            assert_eq!(call.1 >> 24, 0xEB, "{build}: a bl");
            assert_eq!((call.0, target(call)), (builder + 0x10, cave_start), "{build}: hook");
            caves.push(cave.iter().map(|&(_, word)| word).collect::<Vec<_>>());
        }
        assert_eq!(caves[0], caves[1], "the cave does not depend on where it is");
        assert!(for_title(SMASH, "update 33").is_empty());
    }

    /// Each is a cave of the same shape in the zeros after the text, called by a bl where the game divides its aspect.
    #[test]
    fn ocarina_majora_and_luigi_widescreen_hook_their_aspect_divides() {
        let games: [(u64, &str, u32, &[u32]); 3] = [
            (0x0004_0000_0003_3500, "rev0", 0x004C_99B0, &[0x0047_8E90]),
            (0x0004_0000_0012_5500, "update 1", 0x0061_D1B0, &[0x0018_D534]),
            (0x0004_0000_001D_1900, "rev0", 0x0042_65C0, &[0x0030_3C28, 0x0028_0CF0]),
        ];
        for (title, build, cave_start, sites) in games {
            let wide = for_title(title, build).into_iter().find(|code| code.name == "16:9").unwrap();
            let words: Vec<(u32, u32)> = wide.lines.iter()
                .map(|line| (u32::from_str_radix(&line[..8], 16).unwrap(), u32::from_str_radix(&line[9..], 16).unwrap()))
                .collect();
            let (cave, calls) = words.split_at(words.len() - sites.len());
            assert!(cave.iter().enumerate().all(|(i, &(address, _))| address == cave_start + 4 * i as u32), "{title:016X}: one run");
            assert!(cave.last().unwrap().0 < (cave_start | 0xFFF), "{title:016X}: inside the text's last page");
            for (&(site, word), &expected) in calls.iter().zip(sites) {
                assert_eq!((site, word >> 24), (expected, 0xEB), "{title:016X}: a bl at the divide");
                assert_eq!(site.wrapping_add(8).wrapping_add((((word << 8) as i32) >> 6) as u32), cave_start, "{title:016X}: to the cave");
            }
        }
        assert!(!for_title(0x0004_0000_001D_1900, "rev0").iter().any(|code| code.name == "60 FPS"), "no 60 fps for Luigi's in 1.3");
    }

    #[test]
    fn echoes_and_fates_keep_their_glow_buffers_on_the_gpu() {
        assert_eq!(held(0x0004_0000_001B_4000, "rev0"), vec![(0x1F10_8D00, 0x2_0000, 128)]);
        assert_eq!(held(0x0004_0000_001B_4000, "update 1"), vec![(0x1F10_8D00, 0x2_0000, 128)]);
        assert_eq!(held(0x0004_0000_0017_9800, "rev0"), vec![(0x1F0A_6280, 0x2_0000, 128)]);
        assert!(held(0x0004_0000_000A_0500, "rev0").is_empty());
    }

    #[test]
    fn only_echoes_draws_its_scene_squeezed() {
        assert_eq!(squeezed(0x0004_0000_001B_4000, "rev0"), vec![(0x1F00_0000, 512), (0x1F30_0000, 512)]);
        assert_eq!(squeezed(0x0004_0000_001B_4000, "update 1"), vec![(0x1F00_0000, 512), (0x1F30_0000, 512)]);
        assert!(squeezed(0x0004_0000_000A_0500, "rev0").is_empty());
    }
}
