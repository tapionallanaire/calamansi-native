// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-direct-translator`: arm64 JIT: direct ARM to A64 region translator.
//!
//! Translates an ARM block straight to A64, with guest registers held in host registers over the block.

use crate::jit_asm::Location;
use crate::jit_runtime::{Block, TranslateContext};

/// `None` if the block has an instruction that only the IR path handles.
pub fn translate(cx: &TranslateContext<'_>, location: Location) -> Option<Block> {
    todo!("arm-jit-direct-translator")
}
