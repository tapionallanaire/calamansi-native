//! Title profiles and auto-discovery metadata for Calamansi Native.
//!
//! Profiles are loaded at compile time from `profiles/games/<title_id>/game.tsv`
//! by `crates/ctr-runtime/build.rs` so Rust, Android UI, and Python validation share
//! one canonical source of truth.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TitleProfile {
    pub title_id: u64,
    pub title_id_hex: String,
    pub product_code: String,
    pub name: String,
    pub region: String,
    pub status: String,
    pub baseline: u32,
    pub max_epoch: u32,
    pub holds: Vec<String>,
    pub default_res_scale: u32,
    pub default_anti_aliasing: u32,
    pub default_swap_screen: bool,
    pub default_texture_packs: bool,
    /// Whether the title runs as a New 3DS; none for the runtime's own default, which is one.
    pub new_3ds: Option<bool>,
    /// `native`, or `emulation` for a title that native play can't run although it has a profile.
    pub route: String,
    pub env_overrides: Vec<(String, String)>,
    pub overrides: Vec<String>,
    pub notes: String,
    pub search_tokens: Vec<String>,
}

include!(concat!(env!("OUT_DIR"), "/game_profiles_gen.rs"));

pub fn supported_titles() -> Vec<TitleProfile> {
    generated_profiles()
}

pub fn profile_for_title(title_id: u64) -> Option<TitleProfile> {
    generated_profiles()
        .into_iter()
        .find(|p| p.title_id == title_id)
}
