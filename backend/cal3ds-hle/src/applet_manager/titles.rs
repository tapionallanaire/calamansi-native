// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/apt/applet_manager.cpp. Copyright Citra / Azahar Emulator Project
// contributors.
//! Unit `svc-a-apt-manager`: the titles that applets are, by region.

use super::AppletId;

/// Japan, USA, Europe, Australia, China, Korea, Taiwan. 0 where there is none.
type ByRegion = [u64; 7];

/// An applet can have two numbers: started by an application, or by another applet. `MiiversePost` is from the NS of
/// system version 4.5.
#[rustfmt::skip]
const APPLETS: [([u32; 2], ByRegion); 20] = [
    /* HomeMenu */ ([0x101, 0], [0x0004_0030_0000_8202, 0x0004_0030_0000_8F02, 0x0004_0030_0000_9802, 0x0004_0030_0000_8202, 0x0004_0030_0000_A102, 0x0004_0030_0000_A902, 0x0004_0030_0000_B102]),
    /* AlternateMenu */ ([0x103, 0], [0x0004_0030_0000_8102, 0x0004_0030_0000_8102, 0x0004_0030_0000_8102, 0x0004_0030_0000_8102, 0x0004_0030_0000_8102, 0x0004_0030_0000_8102, 0x0004_0030_0000_8102]),
    /* Camera */ ([0x110, 0], [0x0004_0030_0000_8402, 0x0004_0030_0000_9002, 0x0004_0030_0000_9902, 0x0004_0030_0000_8402, 0x0004_0030_0000_A202, 0x0004_0030_0000_AA02, 0x0004_0030_0000_B202]),
    /* FriendList */ ([0x112, 0], [0x0004_0030_0000_8D02, 0x0004_0030_0000_9602, 0x0004_0030_0000_9F02, 0x0004_0030_0000_8D02, 0x0004_0030_0000_A702, 0x0004_0030_0000_AF02, 0x0004_0030_0000_B702]),
    /* GameNotes */ ([0x113, 0], [0x0004_0030_0000_8702, 0x0004_0030_0000_9302, 0x0004_0030_0000_9C02, 0x0004_0030_0000_8702, 0x0004_0030_0000_A502, 0x0004_0030_0000_AD02, 0x0004_0030_0000_B502]),
    /* InternetBrowser */ ([0x114, 0], [0x0004_0030_0000_8802, 0x0004_0030_0000_9402, 0x0004_0030_0000_9D02, 0x0004_0030_0000_8802, 0x0004_0030_0000_A602, 0x0004_0030_0000_AE02, 0x0004_0030_0000_B602]),
    /* InstructionManual */ ([0x115, 0], [0x0004_0030_0000_8602, 0x0004_0030_0000_9202, 0x0004_0030_0000_9B02, 0x0004_0030_0000_8602, 0x0004_0030_0000_A402, 0x0004_0030_0000_AC02, 0x0004_0030_0000_B402]),
    /* Notifications */ ([0x116, 0], [0x0004_0030_0000_8E02, 0x0004_0030_0000_9702, 0x0004_0030_0000_A002, 0x0004_0030_0000_8E02, 0x0004_0030_0000_A802, 0x0004_0030_0000_B002, 0x0004_0030_0000_B802]),
    /* Miiverse */ ([0x117, 0], [0x0004_0030_0000_BC02, 0x0004_0030_0000_BD02, 0x0004_0030_0000_BE02, 0x0004_0030_0000_BC02, 0x0004_0030_0000_9E02, 0x0004_0030_0000_9502, 0x0004_0030_0000_B902]),
    /* MiiversePost */ ([0x118, 0], [0x0004_0030_0000_BA02, 0x0004_0030_0000_BA02, 0x0004_0030_0000_BA02, 0x0004_0030_0000_BA02, 0x0004_0030_0000_BA02, 0x0004_0030_0000_BA02, 0x0004_0030_0000_BA02]),
    /* AmiiboSettings */ ([0x119, 0], [0x0004_0030_0000_9502, 0x0004_0030_0000_9E02, 0x0004_0030_0000_B902, 0x0004_0030_0000_9502, 0, 0x0004_0030_0000_8C02, 0x0004_0030_0000_BF02]),
    /* SoftwareKeyboard1 */ ([0x201, 0x401], [0x0004_0030_0000_C002, 0x0004_0030_0000_C802, 0x0004_0030_0000_D002, 0x0004_0030_0000_C002, 0x0004_0030_0000_D802, 0x0004_0030_0000_DE02, 0x0004_0030_0000_E402]),
    /* Ed1 */ ([0x202, 0x402], [0x0004_0030_0000_C102, 0x0004_0030_0000_C902, 0x0004_0030_0000_D102, 0x0004_0030_0000_C102, 0x0004_0030_0000_D902, 0x0004_0030_0000_DF02, 0x0004_0030_0000_E502]),
    /* PnoteApp */ ([0x204, 0x404], [0x0004_0030_0000_C302, 0x0004_0030_0000_CB02, 0x0004_0030_0000_D302, 0x0004_0030_0000_C302, 0x0004_0030_0000_DB02, 0x0004_0030_0000_E102, 0x0004_0030_0000_E702]),
    /* SnoteApp */ ([0x205, 0x405], [0x0004_0030_0000_C402, 0x0004_0030_0000_CC02, 0x0004_0030_0000_D402, 0x0004_0030_0000_C402, 0x0004_0030_0000_DC02, 0x0004_0030_0000_E202, 0x0004_0030_0000_E802]),
    /* Error */ ([0x206, 0x406], [0x0004_0030_0000_C502, 0x0004_0030_0000_C502, 0x0004_0030_0000_C502, 0x0004_0030_0000_C502, 0x0004_0030_0000_CF02, 0x0004_0030_0000_CF02, 0x0004_0030_0000_CF02]),
    /* Mint */ ([0x207, 0x407], [0x0004_0030_0000_C602, 0x0004_0030_0000_CE02, 0x0004_0030_0000_D602, 0x0004_0030_0000_C602, 0x0004_0030_0000_DD02, 0x0004_0030_0000_E302, 0x0004_0030_0000_E902]),
    /* Extrapad */ ([0x208, 0x408], [0x0004_0030_0000_CD02, 0x0004_0030_0000_CD02, 0x0004_0030_0000_CD02, 0x0004_0030_0000_CD02, 0x0004_0030_0000_D502, 0x0004_0030_0000_D502, 0x0004_0030_0000_D502]),
    /* Memolib */ ([0x209, 0x409], [0x0004_0030_0000_F602, 0x0004_0030_0000_F602, 0x0004_0030_0000_F602, 0x0004_0030_0000_F602, 0x0004_0030_0000_F602, 0x0004_0030_0000_F602, 0x0004_0030_0000_F602]),
    /* Tiger */ ([0x301, 0], [0x0004_0010_0002_0900, 0x0004_0010_0002_1900, 0x0004_0010_0002_2900, 0x0004_0010_0002_0900, 0, 0x0004_0010_0002_7900, 0x0004_0010_0002_8900]),
];
/// The New 3DS has a browser of its own.
#[rustfmt::skip]
const NEW_3DS_BROWSER: ByRegion = [0x0004_0030_2000_8802, 0x0004_0030_2000_9402, 0x0004_0030_2000_9D02, 0x0004_0030_2000_8802, 0, 0x0004_0030_2000_AE02, 0];

