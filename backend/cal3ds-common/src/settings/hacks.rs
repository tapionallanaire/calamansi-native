// SPDX-License-Identifier: GPL-3.0-or-later
//! What known titles need whatever the user chose.
// Ported from azahar-rf src/common/hacks. Copyright Citra / Azahar Emulator Project contributors.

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

/// `None` for a title that is not in the list of this hack. For [`Hack::DecryptionAuthorized`] that means no, although
/// the listed titles have [`HackMode::Allow`]: use [`is_listed`] there.
pub fn find_hack(hack: Hack, title_id: u64) -> Option<HackMode> {
    let entry = HACKS.iter().find(|(kind, _, titles)| *kind == hack && titles.contains(&title_id));
    entry.map(|(_, mode, _)| *mode)
}

/// For the hacks that are off unless the title is listed: decryption, shader fixup, friend code seed and texture copies.
pub fn is_listed(hack: Hack, title_id: u64) -> bool {
    find_hack(hack, title_id).is_some()
}

pub fn hack_mode(hack: Hack, title_id: u64) -> HackMode {
    find_hack(hack, title_id).unwrap_or_default()
}

/// The setting unless the title forces or forbids it.
pub fn with_hack(hack: Hack, title_id: u64, setting: bool) -> bool {
    match hack_mode(hack, title_id) {
        HackMode::Allow => setting,
        HackMode::Disallow => false,
        HackMode::Force => true,
    }
}

