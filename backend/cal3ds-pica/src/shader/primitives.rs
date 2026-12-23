// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-shader-exec`: from shader outputs to triangles (`pica/output_vertex.cpp`, `pica/primitive_assembly.cpp`).

use super::AttributeBuffer;
use crate::F24;
use crate::regs::{RasterizerRegs, Semantic, TriangleTopology};
use bytemuck::{Pod, Zeroable};
use cal3ds_api::{State, StateError, StateReader, StateWriter};

/// Vertex after the shader, by meaning. The buffer of a hardware renderer has [`crate::accelerated::HardwareVertex`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct OutputVertex {
    pub position: [F24; 4],
    pub quaternion: [F24; 4],
    pub colour: [F24; 4],
    pub tc0: [F24; 2],
    pub tc1: [F24; 2],
    pub tc0_w: F24,
    padding0: u32,
    pub view: [F24; 3],
    padding1: u32,
    pub tc2: [F24; 2],
}
const _: () = {
    use std::mem::offset_of;
    assert!(size_of::<OutputVertex>() == 24 * 4);
    assert!(offset_of!(OutputVertex, position) == Semantic::POSITION_X.0 as usize * 4);
    assert!(offset_of!(OutputVertex, quaternion) == Semantic::QUATERNION_X.0 as usize * 4);
    assert!(offset_of!(OutputVertex, colour) == Semantic::COLOR_R.0 as usize * 4);
    assert!(offset_of!(OutputVertex, tc0) == Semantic::TEXCOORD0_U.0 as usize * 4);
    assert!(offset_of!(OutputVertex, tc1) == Semantic::TEXCOORD1_U.0 as usize * 4);
    assert!(offset_of!(OutputVertex, tc0_w) == Semantic::TEXCOORD0_W.0 as usize * 4);
    assert!(offset_of!(OutputVertex, view) == Semantic::VIEW_X.0 as usize * 4);
    assert!(offset_of!(OutputVertex, tc2) == Semantic::TEXCOORD2_U.0 as usize * 4);
};
impl OutputVertex {
    /// `output` as [`super::ShaderUnit::output`] gives it.
    pub fn new(regs: &RasterizerRegs, output: &AttributeBuffer) -> Self {
        // A meaning that no output has is 1, as tests on hardware have shown. The upper slots take what means nothing.
        let mut slots = [F24::ONE; 32];
        let maps = &regs.vs_output_attributes()[..regs.vs_output_total() as usize];
        for (map, value) in maps.iter().zip(output) {
            for (semantic, component) in map.semantics().into_iter().zip(value) {
                slots[semantic.0 as usize] = *component;
            }
        }
        let mut vertex: Self = bytemuck::cast(*slots.first_chunk::<24>().unwrap());
        // The hardware makes colours positive and saturates them before it interpolates. What is not a number is 1.
        vertex.colour = vertex.colour.map(|c| {
            let c = c.get().abs();
            F24::new(if c < 1.0 { c } else { 1.0 })
        });
        vertex
    }
}

/// Makes triangles from a list, strip or fan.
#[derive(Default)]
pub struct PrimitiveAssembler {
    topology: TriangleTopology,
    buffer: [OutputVertex; 2],
    /// Where the next vertex goes. In a list 2 stands for the triangle's last.
    len: u32,
    strip_ready: bool,
    winding: bool,
}
impl PrimitiveAssembler {
    pub fn reconfigure(&mut self, topology: u32) {
        *self = Self { topology: TriangleTopology(topology), ..Self::default() };
    }
    /// Begins anew with the same topology.
    pub fn reset(&mut self) {
        self.reconfigure(self.topology.0);
    }
    pub fn topology(&self) -> TriangleTopology {
        self.topology
    }
    /// `out` gets three vertices for each triangle.
    pub fn submit(&mut self, vertex: &OutputVertex, out: &mut Vec<OutputVertex>) {
        let [first, second] = self.buffer;
        match self.topology {
            TriangleTopology::LIST | TriangleTopology::SHADER => {
                if let Some(free) = self.buffer.get_mut(self.len as usize) {
                    *free = *vertex;
                    self.len += 1;
                    return;
                }
                self.len = 0;
                if self.topology == TriangleTopology::SHADER && std::mem::take(&mut self.winding) {
                    out.extend([second, first, *vertex]);
                } else {
                    out.extend([first, second, *vertex]);
                }
            }
            TriangleTopology::STRIP | TriangleTopology::FAN => {
                if self.strip_ready {
                    out.extend([first, second, *vertex]);
                }
                self.buffer[self.len as usize] = *vertex;
                self.strip_ready |= self.len == 1;
                // A fan keeps its first vertex.
                self.len = if self.topology == TriangleTopology::STRIP { self.len ^ 1 } else { 1 };
            }
            TriangleTopology(other) => log::error!("Unknown triangle topology {other:#x}"),
        }
    }
    /// Turns the next triangle of [`TriangleTopology::SHADER`] round. A geometry shader asks for it.
    pub fn set_winding(&mut self) {
        self.winding = true;
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0 && !self.strip_ready
    }
}
impl State for PrimitiveAssembler {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&self.topology);
        w.pod(&self.len);
        w.pod(&self.buffer);
        w.flag(self.strip_ready);
        w.flag(self.winding);
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let loaded =
            Self { topology: r.pod()?, len: r.pod()?, buffer: r.pod()?, strip_ready: r.flag()?, winding: r.flag()? };
        let most = if matches!(loaded.topology, TriangleTopology::STRIP | TriangleTopology::FAN) { 1 } else { 2 };
        if loaded.len > most {
            return Err(StateError::Invalid("primitive assembler"));
        }
        *self = loaded;
        Ok(())
    }
}