/// Titles that every program asks for by the number of the first region.
#[rustfmt::skip]
const CONVERTED: [ByRegion; 3] = [
    /* MSET */ [0x0004_0010_0002_0000, 0x0004_0010_0002_1000, 0x0004_0010_0002_2000, 0x0004_0010_0002_0000, 0x0004_0010_0002_6000, 0x0004_0010_0002_7000, 0x0004_0010_0002_8000],
    /* eShop */ [0x0004_0010_0002_0900, 0x0004_0010_0002_1900, 0x0004_0010_0002_2900, 0x0004_0010_0002_0900, 0x0004_0010_0002_0900, 0x0004_0010_0002_7900, 0x0004_0010_0002_8900],
    /* NNID Settings */ [0x0004_0010_0002_BF00, 0x0004_0010_0002_C000, 0x0004_0010_0002_C100, 0x0004_0010_0002_BF00, 0x0004_0010_0002_BF00, 0x0004_0010_0002_BF00, 0x0004_0010_0002_BF00],
];

impl AppletId {
    /// `GetTitleIdForApplet` for an Old 3DS. `None` for an applet that is not known or not there in the region.
    pub fn title_id(self, region: u32) -> Option<u64> {
        let titles = APPLETS.iter().find(|(ids, _)| self != Self::NONE && ids.contains(&self.0))?.1;
        titles.get(region as usize).copied().filter(|title| *title != 0)
    }
    /// `GetTitleIdForApplet`: a New 3DS has some applets of its own.
    pub fn title_id_on(self, region: u32, new_3ds: bool) -> Option<u64> {
        let own = NEW_3DS_BROWSER.get(region as usize).copied();
        let own = own.filter(|title| *title != 0 && new_3ds && self == Self::INTERNET_BROWSER);
        own.or_else(|| self.title_id(region))
    }
}

