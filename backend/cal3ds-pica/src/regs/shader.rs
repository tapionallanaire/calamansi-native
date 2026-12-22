// SPDX-License-Identifier: GPL-3.0-or-later
//! One shader unit: uniforms, input and output maps, upload ports (`regs_shader.h`).

use super::ShaderRegs;

enums! {
    ShaderMode { GS = 0x08, VS = 0xA0 }
    UniformFormat { FLOAT24 = 0, FLOAT32 = 1 }
}

blocks! {
    UniformSetup: 9;
    /// Port that writes words to a table: `offset` says where, and goes up with each word.
    UploadPort: 9;
}

fields! {
    impl ShaderRegs {
        /// Bit per uniform.
        bool_uniforms, set_bool_uniforms: u32 = 0x00, 0, 16;
        input_buffer_config, set_input_buffer_config: u32 = 0x09, 0, 32;
        /// Number of inputs minus one.
        max_input_attribute_index, set_max_input_attribute_index: u32 = 0x09, 0, 4;
        input_to_uniform, set_input_to_uniform: u32 = 0x09, 8, 8;
        shader_mode, set_shader_mode: ShaderMode = 0x09, 24, 8;
        /// Entry point, in words.
        main_offset, set_main_offset: u32 = 0x0A, 0, 16;
        input_attribute_to_register_map_low, set_input_attribute_to_register_map_low: u32 = 0x0B, 0, 32;
        input_attribute_to_register_map_high, set_input_attribute_to_register_map_high: u32 = 0x0C, 0, 32;
        /// Bit per output register.
        output_mask, set_output_mask: u32 = 0x0D, 0, 16;
    }
    impl UniformSetup {
        /// Uniform that the next words are for. ctrulib uses 8 bits, but that gives many invalid indices.
        index, set_index: u32 = 0, 0, 7;
        format, set_format: UniformFormat = 0, 31, 1;
    }
    impl UploadPort {
        offset, set_offset: u32 = 0, 0, 32;
    }
}
parts! {
    impl ShaderRegs {
        int_uniforms, int_uniforms_mut: [u32; 4] = 0x01;
        uniform_setup, uniform_setup_mut: UniformSetup = 0x10;
        program, program_mut: UploadPort = 0x1B;
        /// Patterns that instructions choose by number.
        swizzle_patterns, swizzle_patterns_mut: UploadPort = 0x25;
    }
    impl UniformSetup {
        set_value, set_value_mut: [u32; 8] = 1;
    }
    impl UploadPort {
        set_word, set_word_mut: [u32; 8] = 1;
    }
}

impl ShaderRegs {
    /// x, y, z, w.
    pub fn int_uniform(&self, index: usize) -> [u8; 4] {
        self.int_uniforms()[index].to_le_bytes()
    }
    /// Input register that an attribute goes to.
    pub fn register_for_attribute(&self, attribute: usize) -> usize {
        debug_assert!(attribute < 16);
        let map = (self.input_attribute_to_register_map_high() as u64) << 32
            | self.input_attribute_to_register_map_low() as u64;
        (map >> (attribute * 4) & 0xF) as usize
    }
}
impl UniformSetup {
    pub fn is_float32(&self) -> bool {
        self.format() == UniformFormat::FLOAT32
    }
}
