// SPDX-License-Identifier: GPL-3.0-or-later
//! Registers that only the CPU writes: memory fill, screens, display transfer, and the colour fill of the LCD
//! controller (`regs_external.h`, `regs_lcd.h`).

use super::decode_address;
use super::{DisplayTransferConfig, FramebufferConfig, LcdRegs, MemoryFillConfig};
use cal3ds_api::PAddr;

enums! {
    /// Format of a screen or transfer. Components are in reverse byte order, most significant bits first.
    ///
    /// Not [`ColorFormat`](super::ColorFormat): the two swap RGB5A1 and RGB565.
    PixelFormat { RGBA8 = 0, RGB8 = 1, RGB565 = 2, RGB5A1 = 3, RGBA4 = 4 }
    /// How a display transfer shrinks the picture, with a box filter.
    ScalingMode {
        NO_SCALE = 0,
        /// Half the width.
        SCALE_X = 1,
        /// Half the width and height.
        SCALE_XY = 2,
    }
}
impl PixelFormat {
    /// Panics for a format that does not exist, as the C++ does.
    pub fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::RGBA8 => 4,
            Self::RGB8 => 3,
            Self::RGB565 | Self::RGB5A1 | Self::RGBA4 => 2,
            _ => unreachable!("Unknown pixel format {}", self.0),
        }
    }
}

blocks! {
    /// Sizes and gaps are in units of 16 bytes.
    TextureCopyConfig: 3;
    /// Fills a screen with one colour.
    ColorFill: 1;
}

fields! {
    impl MemoryFillConfig {
        address_start, set_address_start: u32 = 0, 0, 32;
        address_end, set_address_end: u32 = 1, 0, 32;
        value_32bit, set_value_32bit: u32 = 2, 0, 32;
        value_16bit, set_value_16bit: u32 = 2, 0, 16;
        value_24bit_r, set_value_24bit_r: u32 = 2, 0, 8;
        value_24bit_g, set_value_24bit_g: u32 = 2, 8, 8;
        value_24bit_b, set_value_24bit_b: u32 = 2, 16, 8;
        control, set_control: u32 = 3, 0, 32;
        /// Starts the fill, and is 0 again when it is done.
        trigger, set_trigger: bool = 3, 0, 1;
        finished, set_finished: bool = 3, 1, 1;
        /// If neither this nor `fill_32bit` is set, the value has 16 bits.
        fill_24bit, set_fill_24bit: bool = 3, 8, 1;
        fill_32bit, set_fill_32bit: bool = 3, 9, 1;
    }
    impl FramebufferConfig {
        size, set_size: u32 = 0x17, 0, 32;
        width, set_width: u32 = 0x17, 0, 16;
        height, set_height: u32 = 0x17, 16, 16;
        // Unlike the other blocks, addresses are in bytes here.
        address_left1, set_address_left1: PAddr = 0x1A, 0, 32;
        address_left2, set_address_left2: PAddr = 0x1B, 0, 32;
        format, set_format: u32 = 0x1C, 0, 32;
        color_format, set_color_format: PixelFormat = 0x1C, 0, 3;
        active_fb, set_active_fb: u32 = 0x1E, 0, 32;
        /// Chooses the addresses that end with 2.
        second_fb_active, set_second_fb_active: bool = 0x1E, 0, 1;
        /// Bytes from one row of pixels to the next.
        stride, set_stride: u32 = 0x24, 0, 32;
        address_right1, set_address_right1: PAddr = 0x25, 0, 32;
        address_right2, set_address_right2: PAddr = 0x26, 0, 32;
    }
    impl DisplayTransferConfig {
        input_address, set_input_address: u32 = 0, 0, 32;
        output_address, set_output_address: u32 = 1, 0, 32;
        output_size, set_output_size: u32 = 2, 0, 32;
        output_width, set_output_width: u32 = 2, 0, 16;
        output_height, set_output_height: u32 = 2, 16, 16;
        input_size, set_input_size: u32 = 3, 0, 32;
        input_width, set_input_width: u32 = 3, 0, 16;
        input_height, set_input_height: u32 = 3, 16, 16;
        flags, set_flags: u32 = 4, 0, 32;
        flip_vertically, set_flip_vertically: bool = 4, 0, 1;
        /// Converts from linear to tiled.
        input_linear, set_input_linear: bool = 4, 1, 1;
        crop_input_lines, set_crop_input_lines: bool = 4, 2, 1;
        /// Copies the bytes as they are, with the sizes in `texture_copy`.
        is_texture_copy, set_is_texture_copy: bool = 4, 3, 1;
        dont_swizzle, set_dont_swizzle: bool = 4, 5, 1;
        input_format, set_input_format: PixelFormat = 4, 8, 3;
        output_format, set_output_format: PixelFormat = 4, 12, 3;
        /// Tiles of 32x32 instead of 8x8. Not implemented, as in the C++.
        block_32, set_block_32: bool = 4, 16, 1;
        scaling, set_scaling: ScalingMode = 4, 24, 2;
        /// A write seems to start the transfer.
        trigger, set_trigger: bool = 6, 0, 1;
    }
    impl TextureCopyConfig {
        /// Bytes. The low 4 bits are ignored.
        size, set_size: u32 = 0, 0, 32;
        input_size, set_input_size: u32 = 1, 0, 32;
        input_width, set_input_width: u32 = 1, 0, 16;
        input_gap, set_input_gap: u32 = 1, 16, 16;
        output_size, set_output_size: u32 = 2, 0, 32;
        output_width, set_output_width: u32 = 2, 0, 16;
        output_gap, set_output_gap: u32 = 2, 16, 16;
    }
    impl LcdRegs {
        backlight_top, set_backlight_top: u32 = 0x90, 0, 32;
        backlight_bottom, set_backlight_bottom: u32 = 0x290, 0, 32;
    }
    impl ColorFill {
        raw, set_raw: u32 = 0, 0, 32;
        color_r, set_color_r: u32 = 0, 0, 8;
        color_g, set_color_g: u32 = 0, 8, 8;
        color_b, set_color_b: u32 = 0, 16, 8;
        is_enabled, set_is_enabled: bool = 0, 24, 1;
    }
}
parts! {
    impl DisplayTransferConfig {
        texture_copy, texture_copy_mut: TextureCopyConfig = 8;
    }
    impl LcdRegs {
        color_fill_top, color_fill_top_mut: ColorFill = 0x81;
        color_fill_bottom, color_fill_bottom_mut: ColorFill = 0x281;
    }
}

