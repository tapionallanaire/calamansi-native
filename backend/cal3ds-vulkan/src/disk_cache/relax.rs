// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-shader-disk-cache`: `Experiment::RelaxedShaderPrecision`.

/// Marks every floating point result of a module as needing only relaxed precision, a measurement aid: it shows what a
/// GPU makes of shaders that ask for less than full precision throughout, coordinates and depth included.
pub fn relax_precision(spirv: Vec<u32>) -> Vec<u32> {
    const HEADER_WORDS: usize = 5;
    const OP_TYPE_VOID: u32 = 19;
    const OP_TYPE_FLOAT: u32 = 22;
    const OP_TYPE_VECTOR: u32 = 23;
    const OP_FUNCTION: u32 = 54;
    const DECORATE_RELAXED: [u32; 2] = [3 << 16 | 71, 0];
    /// The first two operands are the type of the result and its id.
    fn has_typed_result(op: u32) -> bool {
        matches!(op,
            12 | 57 | 61 // instructions of GLSL, calls, loads
            | 79..=83 // shuffles and composites
            | 87..=95 // image samples and fetches
            | 111 | 112 // conversions to float
            | 127..=148 // arithmetic
            | 169 // select
            | 207 | 208 // derivatives
            | 245 // phi
        )
    }

    let mut float_types = Vec::new();
    let mut decorations = Vec::new();
    let mut first_type = None;
    let mut at = HEADER_WORDS;
    while at < spirv.len() {
        let (op, words) = (spirv[at] & 0xFFFF, (spirv[at] >> 16) as usize);
        let Some(instruction) = spirv.get(at..at + words).filter(|_| words != 0) else { return spirv };
        if (OP_TYPE_VOID..OP_FUNCTION).contains(&op) {
            first_type.get_or_insert(at);
        }
        match *instruction {
            [_, ty, ..] if op == OP_TYPE_FLOAT => float_types.push(ty),
            [_, ty, of, ..] if op == OP_TYPE_VECTOR && float_types.contains(&of) => float_types.push(ty),
            [_, ty, result, ..] if has_typed_result(op) && float_types.contains(&ty) => {
                decorations.extend([DECORATE_RELAXED[0], result, DECORATE_RELAXED[1]]);
            }
            _ => {}
        }
        at += words;
    }
    // Decorations come before the types.
    let mut relaxed = spirv;
    if let Some(first_type) = first_type {
        relaxed.splice(first_type..first_type, decorations);
    }
    relaxed
}
