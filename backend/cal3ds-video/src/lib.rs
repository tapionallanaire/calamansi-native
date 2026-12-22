// SPDX-License-Identifier: GPL-3.0-or-later
//! Everything of the GPU that does not depend on a graphics API: command queue and decoder thread,
//! surface cache, rules that leave work out, pacing, and window layouts.
//!
//! `runtime` and `renderer` are contracts of wave 0; the other modules belong to units.
#![allow(unused_variables, dead_code)] // Stubs. The integrator removes this with the last todo!.

pub mod cache;
pub mod codec;
pub mod custom_textures;
pub mod draw_record;
pub mod eye_rules;
pub mod frame_liveness;
pub mod frame_output;
pub mod gpu;
pub mod image_interface;
pub mod layout;
pub mod liveness;
pub mod policies;
pub mod renderer;
pub mod runtime;
pub mod surface;
pub mod work_rules;

pub use cache::RasterizerCache;
pub use gpu::Gpu;
pub use renderer::Renderer;
pub use runtime::Runtime;
