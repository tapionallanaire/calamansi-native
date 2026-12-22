// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-bundled-mods`: Built-in game mods (60/120 FPS, 16:9, wide fade, free camera, no-LOD): assets, matching, conflict rules, save-state fix-up.
//!
//! The mods that come with the app: which there are for a title, and whether they go with the user's own.
//! `cal3ds_hle::bundled_mods` applies them. The folder holds `<title>/<kind>/mod.ini` and `code.ips`.
//!
//! The patches themselves are not in this repository; the owner decides whether they ship.

use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Kind {
    Fps60,
    Fps120,
    Wide,
    WideFade,
    FreeCamera,
    NoLod,
}

#[derive(Clone, Debug)]
pub struct BundledMod {
    pub kind: Kind,
    pub name: String,
    /// Refreshes per 60 Hz frame of the console it needs.
    pub refresh_multiplier: u32,
    /// Code hashes it is for.
    pub builds: Vec<[u8; 32]>,
}

pub fn list(root: &Path, title_id: u64) -> Vec<BundledMod> {
    todo!("rf-delta-bundled-mods")
}
/// Mods that cannot run together, among the chosen ones.
pub fn conflicts(mods: &[BundledMod]) -> Vec<(Kind, Kind)> {
    todo!("rf-delta-bundled-mods")
}
