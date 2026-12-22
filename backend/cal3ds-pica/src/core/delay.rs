// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-core`: how long the console's GPU takes for a list.

use crate::regs::TriangleTopology;
use cal3ds_api::{State, StateError, StateReader, StateWriter};
use cal3ds_common::logging::Experiment;

/// The time of a 3D draw depends on many things: triangle count, size and format of the textures, complexity of the
/// shaders, caches and memory layout. There is too little known about them for a proper estimate. This goes by the
/// geometry and the number of commands and leaves out the rest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct DelayGenerator {
    triangles: u64,
    commands: u64,
}
/// Mario Kart 7 has some 20000 triangles in a frame and uses the standard features only, so that is taken as the average,
/// shaders included. The GPU is taken as twice as fast, so as not to hurt performance: the timing is there to fix bugs.
const NS_PER_TRIANGLE: f32 = 800.0 / 2.0;
/// Part of the triangles that is culled, and what one of those takes of the time, as it skips most of the work.
const CULLED: f32 = 0.35;
const CULLED_COST: f32 = 0.20;
/// Some 6 cycles at 268 MHz. A guess, not measured.
const NS_PER_COMMAND: f32 = 22.4;

impl DelayGenerator {
    #[inline]
    pub fn add_commands(&mut self, count: u32) {
        self.commands += u64::from(count);
    }
    pub fn add_vertices(&mut self, count: u32, topology: TriangleTopology) {
        self.triangles += u64::from(match topology {
            TriangleTopology::FAN | TriangleTopology::STRIP => count.checked_sub(2).filter(|&n| n != 0).unwrap_or(1),
            // Geometry shaders make more of them. That matters little here.
            _ => count / 3,
        });
    }
    /// In ns, and begins anew.
    pub fn take(&mut self) -> u64 {
        let Self { triangles, commands } = std::mem::take(self);
        let (triangles, commands) = (triangles as f32, commands as f32);
        let mut time = commands * NS_PER_COMMAND;
        time += (1.0 - CULLED) * triangles * NS_PER_TRIANGLE;
        time += CULLED * triangles * (NS_PER_TRIANGLE * CULLED_COST);
        if Experiment::FasterConsoleGpu.on() {
            time /= 4.0;
        }
        time as u64
    }
}
impl State for DelayGenerator {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&[self.triangles, self.commands]);
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let [triangles, commands] = r.pod()?;
        *self = Self { triangles, commands };
        Ok(())
    }
}
