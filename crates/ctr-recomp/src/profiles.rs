//! Title-by-title verified native profiles (modeled on `games/<title_id>/game.tsv`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TitleProfile {
    pub title_id: u64,
    pub title_id_hex: String,
    pub product_code: String,
    pub name: String,
    pub region: String,
    pub default_res_scale: u32,
    pub default_swap_screen: bool,
    pub delay_render_us: u32,
    pub shaders_accurate_mul: bool,
    pub linear_filter: bool,
    pub disable_game_post_fx: bool,
    pub status: String,
}

/// All currently supported titles in the title-by-title native catalog.
pub fn supported_titles() -> Vec<TitleProfile> {
    vec![TitleProfile {
        title_id: 0x0004_0000_0009_6600,
        title_id_hex: "0004000000096600".to_owned(),
        product_code: "CTR-P-ACFE".to_owned(),
        name: "Castlevania: Lords of Shadow - Mirror of Fate".to_owned(),
        region: "USA".to_owned(),
        default_res_scale: 3,
        default_swap_screen: false,
        delay_render_us: 3000,
        shaders_accurate_mul: true,
        linear_filter: true,
        disable_game_post_fx: false,
        status: "Supported (3x Optimized)".to_owned(),
    }]
}

pub fn profile_for_title(title_id: u64) -> Option<TitleProfile> {
    supported_titles().into_iter().find(|p| p.title_id == title_id)
}