/// `ConvertTitleID`: the system settings, the eShop and the NNID settings of the region.
pub(super) fn convert(title_id: u64, region: u32) -> u64 {
    let titles = CONVERTED.iter().find(|titles| titles[0] == title_id);
    titles.and_then(|titles| titles.get(region as usize)).copied().unwrap_or(title_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_of_applets() {
        let title = |id, region| AppletId(id).title_id_on(region, false);
        assert_eq!(title(0x101, 1), Some(0x0004_0030_0000_8F02));
        assert_eq!((title(0x201, 2), title(0x401, 2)), (Some(0x0004_0030_0000_D002), Some(0x0004_0030_0000_D002)));
        assert_eq!(title(0x301, 6), Some(0x0004_0010_0002_8900));
        // Not in China, no such applet, no such region.
        assert_eq!([title(0x301, 4), title(0x119, 4), title(0, 0), title(0x300, 0), title(0x101, 7)], [None; 5]);
    }

    #[test]
    fn a_new_3ds_has_its_own_browser() {
        let browser = |region, new| AppletId::INTERNET_BROWSER.title_id_on(region, new);
        assert_eq!(browser(1, false), Some(0x0004_0030_0000_9402));
        assert_eq!(browser(1, true), Some(0x0004_0030_2000_9402));
        // But not in China and Taiwan.
        assert_eq!([browser(4, true), browser(6, true)], [Some(0x0004_0030_0000_A602), Some(0x0004_0030_0000_B602)]);
        assert_eq!(AppletId::HOME_MENU.title_id_on(1, true), AppletId::HOME_MENU.title_id(1));
    }

    #[test]
    fn system_titles_are_those_of_the_region() {
        assert_eq!(convert(0x0004_0010_0002_0000, 5), 0x0004_0010_0002_7000);
        assert_eq!(convert(0x0004_0010_0002_0900, 2), 0x0004_0010_0002_2900);
        assert_eq!(convert(0x0004_0010_0002_BF00, 1), 0x0004_0010_0002_C000);
        assert_eq!(convert(0x0004_0010_0002_BF00, 6), 0x0004_0010_0002_BF00);
        // Only from the first region.
        assert_eq!(convert(0x0004_0010_0002_1000, 5), 0x0004_0010_0002_1000);
        assert_eq!(convert(0x0004_0010_0002_0000, 9), 0x0004_0010_0002_0000);
    }
}
