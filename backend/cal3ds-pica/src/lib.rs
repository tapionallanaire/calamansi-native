// SPDX-License-Identifier: GPL-3.0-or-later
//! PICA200: registers, command lists, shaders, shader generators and the software renderer.
//!
//! `float`, `facts` and `rasterizer` are contracts of wave 0; the other modules belong to units.
#![cfg_attr(not(target_arch = "aarch64"), allow(unused_variables, dead_code))] // What only the handheld uses.

pub mod accelerated;
pub mod core;
pub mod debug;
pub mod draw_facts;
pub mod facts;
pub mod float;
pub mod frame_state;
pub mod fs_config;
pub mod fs_spirv;
pub mod glsl;
pub mod list_handover;
pub mod list_repeat;
pub mod policies;
pub mod program_analysis;
pub mod rasterizer;
pub mod regs;
pub mod shader;
pub mod shader_gen;
pub mod shader_jit;
pub mod software;
pub mod texture;
pub mod vs_spirv;
pub mod wide_screen;

pub use crate::core::{PicaCore, PicaState};
pub use facts::{DrawFacts, DrawJudge, Vote};
pub use float::{F16, F20, F24};
pub use rasterizer::{DrawHints, Rasterizer};
pub use shader::{AttributeBuffer, OutputVertex};
