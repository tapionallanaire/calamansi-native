// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-software-renderer`: fills and transfers in memory (`sw_blitter.cpp`).

use super::{Window, pixel_size};
use crate::accelerated::morton_offset;
use crate::rasterizer::Rasterizer;
use crate::regs::{DisplayTransferConfig, MemoryFillConfig, ScalingMode};
use crate::texture::{Source, load_pixel};
use cal3ds_api::PAddr;
use cal3ds_common::logging::Experiment;
use cal3ds_mem::{GpuUse, GuestMemory, GuestSlice};
use std::sync::Arc;

/// Fills and transfers. Flushes and invalidates what the rasterizer holds.
///
/// The caller notes the output with [`GuestMemory::note_gpu_written`], as for a transfer that the rasterizer does.
pub struct Blitter {
    memory: Arc<GuestMemory>,
}

/// Offset of a pixel in a picture of rows.
fn linear(x: u32, y: u32, width: u32, bytes: u32) -> usize {
    y.wrapping_mul(width).wrapping_add(x).wrapping_mul(bytes) as usize
}
/// Offset of a pixel in a picture of tiles.
pub(super) fn tiled(x: u32, y: u32, width: u32, bytes: u32) -> usize {
    (y & !7).wrapping_mul(width).wrapping_mul(bytes).wrapping_add(morton_offset(x, y, bytes)) as usize
}

/// What a transfer reads.
struct Input<'a> {
    given: Option<GuestSlice<'a>>,
    live: Window<'a>,
}
impl Source for Input<'_> {
    fn bytes<const N: usize>(&self, at: usize) -> [u8; N] {
        let mut bytes = [0; N];
        if self.given.is_some_and(|given| given.copy_to(at, &mut bytes)) { bytes } else { self.live.bytes(at) }
    }
}

impl Blitter {
    pub fn new(memory: Arc<GuestMemory>) -> Self {
        Self { memory }
    }

