//! The one-screen layout that follows a Gen 6 or Gen 7 Pokémon game: what its two screens show
//! ([`scene`]), when the touch screen comes in ([`one_screen`]), and a Gen 6 battle's buttons
//! over the top screen ([`battle_buttons`], [`gen6_text`]). Nothing of a game is shipped.
//!
//! Based on PokeDaisy by Lidor Itzhari - https://pokedaisy.com (see NOTICE).

pub mod battle_buttons;
pub mod gen6_text;
pub mod one_screen;
pub mod scene;

/// where the work shows its credits it must show this line (NOTICE).
pub const ATTRIBUTION: &str = "Based on PokeDaisy by Lidor Itzhari - https://pokedaisy.com";

pub const OMEGA_RUBY: u64 = 0x0004_0000_0011_C400;
pub const ALPHA_SAPPHIRE: u64 = 0x0004_0000_0011_C500;
pub const POKEMON_X: u64 = 0x0004_0000_0005_5D00;
pub const POKEMON_Y: u64 = 0x0004_0000_0005_5E00;
pub const SUN: u64 = 0x0004_0000_0016_4800;
pub const MOON: u64 = 0x0004_0000_0017_5E00;
pub const ULTRA_SUN: u64 = 0x0004_0000_001B_5000;
pub const ULTRA_MOON: u64 = 0x0004_0000_001B_5100;
/// the program IDs the X and Y Legacy patcher gives its builds.
pub const X_LEGACY: u64 = 0x0004_0000_0E4C_3100;
pub const Y_LEGACY: u64 = 0x0004_0000_0E4C_3200;

/// The remaster versions (the update's exheader) of the last updates, which relink the code.
pub const ORAS_UPDATE: u16 = 7; // 1.4
pub const XY_UPDATE: u16 = 5; // 1.5
pub const GEN7_UPDATE: u16 = 2; // 1.2
