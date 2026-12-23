// SPDX-License-Identifier: GPL-3.0-or-later
//! Guest CPU cores: a reference interpreter, a fast one, the arm64 JIT and native execution.
//!
//! All of them implement [`CpuCore`] and get the kernel through [`CpuEnv`], so none knows about
//! services. The JIT builds on every host, so that `cargo check` covers it; it runs on arm64 only.
#![cfg_attr(not(target_arch = "aarch64"), allow(unused_variables, dead_code))] // What only the handheld uses.

pub mod fast_decode;
pub mod fast_exec_arm;
pub mod fast_exec_thumb;
pub mod interface;
pub mod jit_asm;
pub mod jit_direct;
pub mod jit_glue;
pub mod jit_ir;
pub mod jit_ops;
pub mod jit_runtime;
pub mod jit_thumb;
pub mod nce_host;
pub mod ref_decode;
pub mod ref_exec;
pub mod vfp;

pub use interface::{CpuCore, CpuEnv, ExclusiveMonitor, RunContext};
