// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-device`: Vulkan instance, device, feature and format negotiation, allocator, image memory blocks.
//!
//! Sizes of the buffers and blocks that are made at the start, by the memory of the host.
//!
//! On a phone with 4 GB (Redmi Note 8, Adreno 610) the sizes for a PC come to about 700 MiB of pinned memory
//! and Android ends the app as the game starts. Devices with more than 6.5 GiB usable, which is every one
//! sold with 8 GB, have the full sizes.

const MIB: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// 3 or 4 GB: 3.4 to 4.0 GiB are left after what the modem and the secure world take.
    Low,
    /// 6 GB: 5.3 to 5.8 GiB.
    Mid,
    Standard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub tier: Tier,
    /// Ring of texture data. Never less than 64 MiB, one texture of 4096x4096 from a pack.
    pub upload: u64,
    pub download: u64,
    /// Vertices and indices.
    pub stream: u64,
    pub uniform: u64,
    /// One block of memory for images.
    pub image_block: u64,
    /// The most that the allocator takes from the driver at a time for all else. `None` is what it takes by itself.
    pub allocator_block: Option<u64>,
}
impl Budget {
    const LOW_MAX: u64 = 4608 * MIB;
    const MID_MAX: u64 = 6656 * MIB;

    const STANDARD: Self = Self {
        tier: Tier::Standard,
        upload: 512 * MIB,
        download: 16 * MIB,
        stream: 64 * MIB,
        uniform: 8 * MIB,
        image_block: 64 * MIB,
        allocator_block: None,
    };
    const MID: Self = Self {
        tier: Tier::Mid,
        upload: 128 * MIB,
        stream: 32 * MIB,
        image_block: 32 * MIB,
        allocator_block: Some(32 * MIB),
        ..Self::STANDARD
    };
    const LOW: Self = Self {
        tier: Tier::Low,
        upload: 64 * MIB,
        download: 8 * MIB,
        stream: 16 * MIB,
        uniform: 4 * MIB,
        image_block: 16 * MIB,
        allocator_block: Some(16 * MIB),
    };

    /// `installed` is the usable memory of the host in bytes, 0 if unknown.
    pub const fn new(installed: u64) -> Self {
        if installed == 0 || installed > Self::MID_MAX {
            Self::STANDARD
        } else if installed > Self::LOW_MAX {
            Self::MID
        } else {
            Self::LOW
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The sections of the C++ test "VulkanMemoryBudgetPolicy tiers and zero impact on >=8 GiB devices".
    #[test]
    fn unknown_and_8_gib_devices_are_unchanged() {
        for installed in [0, Budget::MID_MAX + 1, 7300 * MIB, 8192 * MIB, 12288 * MIB, 32768 * MIB] {
            let budget = Budget::new(installed);
            assert_eq!(budget.tier, Tier::Standard);
            let sizes = [budget.upload, budget.download, budget.stream, budget.uniform, budget.image_block];
            assert_eq!(sizes, [512, 16, 64, 8, 64].map(|size| size * MIB));
            assert_eq!(budget.allocator_block, None);
        }
    }
    #[test]
    fn six_gb_devices() {
        for installed in [Budget::LOW_MAX + 1, 5600 * MIB, Budget::MID_MAX] {
            let budget = Budget::new(installed);
            assert_eq!(budget.tier, Tier::Mid);
            let sizes = [budget.upload, budget.download, budget.stream, budget.uniform, budget.image_block];
            assert_eq!(sizes, [128, 16, 32, 8, 32].map(|size| size * MIB));
            assert_eq!(budget.allocator_block, Some(32 * MIB));
        }
    }
    #[test]
    fn three_and_four_gb_devices_save_half_a_gib() {
        for installed in [2800 * MIB, 3700 * MIB, 4096 * MIB, Budget::LOW_MAX] {
            let budget = Budget::new(installed);
            assert_eq!(budget.tier, Tier::Low);
            let sizes = [budget.upload, budget.download, budget.stream, budget.uniform, budget.image_block];
            assert_eq!(sizes, [64, 8, 16, 4, 16].map(|size| size * MIB));
            let upfront: u64 = sizes.iter().sum();
            assert_eq!(budget.allocator_block, Some(16 * MIB));
            assert!(upfront + 16 * MIB <= 160 * MIB);
            let standard = Budget::STANDARD;
            let all = standard.upload + standard.download + standard.stream + standard.uniform + standard.image_block;
            assert!(all - upfront >= 512 * MIB);
        }
    }
}
