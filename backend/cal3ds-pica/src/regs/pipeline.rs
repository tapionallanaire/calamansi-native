// SPDX-License-Identifier: GPL-3.0-or-later
//! Vertex arrays, draw triggers, command buffers, geometry pipeline (`regs_pipeline.h`).

use super::{PipelineRegs, decode_address, set_bits};
use cal3ds_api::PAddr;

enums! {
    VertexAttributeFormat { BYTE = 0, UBYTE = 1, SHORT = 2, FLOAT = 3 }
    IndexFormat { BYTE = 0, SHORT = 1 }
    UseGs { NO = 0, YES = 2 }
    GpuMode { DRAWING = 0, CONFIGURING = 1 }
    GsMode { POINT = 0, VARIABLE_PRIMITIVE = 1, FIXED_PRIMITIVE = 2 }
    TriangleTopology {
        LIST = 0, STRIP = 1, FAN = 2,
        /// A geometry shader sets the triangles up.
        SHADER = 3,
    }
}
impl VertexAttributeFormat {
    /// Bytes of one element.
    pub fn bytes(self) -> u32 {
        match self {
            Self::FLOAT => 4,
            Self::SHORT => 2,
            Self::BYTE | Self::UBYTE => 1,
            _ => unreachable!("a two-bit field"),
        }
    }
}

blocks! {
    VertexAttributes: 0x27;
    /// Reads one stream of vertex data into some of the attributes.
    AttributeLoader: 3;
    IndexArray: 1;
    /// Sets the values of attributes that have no array.
    DefaultAttributesSetup: 4;
    /// Two channels for the next command buffer, which a write to their trigger runs. Games use them to run more
    /// lists without the CPU, or as subroutines.
    CommandBuffer: 6;
    GsConfig: 1;
}

fields! {
    impl PipelineRegs {
        num_vertices, set_num_vertices: u32 = 0x28, 0, 32;
        use_gs, set_use_gs: UseGs = 0x29, 0, 2;
        variable_primitive, set_variable_primitive: bool = 0x29, 31, 1;
        /// First vertex to draw.
        vertex_offset, set_vertex_offset: u32 = 0x2A, 0, 32;
        trigger_draw, set_trigger_draw: u32 = 0x2E, 0, 32;
        trigger_draw_indexed, set_trigger_draw_indexed: u32 = 0x2F, 0, 32;
        /// Number of inputs of the vertex shader minus one.
        max_input_attrib_index, set_max_input_attrib_index: u32 = 0x42, 0, 4;
        /// Shader unit 3 can run vertex or geometry shaders. If this is not set, it shares configuration with the
        /// others: program code and swizzle patterns written through `vs` go to it as well. Whether uniforms do is not
        /// known for sure.
        gs_unit_exclusive_configuration, set_gs_unit_exclusive_configuration: bool = 0x44, 0, 1;
        gpu_mode, set_gpu_mode: GpuMode = 0x45, 0, 32;
        vs_outmap_total_minus_1_a, set_vs_outmap_total_minus_1_a: u32 = 0x4A, 0, 4;
        vs_outmap_total_minus_1_b, set_vs_outmap_total_minus_1_b: u32 = 0x51, 0, 4;
        variable_vertex_main_num_minus_1, set_variable_vertex_main_num_minus_1: u32 = 0x54, 0, 32;
        triangle_topology, set_triangle_topology: TriangleTopology = 0x5E, 8, 2;
        restart_primitive, set_restart_primitive: u32 = 0x5F, 0, 32;
    }
    impl VertexAttributes {
        base_address, set_base_address: u32 = 0, 1, 28;
        /// Bit per attribute that has no array but a default value.
        attribute_mask, set_attribute_mask: u32 = 2, 16, 12;
        /// Number of attributes minus one.
        max_attribute_index, set_max_attribute_index: u32 = 2, 28, 4;
    }
    impl AttributeLoader {
        /// From the base address.
        data_offset, set_data_offset: u32 = 0, 0, 28;
        /// Bytes of one vertex.
        byte_count, set_byte_count: u32 = 2, 16, 8;
        component_count, set_component_count: u32 = 2, 28, 4;
    }
    impl IndexArray {
        /// From the base address of the attributes.
        offset, set_offset: u32 = 0, 0, 28;
        format, set_format: IndexFormat = 0, 31, 1;
    }
    impl DefaultAttributesSetup {
        /// Attribute that the next value is for.
        index, set_index: u32 = 0, 0, 32;
    }
    impl GsConfig {
        mode, set_mode: GsMode = 0, 0, 8;
        fixed_vertex_num_minus_1, set_fixed_vertex_num_minus_1: u32 = 0, 8, 4;
        stride_minus_1, set_stride_minus_1: u32 = 0, 12, 4;
        start_index, set_start_index: u32 = 0, 16, 8;
    }
}
parts! {
    impl PipelineRegs {
        vertex_attributes, vertex_attributes_mut: VertexAttributes = 0x00;
        index_array, index_array_mut: IndexArray = 0x27;
        vs_default_attributes_setup, vs_default_attributes_setup_mut: DefaultAttributesSetup = 0x32;
        command_buffer, command_buffer_mut: CommandBuffer = 0x38;
        gs_config, gs_config_mut: GsConfig = 0x52;
    }
    impl VertexAttributes {
        attribute_loaders, attribute_loaders_mut: [AttributeLoader; 12] = 3;
    }
    impl DefaultAttributesSetup {
        set_value, set_value_mut: [u32; 3] = 1;
    }
    impl CommandBuffer {
        /// A write runs the channel's command buffer.
        trigger, trigger_mut: [u32; 2] = 4;
    }
}