#[rustfmt::skip]
static HACKS: &[(Hack, HackMode, &[u64])] = &[
    (Hack::RightEyeDisable, HackMode::Disallow, &[
        // Luigi's Mansion
        0x0004_0000_001D_1900,
        0x0004_0000_001D_1A00,
        // Luigi's Mansion 2
        0x0004_0000_0005_5F00,
        0x0004_0000_0007_6500,
        0x0004_0000_0007_6400,
        0x0004_0000_000D_0000,
        // Rayman Origins
        0x0004_0000_0005_A500,
        0x0004_0000_0008_4400,
        0x0004_0000_0005_7600,
        // Minecraft: New Nintendo 3DS Edition
        0x0004_0000_001B_8700, // USA
        0x0004_0000_0017_CA00, // EUR
        0x0004_0000_0017_FD00, // JPN
    ]),
    (Hack::AccurateMultiplication, HackMode::Force, &[
        // The Legend of Zelda: Ocarina of Time 3D
        0x0004_0000_0003_3400, // JPN
        0x0004_0000_0003_3500, // USA
        0x0004_0000_0003_3600, // EUR
        0x0004_0000_0008_F800, // KOR
        0x0004_0000_0008_F900, // CHI
        // Mario & Luigi: Superstar Saga + Bowsers Minions
        0x0004_0000_001B_8F00, // USA
        0x0004_0000_001B_9000, // EUR
        0x0004_0000_0019_4B00, // JPN
        // Mario & Luigi: Bowsers Inside Story + Bowser Jrs Journey
        0x0004_0000_001D_1400, // USA
        0x0004_0000_001D_1500, // EUR
        0x0004_0000_001C_A900, // JPN
        // Mario & Luigi: Paper Jam
        0x0004_0000_0013_2600, // JPN
        0x0004_0000_0013_2700, // USA
        0x0004_0000_0013_2800, // EUR
        0x0004_0000_0018_A100, // EUR (Demo)
    ]),
    (Hack::DecryptionAuthorized, HackMode::Allow, &[
        // NIM
        0x0004_0130_0000_2C02, // Normal
        0x0004_0130_0000_2C03, // Safe mode
        0x0004_0130_2000_2C03, // New 3DS safe mode
        // DLP
        0x0004_0130_0000_2802,
    ]),
    (Hack::OnlineLleRequired, HackMode::Force, &[
        // eShop
        0x0004_0010_0002_0900, // JPN
        0x0004_0010_0002_1900, // USA
        0x0004_0010_0002_2900, // EUR
        0x0004_0010_0002_7900, // KOR
        0x0004_0010_0002_8900, // TWN
        // System Settings
        0x0004_0010_0002_0000, // JPN
        0x0004_0010_0002_1000, // USA
        0x0004_0010_0002_2000, // EUR
        0x0004_0010_0002_6000, // CHN
        0x0004_0010_0002_7000, // KOR
        0x0004_0010_0002_8000, // TWN
        // Nintendo Network ID Settings
        0x0004_0010_0002_BF00, // JPN
        0x0004_0010_0002_C000, // USA
        0x0004_0010_0002_C100, // EUR
        // System Settings
        0x0004_0030_0000_8202, // JPN
        0x0004_0030_0000_8F02, // USA
        0x0004_0030_0000_9802, // EUR
        0x0004_0030_0000_A102, // CHN
        0x0004_0030_0000_A902, // KOR
        0x0004_0030_0000_B102, // TWN
        // Pretendo Network's Nimbus
        0x0004_0000_0D40_D200,
    ]),
    (Hack::RegionFromSecure, HackMode::Force, &[
        // eShop
        0x0004_0010_0002_0900, // JPN
        0x0004_0010_0002_1900, // USA
        0x0004_0010_0002_2900, // EUR
        0x0004_0010_0002_7900, // KOR
        0x0004_0010_0002_8900, // TWN
        // System Settings
        0x0004_0010_0002_0000, // JPN
        0x0004_0010_0002_1000, // USA
        0x0004_0010_0002_2000, // EUR
        0x0004_0010_0002_6000, // CHN
        0x0004_0010_0002_7000, // KOR
        0x0004_0010_0002_8000, // TWN
        // Nintendo Network ID Settings
        0x0004_0010_0002_BF00, // JPN
        0x0004_0010_0002_C000, // USA
        0x0004_0010_0002_C100, // EUR
        // System Settings
        0x0004_0030_0000_8202, // JPN
        0x0004_0030_0000_8F02, // USA
        0x0004_0030_0000_9802, // EUR
        0x0004_0030_0000_A102, // CHN
        0x0004_0030_0000_A902, // KOR
        0x0004_0030_0000_B102, // TWN
        // NIM
        0x0004_0130_0000_2C02, // Normal
        0x0004_0130_0000_2C03, // Safe mode
        0x0004_0130_2000_2C03, // New 3DS safe mode
        // ACT
        0x0004_0130_0000_3802, // Normal
        // FRD
        0x0004_0130_0000_3202, // Normal
        0x0004_0130_0000_3203, // Safe mode
        0x0004_0130_2000_3203, // New 3DS safe mode
    ]),
    (Hack::RequiresShaderFixup, HackMode::Force, &[
    ]),
    (Hack::SpoofFriendCodeSeed, HackMode::Force, &[
        // Luigi's Mansion 3ds
        0x0004_0000_001D_1800, // JPN
        0x0004_0000_001D_1900, // USA
        0x0004_0000_001D_1A00, // EUR
    ]),
    (Hack::DelayTextureCopyCompletion, HackMode::Force, &[
        // Super Mario 3D Land
        0x0004_0000_0005_4100, // JPN
        0x0004_0000_0005_4000, // USA
        0x0004_0000_0005_3F00, // EUR
        0x0004_0000_0008_9E00, // CHN
        0x0004_0000_0008_9D00, // KOR
    ]),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_titles_override_the_setting() {
        // Luigi's Mansion must keep the right eye, Ocarina of Time 3D multiplies exactly, the eShop runs its own modules.
        assert!(!with_hack(Hack::RightEyeDisable, 0x0004_0000_001D_1900, true));
        assert!(with_hack(Hack::AccurateMultiplication, 0x0004_0000_0003_3500, false));
        assert!(with_hack(Hack::OnlineLleRequired, 0x0004_0010_0002_1900, false));
        assert!(with_hack(Hack::RegionFromSecure, 0x0004_0130_2000_3203, false));
        assert!(is_listed(Hack::DelayTextureCopyCompletion, 0x0004_0000_0005_4000));
    }

    #[test]
    fn other_titles_keep_the_setting() {
        // Super Mario 3D Land is in one list only.
        for setting in [false, true] {
            assert_eq!(with_hack(Hack::RightEyeDisable, 0x0004_0000_0005_4000, setting), setting);
            assert_eq!(with_hack(Hack::DecryptionAuthorized, 0x0004_0130_0000_2C02, setting), setting);
        }
        assert!(HACKS.iter().all(|(hack, _, _)| !is_listed(*hack, 0)));
    }

    /// Both answers of `hack_mode` are `Allow`, but only NIM and DLP may ask for decryption.
    #[test]
    fn decryption_is_only_for_listed_titles() {
        assert!(is_listed(Hack::DecryptionAuthorized, 0x0004_0130_0000_2802));
        assert!(!is_listed(Hack::DecryptionAuthorized, 0x0004_0000_0003_3500));
        assert_eq!(hack_mode(Hack::DecryptionAuthorized, 0x0004_0000_0003_3500), HackMode::Allow);
    }
}