/// Everything outside the FCRAM of the first 3DS counts as VRAM, also the extra FCRAM of the New 3DS, as in the C++.
fn is_vram(address: PAddr) -> bool {
    !(0x2000_0000..0x2800_0000).contains(&address.0)
}

impl MemoryFillConfig {
    pub fn start_address(&self) -> PAddr {
        decode_address(self.address_start())
    }
    pub fn end_address(&self) -> PAddr {
        decode_address(self.address_end())
    }
    pub fn is_vram(&self) -> bool {
        is_vram(self.start_address())
    }
    /// For logs.
    pub fn debug_name(&self) -> String {
        format!(
            "from 0X{:X} to 0X{:X} with {}-bit value 0X{:X}",
            self.start_address().0,
            self.end_address().0,
            match (self.fill_32bit(), self.fill_24bit()) {
                (true, _) => 32,
                (_, true) => 24,
                _ => 16,
            },
            self.value_32bit()
        )
    }
}
impl DisplayTransferConfig {
    pub fn physical_input_address(&self) -> PAddr {
        decode_address(self.input_address())
    }
    pub fn physical_output_address(&self) -> PAddr {
        decode_address(self.output_address())
    }
    pub fn is_input_vram(&self) -> bool {
        is_vram(self.physical_input_address())
    }
    pub fn is_output_vram(&self) -> bool {
        is_vram(self.physical_output_address())
    }
    /// For logs.
    pub fn debug_name(&self) -> String {
        format!(
            "from {:#x} to {:#x} with {} scaling and stride {}, width {}",
            self.physical_input_address().0,
            self.physical_output_address().0,
            match self.scaling() {
                ScalingMode::NO_SCALE => "no",
                ScalingMode::SCALE_X => "X",
                _ => "XY",
            },
            self.input_width(),
            self.output_width()
        )
    }
}
impl ColorFill {
    pub fn to_rgb(&self) -> [u8; 3] {
        [self.color_r(), self.color_g(), self.color_b()].map(|value| value as u8)
    }
}