impl VertexAttributes {
    pub const COUNT: usize = 12;

    pub fn physical_base_address(&self) -> PAddr {
        PAddr(self.base_address() * 16)
    }
    /// Four bits per attribute: format, then the number of elements minus one.
    fn descriptor(&self, attribute: usize) -> u32 {
        assert!(attribute < Self::COUNT);
        self.0[1 + attribute / 8] >> (attribute % 8 * 4) & 0xF
    }
    pub fn format(&self, attribute: usize) -> VertexAttributeFormat {
        VertexAttributeFormat(self.descriptor(attribute) & 3)
    }
    pub fn num_elements(&self, attribute: usize) -> u32 {
        (self.descriptor(attribute) >> 2) + 1
    }
    pub fn set_format(&mut self, attribute: usize, format: VertexAttributeFormat, elements: u32) {
        assert!(attribute < Self::COUNT);
        let descriptor = format.0 & 3 | elements.wrapping_sub(1) << 2;
        set_bits(&mut self.0[1 + attribute / 8], (attribute % 8 * 4) as u32, 4, descriptor);
    }
    pub fn element_size(&self, attribute: usize) -> u32 {
        self.format(attribute).bytes()
    }
    /// Bytes of the whole attribute.
    pub fn stride(&self, attribute: usize) -> u32 {
        self.num_elements(attribute) * self.element_size(attribute)
    }
    pub fn is_default_attribute(&self, attribute: usize) -> bool {
        attribute >= Self::COUNT || self.attribute_mask() >> attribute & 1 != 0
    }
    pub fn num_total_attributes(&self) -> u32 {
        self.max_attribute_index() + 1
    }
}
impl AttributeLoader {
    /// Attribute that component `n` goes to. 12 and up are gaps of 4 to 16 bytes.
    pub fn component(&self, n: usize) -> u32 {
        assert!(n < 12);
        self.0[1 + n / 8] >> (n % 8 * 4) & 0xF
    }
    pub fn set_component(&mut self, n: usize, attribute: u32) {
        assert!(n < 12);
        set_bits(&mut self.0[1 + n / 8], (n % 8 * 4) as u32, 4, attribute);
    }
}
impl CommandBuffer {
    /// Bytes. 3dbrew gives the register 21 bits; the C++ and this read 20.
    pub fn size(&self, channel: usize) -> u32 {
        assert!(channel < 2);
        (self.0[channel] & 0xF_FFFF) * 8
    }
    pub fn set_size(&mut self, channel: usize, bytes: u32) {
        assert!(channel < 2);
        set_bits(&mut self.0[channel], 0, 20, bytes / 8);
    }
    pub fn physical_address(&self, channel: usize) -> PAddr {
        assert!(channel < 2);
        decode_address(self.0[2 + channel] & 0xFFF_FFFF)
    }
    pub fn set_physical_address(&mut self, channel: usize, address: PAddr) {
        assert!(channel < 2);
        set_bits(&mut self.0[2 + channel], 0, 28, address.0 / 8);
    }
}
