// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-rasterizer-base`: Rasterizer trait, shared draw-state uniforms, PICA float types, Morton helpers and the frame text dump.
//!
//! Text dump of a frame's draws, to compare two runs (`frame_state_dump`).

use crate::core::PicaState;
use std::path::Path;

pub struct FrameStateDump {
    _private: (),
}
impl FrameStateDump {
    pub fn start(file: &Path, frames: u32) -> std::io::Result<Self> {
        todo!("video-root-rasterizer-base")
    }
    pub fn draw(&mut self, pica: &PicaState, indexed: bool) {
        todo!("video-root-rasterizer-base")
    }
    pub fn frame(&mut self) {
        todo!("video-root-rasterizer-base")
    }
}
