// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-remaining-ops`: JIT coverage for what the direct translator hands over: exclusives, coprocessor, media, saturation, slow memory paths.
//!
//! A64 for each IR operation.

use crate::jit_ir::IrBlock;
use crate::jit_runtime::{Block, TranslateContext};

pub fn emit(cx: &TranslateContext<'_>, block: &IrBlock) -> Block {
    todo!("arm-jit-remaining-ops")
}
