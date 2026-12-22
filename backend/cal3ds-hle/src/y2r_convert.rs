// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-cheats-movie-y2r`: Gateway cheats, CTM movies and the Y2R converter.
//!
//! The conversion behind `y2r`: YUV pictures to RGB, line by line, with rotation and tiling.

use cal3ds_mem::memory::{AddressSpace, GuestMemory};

use crate::y2r::ConversionConfig;

pub fn convert(memory: &GuestMemory, space: &AddressSpace, config: ConversionConfig) {
    todo!("core-root-cheats-movie-y2r")
}
