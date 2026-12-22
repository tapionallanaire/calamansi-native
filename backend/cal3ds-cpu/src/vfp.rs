// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-vfp-softfloat`: VFPv2 semantics: exact rounding, flush-to-zero, default NaN, exception flags, short vectors.
//!
//! VFPv2 in software, bit-exact with the MPCore: default NaN, flush to zero, cumulative flags and the
//! short-vector modes. Host floats are used only where the result is proven to be the same.

use cal3ds_api::CpuState;

/// A CP10/CP11 data-processing instruction. `false` if it is undefined.
pub fn data_processing(state: &mut CpuState, instruction: u32) -> bool {
    todo!("arm-vfp-softfloat")
}

/// Result and the FPSCR exception flags it raises.
pub type FpResult<T> = (T, u32);
pub fn add32(a: u32, b: u32, fpscr: u32) -> FpResult<u32> {
    todo!("arm-vfp-softfloat")
}
pub fn mul32(a: u32, b: u32, fpscr: u32) -> FpResult<u32> {
    todo!("arm-vfp-softfloat")
}
pub fn div32(a: u32, b: u32, fpscr: u32) -> FpResult<u32> {
    todo!("arm-vfp-softfloat")
}
pub fn sqrt32(a: u32, fpscr: u32) -> FpResult<u32> {
    todo!("arm-vfp-softfloat")
}
pub fn add64(a: u64, b: u64, fpscr: u32) -> FpResult<u64> {
    todo!("arm-vfp-softfloat")
}
pub fn mul64(a: u64, b: u64, fpscr: u32) -> FpResult<u64> {
    todo!("arm-vfp-softfloat")
}
pub fn div64(a: u64, b: u64, fpscr: u32) -> FpResult<u64> {
    todo!("arm-vfp-softfloat")
}
pub fn sqrt64(a: u64, fpscr: u32) -> FpResult<u64> {
    todo!("arm-vfp-softfloat")
}
/// The new NZCV bits of FPSCR.
pub fn compare32(a: u32, b: u32, signal_nan: bool, fpscr: u32) -> FpResult<u32> {
    todo!("arm-vfp-softfloat")
}
pub fn compare64(a: u64, b: u64, signal_nan: bool, fpscr: u32) -> FpResult<u32> {
    todo!("arm-vfp-softfloat")
}
