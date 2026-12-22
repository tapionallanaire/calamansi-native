// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-shader-jit-a64`: ARM64 shader JIT and background compile with interpreter fallback.
//!
//! PICA shaders as A64 code. `cal3ds-cpu` has an encoder too, but it sits beside this crate, not below;
//! the few instructions needed here are encoded locally.

use crate::shader::{Emitter, ShaderEngine, ShaderSetup, ShaderUnit};

pub struct JitEngine {
    _private: (),
}
impl JitEngine {
    /// `None` if the host is not arm64.
    pub fn new() -> Option<Self> {
        #[cfg(not(target_arch = "aarch64"))]
        return None;
        #[cfg(target_arch = "aarch64")]
        todo!("pica-shader-jit-a64")
    }
}
impl ShaderEngine for JitEngine {
    fn prepare(&mut self, setup: &mut ShaderSetup, entry: u32) {
        todo!("pica-shader-jit-a64")
    }
    fn run(&self, setup: &ShaderSetup, unit: &mut ShaderUnit, emitter: Option<&mut dyn Emitter>) {
        todo!("pica-shader-jit-a64")
    }
}
