// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-thumb-frontend`: Thumb support and remaining ARM front-end semantics for the JIT.
//!
//! Thumb and the ARM instructions the direct translator leaves out, as IR.

use crate::jit_asm::Location;
use crate::jit_ir::IrBlock;
use crate::jit_runtime::TranslateContext;

pub fn translate(cx: &TranslateContext<'_>, location: Location) -> IrBlock {
    todo!("arm-jit-thumb-frontend")
}
