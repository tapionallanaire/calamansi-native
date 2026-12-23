// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-software-renderer`: the render target, blending and stencil actions (`sw_framebuffer.cpp`).

use super::blitter::tiled;
use super::{Window, error_once, pixel_size};
use crate::F16;
use crate::regs::{
    BlendEquation, ColorFormat, DepthFormat, FragmentShadow, FramebufferRegs, LogicOp, PixelFormat, StencilAction,
};
use crate::texture::{Source, load_pixel};
use cal3ds_api::PAddr;
use cal3ds_common::math::color;
use cal3ds_mem::GuestMemory;

pub(super) struct Framebuffer<'a> {
    color: Window<'a>,
    depth: Window<'a>,
    pub width: u32,
    height_minus_1: u32,
    color_format: PixelFormat,
    color_bytes: u32,
    pub depth_format: DepthFormat,
    /// 0 for a format that does not exist. Depth is neither tested nor written then.
    depth_bytes: u32,
    /// Address and bytes per pixel of both.
    buffers: [(PAddr, u32); 2],
    shadow: &'a FragmentShadow,
}

impl<'a> Framebuffer<'a> {
    pub fn new(memory: &'a GuestMemory, regs: &'a FramebufferRegs) -> Self {
        let target = regs.framebuffer();
        // The two number their formats differently.
        let color_format = match target.color_format() {
            ColorFormat::RGB5A1 => PixelFormat::RGB5A1,
            ColorFormat::RGB565 => PixelFormat::RGB565,
            other => PixelFormat(other.0),
        };
        let color_bytes = pixel_size(color_format).unwrap_or_else(|| {
            error_once!("Unknown framebuffer color format {:#x}", color_format.0);
            0
        });
        let depth_format = target.depth_format();
        let depth_bytes = if matches!(depth_format, DepthFormat::D16 | DepthFormat::D24 | DepthFormat::D24S8) {
            depth_format.bytes_per_pixel()
        } else {
            error_once!("Unimplemented depth format {}", depth_format.0);
            0
        };
        let written_color_bytes = if regs.is_shadow_rendering() { 4 } else { color_bytes };
        let framebuffer = Self {
            color: Window::new(memory, target.color_buffer_physical_address()),
            depth: Window::new(memory, target.depth_buffer_physical_address()),
            width: target.width(),
            height_minus_1: target.height_minus_1(),
            color_format,
            color_bytes,
            depth_format,
            depth_bytes,
            buffers: [
                (target.color_buffer_physical_address(), written_color_bytes),
                (target.depth_buffer_physical_address(), depth_bytes),
            ],
            shadow: regs.shadow(),
        };
        // Pixels are written past the functions of the memory, so tell the log of Run-Ahead here.
        let log = |window: &Window<'_>, addr: PAddr, bytes: u32| {
            let size = target.width() as usize * target.height().next_multiple_of(8) as usize * bytes as usize;
            let size = size.min(window.len());
            if size != 0 {
                memory.log_write(addr, size as u32);
            }
        };
        log(&framebuffer.color, target.color_buffer_physical_address(), written_color_bytes);
        log(&framebuffer.depth, target.depth_buffer_physical_address(), depth_bytes);
        framebuffer
    }

    /// Whether the colours or the depth lie in this memory.
    pub fn overlaps(&self, addr: PAddr, len: u32) -> bool {
        let pixels = self.width * (self.height_minus_1 + 1).next_multiple_of(8);
        let meets = |(start, bytes): (PAddr, u32)| addr.0 < start.0 + pixels * bytes && start.0 < addr.0 + len;
        self.buffers.into_iter().any(meets)
    }

    /// Similarly to textures, the render framebuffer is laid out from bottom to top, too.
    fn offset(&self, x: u32, y: u32, bytes: u32) -> usize {
        tiled(x, self.height_minus_1.wrapping_sub(y), self.width, bytes)
    }

    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        load_pixel(&self.color, self.offset(x, y, self.color_bytes), self.color_format)
    }
    pub fn set_pixel(&self, x: u32, y: u32, rgba: [u8; 4]) {
        self.color.store_pixel(self.offset(x, y, self.color_bytes), self.color_format, rgba);
    }

    pub fn depth_bits(&self) -> Option<u32> {
        (self.depth_bytes != 0).then(|| self.depth_format.depth_bits())
    }
    pub fn depth(&self, x: u32, y: u32) -> u32 {
        let at = self.offset(x, y, self.depth_bytes);
        if self.depth_format == DepthFormat::D16 {
            color::decode_d16(self.depth.bytes(at))
        } else {
            color::decode_d24(self.depth.bytes(at))
        }
    }
    /// Leaves the stencil as it is.
    pub fn set_depth(&self, x: u32, y: u32, depth: u32) {
        let at = self.offset(x, y, self.depth_bytes);
        if self.depth_format == DepthFormat::D16 {
            self.depth.write(at, &color::encode_d16(depth));
        } else {
            self.depth.write(at, &color::encode_d24(depth));
        }
    }
    /// Only for `D24S8`, as [`Self::set_stencil`].
    pub fn stencil(&self, x: u32, y: u32) -> u8 {
        let [stencil] = self.depth.bytes(self.offset(x, y, 4) + 3);
        stencil
    }
    pub fn set_stencil(&self, x: u32, y: u32, stencil: u8) {
        self.depth.write(self.offset(x, y, 4) + 3, &[stencil]);
    }

    /// The colour buffer of a shadow map is similar to D24S8, but the depth is in big-endian.
    pub fn draw_shadow_pixel(&self, x: u32, y: u32, depth: u32, stencil: u8) {
        let at = self.offset(x, y, 4);
        let [high, mid, low, old_stencil] = self.color.bytes(at);
        let old_depth = u32::from_be_bytes([0, high, mid, low]);
        if depth >= old_depth {
            return;
        }
        if stencil == 0 {
            self.color.write(at, &depth.to_be_bytes()[1..]);
            return;
        }
        let constant = F16::from_raw(self.shadow.constant());
        let linear = F16::from_raw(self.shadow.linear());
        let distance = F16::new(depth as f32 / old_depth as f32);
        let softened = F16::new(f32::from(stencil)) / (constant + linear * distance);
        let stencil = softened.get().clamp(0.0, 255.0) as u8;
        if stencil < old_stencil {
            self.color.write(at + 3, &[stencil]);
        }
    }
}

