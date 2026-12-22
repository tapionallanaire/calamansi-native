// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-fs-spirv`: Fragment config and SPIR-V fragment shader generator.

use crate::fs_config::FsConfig;
use crate::shader_gen::Profile;

/// `half_combiners`: TEV arithmetic in 16-bit floats. `light_blocks`: branch around lights that do
/// nothing.
pub fn fragment(config: &FsConfig, profile: &Profile, half_combiners: bool, light_blocks: bool) -> Vec<u32> {
    todo!("pica-fs-spirv")
}