    // What the console does with addresses that are not memory is not known.
    fn is_valid(&self, addr: PAddr, what: &str) -> bool {
        let valid = self.memory.phys(addr, 0).is_some();
        if !valid {
            log::error!("invalid {what} address {:#010X}", addr.0);
        }
        valid
    }
    /// The range as the decoder is given it: where the game keeps writing a page, the copy of the page that came with
    /// the command and not the page as it is by now.
    fn input(&self, addr: PAddr, len: u32) -> Input<'_> {
        let held = !Experiment::UnheldCommandRanges.on();
        Input {
            given: if held { self.memory.gpu_read(addr, len, GpuUse::Other) } else { None },
            live: Window::new(&self.memory, addr),
        }
    }

    pub fn fill(&self, config: &MemoryFillConfig, rasterizer: &mut dyn Rasterizer) {
        let (start, end) = (config.start_address(), config.end_address());
        if !self.is_valid(start, "start") || !self.is_valid(end, "end") {
            return;
        }
        if end <= start {
            log::error!("invalid memory range from {:#010X} to {:#010X}", start.0, end.0);
            return;
        }
        let len = end.0 - start.0;
        rasterizer.invalidate(start, len);

        // The last value of 24 or 16 bits is written whole, the last one of 32 bits only if it fits.
        let (value_size, len) = match (config.fill_24bit(), config.fill_32bit()) {
            (true, _) => (3, len.next_multiple_of(3)),
            (_, true) => (4, len & !3),
            _ => (2, len.next_multiple_of(2)),
        };
        let mut values = [0; 3 * 1024];
        for value in values.chunks_exact_mut(value_size) {
            value.copy_from_slice(&config.value_32bit().to_le_bytes()[..value_size]);
        }
        let len = len.min(self.memory.phys_len_from(start));
        for at in (0..len).step_by(values.len()) {
            let part = &values[..values.len().min((len - at) as usize)];
            self.memory.write_phys_from_gpu(start.offset(at), part);
        }
    }

    pub fn texture_copy(&self, config: &DisplayTransferConfig, rasterizer: &mut dyn Rasterizer) {
        let (src, dst) = (config.physical_input_address(), config.physical_output_address());
        if !self.is_valid(src, "input") || !self.is_valid(dst, "output") {
            return;
        }
        let copy = config.texture_copy();
        let mut remaining = copy.size() & !15;
        if remaining == 0 {
            log::error!("zero size. Real hardware freezes on this.");
            return;
        }
        let (input_gap, output_gap) = (copy.input_gap() * 16, copy.output_gap() * 16);
        // Without a gap everything is in one piece, even if the width is 0.
        let input_width = if input_gap == 0 { remaining } else { copy.input_width() * 16 };
        let output_width = if output_gap == 0 { remaining } else { copy.output_width() * 16 };
        if input_width == 0 || output_width == 0 {
            log::error!("zero input or output width. Real hardware freezes on this.");
            return;
        }

        // Bytes from the first row to the end of the last gap.
        let contiguous = |width: u32, gap: u32| (copy.size() / width).wrapping_mul(width.wrapping_add(gap));
        rasterizer.flush(src, contiguous(input_width, input_gap));
        let extent = match remaining / input_width {
            0 => remaining,
            rows => (rows - 1).wrapping_mul(input_width + input_gap).wrapping_add(input_width),
        };
        let input = self.input(src, extent);
        // The gaps of the output keep what the rasterizer holds.
        if output_gap != 0 {
            rasterizer.flush_and_invalidate(dst, contiguous(output_width, output_gap));
        } else {
            rasterizer.invalidate(dst, contiguous(output_width, output_gap));
        }

        let output_len = self.memory.phys_len_from(dst) as usize;
        let (mut from, mut to) = (0, 0);
        let (mut input_left, mut output_left) = (input_width, output_width);
        let mut piece = Vec::new();
        while remaining > 0 && from < input.live.len() && to < output_len {
            let size = input_left.min(output_left).min(remaining);
            // Of what lies past the memory, only the part before counts.
            piece.resize((size as usize).min(input.live.len() - from).min(output_len - to), 0);
            if !input.given.is_some_and(|given| given.copy_to(from, &mut piece))
                && let Some(live) = input.live.0
            {
                live.copy_to(from, &mut piece);
            }
            self.memory.write_phys_from_gpu(dst.offset(to as u32), &piece);

            from += size as usize;
            to += size as usize;
            input_left -= size;
            output_left -= size;
            remaining -= size;
            if input_left == 0 {
                input_left = input_width;
                from += input_gap as usize;
            }
            if output_left == 0 {
                output_left = output_width;
                to += output_gap as usize;
            }
        }
    }

    pub fn display_transfer(&self, config: &DisplayTransferConfig, rasterizer: &mut dyn Rasterizer) {
        let (src, mut dst) = (config.physical_input_address(), config.physical_output_address());
        if !self.is_valid(src, "input") || !self.is_valid(dst, "output") {
            return;
        }
        if [config.input_width(), config.input_height(), config.output_width(), config.output_height()].contains(&0) {
            log::error!("zero width or height in a display transfer {}", config.debug_name());
            return;
        }
        let (input_format, output_format) = (config.input_format(), config.output_format());
        let (Some(input_bytes), Some(output_bytes)) = (pixel_size(input_format), pixel_size(output_format)) else {
            log::error!("Unknown framebuffer format in {input_format:?} to {output_format:?}");
            return;
        };
        // With both flags the console makes a skewed picture, and some games rely on it to render correctly.
        if config.flip_vertically() && config.crop_input_lines() {
            let skipped = config.input_width().wrapping_sub(config.output_width());
            dst = dst.offset(skipped.wrapping_mul(config.output_height() - 1).wrapping_mul(output_bytes));
        }
        let scaling = config.scaling();
        if scaling.0 > ScalingMode::SCALE_XY.0 {
            log::error!("Unimplemented display transfer scaling mode {}", scaling.0);
            return;
        }
        if config.input_linear() && scaling != ScalingMode::NO_SCALE {
            log::error!("Scaling is only implemented on tiled input");
            return;
        }
        let horizontal_scale = u32::from(scaling != ScalingMode::NO_SCALE);
        let vertical_scale = u32::from(scaling == ScalingMode::SCALE_XY);
        let input_width = config.input_width();
        let output_width = config.output_width() >> horizontal_scale;
        let output_height = config.output_height() >> vertical_scale;

        let input_size = input_width.wrapping_mul(config.input_height()).wrapping_mul(input_bytes);
        let output_size = output_width.wrapping_mul(output_height).wrapping_mul(output_bytes);
        rasterizer.flush(src, input_size);
        let input = self.input(src, input_size);
        rasterizer.invalidate(config.physical_output_address(), output_size);

        let output = Window::new(&self.memory, dst);
        // Whole tiles, if the output has them.
        let touched = u64::from(output_width.next_multiple_of(8)) * u64::from(output_height.next_multiple_of(8));
        let touched = (touched * u64::from(output_bytes)).min(output.len() as u64) as u32;
        if touched != 0 {
            self.memory.log_write(dst, touched);
        }

        // Linear becomes tiled and the other way round, unless the game does not want that.
        let input_place = if config.input_linear() { linear } else { tiled };
        let output_place = if config.input_linear() != config.dont_swizzle() { tiled } else { linear };
        // Pixels to take the average of. In a tile the four of a square follow each other.
        let samples = 1 << (horizontal_scale + vertical_scale);
        for y in 0..output_height {
            let output_y = if config.flip_vertically() { output_height - y - 1 } else { y };
            for x in 0..output_width {
                let (input_x, input_y) = (x << horizontal_scale, y << vertical_scale);
                let from = input_place(input_x, input_y, input_width, input_bytes);
                let mut sum = [0u32; 4];
                for sample in 0..samples {
                    let pixel = load_pixel(&input, from + sample * input_bytes as usize, input_format);
                    sum.iter_mut().zip(pixel).for_each(|(sum, c)| *sum += u32::from(c));
                }
                let to = output_place(x, output_y, output_width, output_bytes);
                output.store_pixel(to, output_format, sum.map(|sum| (sum / samples as u32) as u8));
            }
        }
    }
}
