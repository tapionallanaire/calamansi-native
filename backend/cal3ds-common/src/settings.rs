// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-settings-hacks`: Settings, per-game overrides, hack table, build id and play time.

use cal3ds_api::Settings;
use std::path::Path;

/// Overrides that known titles need whatever the user chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hack {
    RightEyeDisable,
    AccurateMultiplication,
    DecryptionAuthorized,
    OnlineLleRequired,
    RegionFromSecure,
    RequiresShaderFixup,
    SpoofFriendCodeSeed,
    DelayTextureCopyCompletion,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HackMode {
    #[default]
    Allow,
    Disallow,
    Force,
}
pub fn hack_mode(hack: Hack, title_id: u64) -> HackMode {
    todo!("common-settings-hacks")
}
/// The setting unless the title forces or forbids it.
pub fn with_hack(hack: Hack, title_id: u64, setting: bool) -> bool {
    match hack_mode(hack, title_id) {
        HackMode::Allow => setting,
        HackMode::Disallow => false,
        HackMode::Force => true,
    }
}

/// Clamps every ranged field to the range in its doc comment.
pub fn sanitize(settings: &mut Settings) {
    todo!("common-settings-hacks")
}
/// Writes the settings that differ from the default to the log.
pub fn log_settings(settings: &Settings) {
    todo!("common-settings-hacks")
}
/// Build name and commit for the log and save states.
pub fn build_description() -> &'static str {
    todo!("common-settings-hacks")
}

/// Play time per title, in seconds.
pub struct PlayTime {
    _private: (),
}
impl PlayTime {
    pub fn open(file: &Path) -> Self {
        todo!("common-settings-hacks")
    }
    pub fn start(&mut self, title_id: u64) {
        todo!("common-settings-hacks")
    }
    /// Adds the time since `start` and saves.
    pub fn stop(&mut self) {
        todo!("common-settings-hacks")
    }
    pub fn seconds(&self, title_id: u64) -> u64 {
        todo!("common-settings-hacks")
    }
}
