// SPDX-License-Identifier: GPL-3.0-or-later
//! Blending, alpha, stencil and depth tests, render target (`regs_framebuffer.h`).

use super::{FramebufferRegs, Rgba8, decode_address};
use cal3ds_api::PAddr;

enums! {
    FragmentOperationMode { DEFAULT = 0, GAS = 1, SHADOW = 3 }
    LogicOp {
        CLEAR = 0, AND = 1, AND_REVERSE = 2, COPY = 3, SET = 4, COPY_INVERTED = 5, NO_OP = 6, INVERT = 7,
        NAND = 8, OR = 9, NOR = 10, XOR = 11, EQUIV = 12, AND_INVERTED = 13, OR_REVERSE = 14, OR_INVERTED = 15,
    }
    BlendEquation { ADD = 0, SUBTRACT = 1, REVERSE_SUBTRACT = 2, MIN = 3, MAX = 4 }
    BlendFactor {
        ZERO = 0, ONE = 1, SOURCE_COLOR = 2, ONE_MINUS_SOURCE_COLOR = 3, DEST_COLOR = 4, ONE_MINUS_DEST_COLOR = 5,
        SOURCE_ALPHA = 6, ONE_MINUS_SOURCE_ALPHA = 7, DEST_ALPHA = 8, ONE_MINUS_DEST_ALPHA = 9,
        CONSTANT_COLOR = 10, ONE_MINUS_CONSTANT_COLOR = 11, CONSTANT_ALPHA = 12, ONE_MINUS_CONSTANT_ALPHA = 13,
        SOURCE_ALPHA_SATURATE = 14,
    }
    CompareFunc {
        NEVER = 0, ALWAYS = 1, EQUAL = 2, NOT_EQUAL = 3, LESS_THAN = 4, LESS_THAN_OR_EQUAL = 5, GREATER_THAN = 6,
        GREATER_THAN_OR_EQUAL = 7,
    }
    StencilAction {
        KEEP = 0, ZERO = 1, REPLACE = 2, INCREMENT = 3, DECREMENT = 4, INVERT = 5, INCREMENT_WRAP = 6,
        DECREMENT_WRAP = 7,
    }
    /// Format of the colour buffer. Components are in reverse byte order, most significant bits first.
    ///
    /// Not [`PixelFormat`](super::PixelFormat): the two swap RGB5A1 and RGB565.
    ColorFormat { RGBA8 = 0, RGB8 = 1, RGB5A1 = 2, RGB565 = 3, RGBA4 = 4 }
    DepthFormat { D16 = 0, D24 = 2, D24S8 = 3 }
}

impl ColorFormat {
    /// 0 and a log line for a format that is not known.
    pub fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::RGBA8 => 4,
            Self::RGB8 => 3,
            Self::RGB5A1 | Self::RGB565 | Self::RGBA4 => 2,
            _ => {
                log::error!("Unknown color format {}", self.0);
                0
            }
        }
    }
}
impl DepthFormat {
    /// Panics for a format that does not exist, as the C++ does.
    pub fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::D16 => 2,
            Self::D24 => 3,
            Self::D24S8 => 4,
            _ => panic!("Unknown depth format {}", self.0),
        }
    }
    /// Without the stencil bits. Panics for a format that does not exist, as the C++ does.
    pub fn depth_bits(self) -> u32 {
        match self {
            Self::D16 => 16,
            Self::D24 | Self::D24S8 => 24,
            _ => panic!("Unknown depth format {}", self.0),
        }
    }
}

blocks! {
    OutputMerger: 0x10;
    AlphaBlending: 1;
    AlphaTest: 1;
    StencilTest: 2;
    /// Where draws go: `FramebufferRegs::FramebufferConfig` of the C++.
    RenderTarget: 0x10;
    /// float1.5.10 both.
    FragmentShadow: 1;
}

