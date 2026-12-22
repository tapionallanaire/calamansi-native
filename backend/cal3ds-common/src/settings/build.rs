// SPDX-License-Identifier: GPL-3.0-or-later
//! Which build this is. `build.rs` of this crate finds out.
// Ported from azahar-rf src/common/scm_rev.h. Copyright Citra / Azahar Emulator Project contributors.

pub const NAME: &str = "Calamansi Native";
/// The commit in full, or `UNKNOWN` without git and in a build for development.
pub const REVISION: &str = env!("CAL3DS_BUILD_REVISION");
pub const BRANCH: &str = env!("CAL3DS_BUILD_BRANCH");
/// The commit as `git describe` has it.
pub const DESCRIPTION: &str = env!("CAL3DS_BUILD_DESCRIPTION");
/// UTC, `2026-12-22T10:20:30Z`.
pub const DATE: &str = env!("CAL3DS_BUILD_DATE");
/// The tag of a release, otherwise `0`.
pub const VERSION: &str = env!("CAL3DS_BUILD_VERSION");
/// The tag of a release, otherwise the first digits of the commit.
pub const FULL_NAME: &str = env!("CAL3DS_BUILD_FULL_NAME");

/// A hash of the sources that shaders are made with. Shaders on disk with another one are of no use. `None` in a build
/// for development, which does not know: it must not use a cache from disk, unless that has a version of its own.
pub const SHADER_CACHE_VERSION: Option<&str> = option_env!("CAL3DS_BUILD_SHADER_CACHE");
/// The same for machine code of the recompiler.
pub const RECOMPILER_CACHE_VERSION: Option<&str> = option_env!("CAL3DS_BUILD_RECOMPILER_CACHE");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_build_is_described() {
        let shape: String = DATE.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
        assert_eq!(shape, "0000-00-00T00:00:00Z");
        assert!(DATE > "2026-12", "{DATE}");
        assert!(REVISION == "UNKNOWN" || REVISION.len() == 40 && REVISION.starts_with(FULL_NAME) || VERSION != "0");
        assert_eq!(SHADER_CACHE_VERSION.is_some(), RECOMPILER_CACHE_VERSION.is_some());
        assert!(SHADER_CACHE_VERSION.is_none_or(|version| Some(version) != RECOMPILER_CACHE_VERSION));
    }
}