pub(super) fn stencil_action(action: StencilAction, old: u8, reference: u8) -> u8 {
    match action {
        StencilAction::KEEP => old,
        StencilAction::REPLACE => reference,
        StencilAction::INCREMENT => old.saturating_add(1),
        StencilAction::DECREMENT => old.saturating_sub(1),
        StencilAction::INVERT => !old,
        StencilAction::INCREMENT_WRAP => old.wrapping_add(1),
        StencilAction::DECREMENT_WRAP => old.wrapping_sub(1),
        // `ZERO`. The field has no other values.
        _ => 0,
    }
}

/// For one channel. Minimum and maximum take the factors into account too.
pub(super) fn blend(equation: BlendEquation, src: u8, src_factor: u8, dst: u8, dst_factor: u8) -> u8 {
    let src = i32::from(src) * i32::from(src_factor);
    let dst = i32::from(dst) * i32::from(dst_factor);
    let result = match equation {
        BlendEquation::ADD => src + dst,
        BlendEquation::SUBTRACT => src - dst,
        BlendEquation::REVERSE_SUBTRACT => dst - src,
        BlendEquation::MIN => src.min(dst),
        BlendEquation::MAX => src.max(dst),
        _ => {
            error_once!("Unknown blend equation {:#x}", equation.0);
            0
        }
    };
    (result / 255).clamp(0, 255) as u8
}

pub(super) fn logic_op(op: LogicOp, src: u8, dst: u8) -> u8 {
    match op {
        LogicOp::CLEAR => 0,
        LogicOp::AND => src & dst,
        LogicOp::AND_REVERSE => src & !dst,
        LogicOp::COPY => src,
        LogicOp::SET => 255,
        LogicOp::COPY_INVERTED => !src,
        LogicOp::NO_OP => dst,
        LogicOp::INVERT => !dst,
        LogicOp::NAND => !(src & dst),
        LogicOp::OR => src | dst,
        LogicOp::NOR => !(src | dst),
        LogicOp::XOR => src ^ dst,
        LogicOp::EQUIV => !(src ^ dst),
        LogicOp::AND_INVERTED => !src & dst,
        LogicOp::OR_REVERSE => src | !dst,
        // `OR_INVERTED`. The field has no other values.
        _ => !src | dst,
    }
}