fields! {
    impl OutputMerger {
        fragment_operation_mode, set_fragment_operation_mode: FragmentOperationMode = 0, 0, 2;
        /// If not set, the logic operation is used.
        alphablend_enable, set_alphablend_enable: bool = 0, 8, 1;
        logic_op, set_logic_op: LogicOp = 2, 0, 4;
        depth_color_mask, set_depth_color_mask: u32 = 7, 0, 32;
        depth_test_enable, set_depth_test_enable: bool = 7, 0, 1;
        depth_test_func, set_depth_test_func: CompareFunc = 7, 4, 3;
        red_enable, set_red_enable: bool = 7, 8, 1;
        green_enable, set_green_enable: bool = 7, 9, 1;
        blue_enable, set_blue_enable: bool = 7, 10, 1;
        alpha_enable, set_alpha_enable: bool = 7, 11, 1;
        depth_write_enable, set_depth_write_enable: bool = 7, 12, 1;
    }
    impl AlphaBlending {
        blend_equation_rgb, set_blend_equation_rgb: BlendEquation = 0, 0, 3;
        blend_equation_a, set_blend_equation_a: BlendEquation = 0, 8, 3;
        factor_source_rgb, set_factor_source_rgb: BlendFactor = 0, 16, 4;
        factor_dest_rgb, set_factor_dest_rgb: BlendFactor = 0, 20, 4;
        factor_source_a, set_factor_source_a: BlendFactor = 0, 24, 4;
        factor_dest_a, set_factor_dest_a: BlendFactor = 0, 28, 4;
    }
    impl AlphaTest {
        enable, set_enable: bool = 0, 0, 1;
        func, set_func: CompareFunc = 0, 4, 3;
        /// `ref` in the C++.
        reference, set_reference: u32 = 0, 8, 8;
    }
    impl StencilTest {
        raw_func, set_raw_func: u32 = 0, 0, 32;
        enable, set_enable: bool = 0, 0, 1;
        func, set_func: CompareFunc = 0, 4, 3;
        /// Bits of the stencil buffer that may be written.
        write_mask, set_write_mask: u32 = 0, 8, 8;
        reference_value, set_reference_value: u32 = 0, 16, 8;
        /// Applied to both inputs of the test.
        input_mask, set_input_mask: u32 = 0, 24, 8;
        raw_op, set_raw_op: u32 = 1, 0, 32;
        action_stencil_fail, set_action_stencil_fail: StencilAction = 1, 0, 3;
        action_depth_fail, set_action_depth_fail: StencilAction = 1, 4, 3;
        action_depth_pass, set_action_depth_pass: StencilAction = 1, 8, 3;
    }
    impl RenderTarget {
        /// 0 forbids writes.
        allow_color_write, set_allow_color_write: u32 = 3, 0, 4;
        /// 0 forbids writes.
        allow_depth_stencil_write, set_allow_depth_stencil_write: u32 = 5, 0, 2;
        depth_format, set_depth_format: DepthFormat = 6, 0, 2;
        color_format, set_color_format: ColorFormat = 7, 16, 3;
        depth_buffer_address, set_depth_buffer_address: u32 = 0xC, 0, 28;
        color_buffer_address, set_color_buffer_address: u32 = 0xD, 0, 28;
        width, set_width: u32 = 0xE, 0, 11;
        height_minus_1, set_height_minus_1: u32 = 0xE, 12, 10;
        flip, set_flip: bool = 0xE, 24, 1;
    }
    impl FragmentShadow {
        constant, set_constant: u32 = 0, 0, 16;
        linear, set_linear: u32 = 0, 16, 16;
    }
}
parts! {
    impl FramebufferRegs {
        output_merger, output_merger_mut: OutputMerger = 0x00;
        framebuffer, framebuffer_mut: RenderTarget = 0x10;
        shadow, shadow_mut: FragmentShadow = 0x30;
    }
    impl OutputMerger {
        alpha_blending, alpha_blending_mut: AlphaBlending = 1;
        blend_const, blend_const_mut: Rgba8 = 3;
        alpha_test, alpha_test_mut: AlphaTest = 4;
        stencil_test, stencil_test_mut: StencilTest = 5;
    }
}

impl FramebufferRegs {
    pub fn is_shadow_rendering(&self) -> bool {
        self.output_merger().fragment_operation_mode() == FragmentOperationMode::SHADOW
    }
    pub fn has_stencil(&self) -> bool {
        self.framebuffer().depth_format() == DepthFormat::D24S8
    }
}
impl RenderTarget {
    pub fn color_buffer_physical_address(&self) -> PAddr {
        decode_address(self.color_buffer_address())
    }
    pub fn depth_buffer_physical_address(&self) -> PAddr {
        decode_address(self.depth_buffer_address())
    }
    /// The register holds the width as it is, but the height minus one.
    pub fn height(&self) -> u32 {
        self.height_minus_1() + 1
    }
    /// The bit means "not flipped".
    pub fn is_flipped(&self) -> bool {
        !self.flip()
    }
}
