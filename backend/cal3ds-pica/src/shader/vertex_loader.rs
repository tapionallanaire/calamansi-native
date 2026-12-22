// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-shader-exec`: vertex attributes from guest memory (`pica/vertex_loader.cpp`).

use super::AttributeBuffer;
use crate::F24;
use crate::regs::{PipelineRegs, VertexAttributeFormat, VertexAttributes};
use bytemuck::Zeroable;
use cal3ds_api::PAddr;
use cal3ds_mem::GuestMemory;

#[derive(Clone, Copy)]
enum Source {
    /// No array has it and it has no default. The console would keep the value of the vertex before; that is not
    /// modelled, and it reads as zero.
    Missing,
    Default,
    Array {
        /// From the base address.
        offset: u32,
        /// Bytes from one vertex to the next.
        stride: u32,
        format: VertexAttributeFormat,
        elements: usize,
    },
}

/// Reads vertex attributes from guest memory by the layout in the registers.
pub struct VertexLoader {
    sources: [Source; 16],
    count: usize,
}
impl VertexLoader {
    pub fn new(regs: &PipelineRegs) -> Self {
        let config = regs.vertex_attributes();
        let mut sources = [Source::Missing; 16];
        // TODO: what happens if a loader overwrites the data of one before?
        for (number, loader) in config.attribute_loaders().iter().enumerate() {
            let mut offset = 0u32;
            for component in 0..loader.component_count() as usize {
                if component >= 12 {
                    log::error!("Vertex attribute loader {number} has no component {component}");
                    continue;
                }
                match loader.component(component) as usize {
                    attribute @ 0..VertexAttributes::COUNT => {
                        offset = offset.next_multiple_of(config.element_size(attribute));
                        sources[attribute] = Source::Array {
                            offset: loader.data_offset().wrapping_add(offset),
                            stride: loader.byte_count(),
                            format: config.format(attribute),
                            elements: config.num_elements(attribute) as usize,
                        };
                        offset += config.stride(attribute);
                    }
                    // 12 to 15 are gaps of 4, 8, 12 and 16 bytes.
                    gap => offset = offset.next_multiple_of(4) + (gap as u32 - 11) * 4,
                }
            }
        }
        let count = config.num_total_attributes() as usize;
        for (attribute, source) in sources.iter_mut().enumerate() {
            if config.is_default_attribute(attribute) {
                *source = Source::Default;
            } else if attribute < count && matches!(source, Source::Missing) {
                log::error!("Vertex attribute {attribute} has neither array nor default");
            }
        }
        Self { sources, count }
    }
    pub fn attributes(&self) -> usize {
        self.count
    }
    /// `defaults` fills attributes that have no array. What is behind [`Self::attributes`] is zero.
    ///
    /// GPU decoder thread. The caller notes the range that a draw reads (`GpuGuard::note_gpu_read`), so this does not.
    pub fn load(&self, memory: &GuestMemory, base: PAddr, index: u32, defaults: &AttributeBuffer) -> AttributeBuffer {
        let mut input = AttributeBuffer::zeroed();
        for (i, source) in self.sources[..self.count].iter().enumerate() {
            let (offset, stride, format, elements) = match *source {
                Source::Missing => continue,
                Source::Default => {
                    input[i] = defaults[i];
                    continue;
                }
                Source::Array { offset, stride, format, elements } => (offset, stride, format, elements),
            };
            // Memory that the game has not mapped (an array set up from stale state) reads as zero.
            let mut data = [0u8; 16];
            let len = elements * format.bytes() as usize;
            if let Some(slice) = memory.gpu_peek(base.offset(offset).offset(stride.wrapping_mul(index)), len as u32) {
                slice.copy_to(0, &mut data[..len]);
            }
            // Missing components are not taken from the defaults, even if the attribute has some.
            input[i] = std::array::from_fn(|component| {
                F24::new(match format {
                    _ if component >= elements => f32::from(u8::from(component == 3)),
                    VertexAttributeFormat::BYTE => (data[component] as i8).into(),
                    VertexAttributeFormat::UBYTE => data[component].into(),
                    VertexAttributeFormat::SHORT => i16::from_le_bytes(data.as_chunks().0[component]).into(),
                    _ => f32::from_le_bytes(data.as_chunks().0[component]),
                })
            });
        }
        input
    }
}
