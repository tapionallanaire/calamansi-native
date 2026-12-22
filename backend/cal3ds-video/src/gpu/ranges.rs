// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-gpu`: addresses of GX commands, what a command reads and writes, and how long it takes.

use cal3ds_api::gpu::GxCommand;
use cal3ds_api::regions::{
    FCRAM_PADDR, LINEAR_HEAP_VADDR, LINEAR_HEAP_VADDR_END, N3DS_EXTRA_RAM_PADDR, N3DS_EXTRA_RAM_VADDR,
    N3DS_EXTRA_RAM_VADDR_END, NEW_LINEAR_HEAP_VADDR, NEW_LINEAR_HEAP_VADDR_END, PLUGIN_3GX_FB_VADDR,
    PLUGIN_3GX_FB_VADDR_END, VRAM_PADDR, VRAM_VADDR, VRAM_VADDR_END,
};
use cal3ds_api::{PAddr, VAddr};
use cal3ds_mem::GuestMemory;
use cal3ds_pica::regs::PixelFormat;

/// Address translation of the GSP module. The linear heaps and the New 3DS extra memory must contain both the start and
/// the end of the buffer, VRAM only the start. The ends of the ranges are inclusive.
pub(super) fn translate(memory: &GuestMemory, addr: VAddr, len: u32) -> Option<PAddr> {
    let (start, end) = (addr.0, addr.0.wrapping_add(len));
    let within = |from: u32, to: u32| (from..=to).contains(&start) && (from..=to).contains(&end);
    let found = if within(LINEAR_HEAP_VADDR, LINEAR_HEAP_VADDR_END) {
        Some(start - LINEAR_HEAP_VADDR + FCRAM_PADDR)
    } else if within(NEW_LINEAR_HEAP_VADDR, NEW_LINEAR_HEAP_VADDR_END) {
        Some(start - NEW_LINEAR_HEAP_VADDR + FCRAM_PADDR)
    } else if (VRAM_VADDR..=VRAM_VADDR_END).contains(&start) {
        Some(start - VRAM_VADDR + VRAM_PADDR)
    } else if within(N3DS_EXTRA_RAM_VADDR, N3DS_EXTRA_RAM_VADDR_END) {
        Some(start - N3DS_EXTRA_RAM_VADDR + N3DS_EXTRA_RAM_PADDR)
    } else if within(PLUGIN_3GX_FB_VADDR, PLUGIN_3GX_FB_VADDR_END) {
        memory.plugin_framebuffer().map(|buffer| (start - PLUGIN_3GX_FB_VADDR).wrapping_add(buffer.0))
    } else {
        None
    };
    if found.is_none() {
        log::error!(target: "HW.GPU", "Invalid GPU buffer address {start:#010X} (size {len:#X})");
    }
    found.map(PAddr)
}
/// As the GSP module puts it into a register: 0 where the buffer is not in memory the GPU sees.
pub(super) fn translate_or_null(memory: &GuestMemory, addr: VAddr, len: u32) -> PAddr {
    translate(memory, addr, len).unwrap_or_default()
}
pub(super) fn is_vram(addr: VAddr) -> bool {
    (VRAM_VADDR..=VRAM_VADDR_END).contains(&addr.0)
}

/// Average speeds in MiB/s, measured on the console: RAM to RAM, RAM to VRAM, VRAM to RAM, VRAM to VRAM. Fills are taken
/// to be as fast as texture copies.
const DMA_SPEED: [f64; 4] = [190.0, 310.0, 380.0, 380.0];
const TEXTURE_SPEED: [f64; 4] = [450.0, 3100.0, 5400.0, 5400.0];

fn delay(speed: &[f64; 4], from_vram: bool, to_vram: bool, bytes: u32) -> u64 {
    let speed = speed[usize::from(from_vram) * 2 + usize::from(to_vram)];
    (f64::from(bytes) * (1e9 / (speed * 1024.0 * 1024.0))) as u64
}
/// Nanoseconds that a copy by the CPU's DMA takes.
pub(super) fn dma_delay(from_vram: bool, to_vram: bool, bytes: u32) -> u64 {
    delay(&DMA_SPEED, from_vram, to_vram, bytes)
}
/// Of a fill, a transfer or a texture copy.
pub(super) fn copy_delay(from_vram: bool, to_vram: bool, bytes: u32) -> u64 {
    delay(&TEXTURE_SPEED, from_vram, to_vram, bytes)
}

/// 0 for the formats that do not exist. The C++ stops there.
pub(super) fn pixel_bytes(format: PixelFormat) -> u32 {
    if format.0 <= PixelFormat::RGBA4.0 { format.bytes_per_pixel() } else { 0 }
}
/// From the first byte to the last of a copy in rows with gaps between them. `width` and `gap` are in units of 16 bytes.
/// Without a gap that is all of it, also what is left over of a row.
pub(super) fn copy_extent(size: u32, width: u32, gap: u32) -> u32 {
    if gap == 0 { size } else { rows_extent(size, width, gap) }
}
/// The same in whole rows, for the rules.
pub(super) fn rows_extent(size: u32, width: u32, gap: u32) -> u32 {
    let (row, gap) = (width * 16, gap * 16);
    if row != 0 && size > row { (size / row - 1).wrapping_mul(row + gap).wrapping_add(row) } else { size }
}

const FLIP: u32 = 1;
const CROP: u32 = 1 << 2;
const IS_COPY: u32 = 1 << 3;

fn format(flags: u32, shift: u32) -> u32 {
    pixel_bytes(PixelFormat(flags >> shift & 7))
}
/// The register has the address without its low 3 bits.
fn place(memory: &GuestMemory, addr: VAddr, len: u32) -> PAddr {
    PAddr(translate_or_null(memory, addr, len).0 & !7)
}
type Range = (PAddr, u32);

/// What a transfer or copy reads, by the command alone. `None` if that depends on registers which earlier commands may
/// still write: a transfer command that says it is a copy, or a copy command that says it is none.
pub(super) fn source_of(memory: &GuestMemory, command: &GxCommand) -> Option<Range> {
    match *command {
        GxCommand::DisplayTransfer { src, src_dim, dst_dim, flags, .. } if flags & IS_COPY == 0 => {
            // Rows as long as the source's are, as many as the taller of the two has.
            let rows = (src_dim >> 16).max(dst_dim >> 16);
            Some((place(memory, src, 1), (src_dim & 0xFFFF).wrapping_mul(rows).wrapping_mul(format(flags, 8))))
        }
        GxCommand::TextureCopy { src, len, src_gap, flags, .. } if flags & IS_COPY != 0 => {
            Some((place(memory, src, len), copy_extent(len, src_gap & 0xFFFF, src_gap >> 16)))
        }
        _ => None,
    }
}
/// What a fill, a transfer or a copy writes. `None` as for [`source_of`].
pub(super) fn targets_of(memory: &GuestMemory, command: &GxCommand) -> Option<[Range; 2]> {
    let one = |range| Some([range, Range::default()]);
    match *command {
        GxCommand::Fill(units) => Some(units.map(|unit| {
            if unit.start.is_null() || unit.start >= unit.end {
                return Range::default();
            }
            let len = unit.end.0 - unit.start.0;
            (place(memory, unit.start, len), len)
        })),
        GxCommand::DisplayTransfer { dst, src_dim, dst_dim, flags, .. } if flags & IS_COPY == 0 => {
            let pixel = format(flags, 12);
            let (width, height, input_width) = (dst_dim & 0xFFFF, dst_dim >> 16, src_dim & 0xFFFF);
            let mut size = width.wrapping_mul(height).wrapping_mul(pixel);
            // Flipped and cropped at once, it is written further on: see the transfer itself.
            if flags & FLIP != 0 && flags & CROP != 0 && input_width > width && height != 0 {
                size = size.wrapping_add((input_width - width).wrapping_mul(height - 1).wrapping_mul(pixel));
            }
            one((place(memory, dst, 1), size))
        }
        GxCommand::TextureCopy { dst, len, dst_gap, flags, .. } if flags & IS_COPY != 0 => {
            one((place(memory, dst, len), copy_extent(len, dst_gap & 0xFFFF, dst_gap >> 16)))
        }
        _ => None,
    }
}
/// What a transfer or copy puts out, for the pacing: as `targets_of`, but without what a flipped one writes further on.
pub(super) fn output_of(memory: &GuestMemory, command: &GxCommand) -> Option<Range> {
    match *command {
        GxCommand::DisplayTransfer { dst, dst_dim, flags, .. } if flags & IS_COPY == 0 => Some((
            place(memory, dst, 1),
            (dst_dim & 0xFFFF).wrapping_mul(dst_dim >> 16).wrapping_mul(format(flags, 12)),
        )),
        GxCommand::TextureCopy { .. } => targets_of(memory, command).map(|[output, _]| output),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::gpu::FillUnit;

    #[test]
    fn addresses_are_translated_as_by_the_gsp_module() {
        let memory = GuestMemory::new(true).unwrap();
        let to = |addr, len| translate(&memory, VAddr(addr), len).map(|addr| addr.0);
        for (addr, len, physical) in [
            (0x1400_0000, 0, Some(0x2000_0000)),
            (0x1400_1000, 0x07FF_F000, Some(0x2000_1000)),
            (0x1400_1000, 0x07FF_F001, None),
            // The end is inside.
            (0x1C00_0000, 0, Some(0x2800_0000)),
            (0x1C00_0000, 1, None),
            (0x3000_0010, 0x20, Some(0x2000_0010)),
            (0x4000_0000, 0, Some(0x3000_0000)),
            (0x3FFF_FFFF, 2, None),
            // Of VRAM only the start is looked at.
            (0x1F00_0000, 0xFFFF_FFFF, Some(0x1800_0000)),
            (0x1F60_0000, 0x1000, Some(0x1860_0000)),
            (0x1F60_0001, 0, None),
            // The end wraps around to before the start.
            (0x1400_1000, 0xFFFF_F000, Some(0x2000_1000)),
            (0x1400_1000, 0xFFFF_E000, None),
            // The end of the extra memory is the start of VRAM; both know the start.
            (0x1E80_0000, 0x0040_0000, Some(0x1F00_0000)),
            (0x1EC0_0000, 0, Some(0x1F40_0000)),
            (0x1EBF_FFFF, 2, None),
            (0x0600_0000, 4, None),
            (0x0800_0000, 4, None),
            (0, 0, None),
        ] {
            assert_eq!(to(addr, len), physical, "{addr:#X} {len:#X}");
        }
        memory.set_plugin_framebuffer(Some(PAddr(0x2123_0000)));
        assert_eq!(translate(&memory, VAddr(0x0600_0100), 0x10), Some(PAddr(0x2123_0100)));
        assert_eq!(translate(&memory, VAddr(0x060A_9000), 1), None);
    }

    #[test]
    fn delays_are_those_of_the_table() {
        // 1 MiB at n MiB/s takes 1e9 / n ns.
        const MIB: u32 = 1 << 20;
        let all = |of: fn(bool, bool, u32) -> u64| {
            [(false, false), (false, true), (true, false), (true, true)].map(|(from, to)| of(from, to, MIB))
        };
        assert_eq!(all(dma_delay), [5_263_157, 3_225_806, 2_631_578, 2_631_578]);
        assert_eq!(all(copy_delay), [2_222_222, 322_580, 185_185, 185_185]);
        assert_eq!(copy_delay(false, false, 0), 0);
    }

    #[test]
    fn ranges_go_by_the_command_alone() {
        let memory = GuestMemory::new(false).unwrap();
        let (src, dst) = (VAddr(0x1400_0104), VAddr(0x1F00_1000));
        // RGBA8 of 256x64 to RGB565 of 240x80.
        let transfer = |flags: u32| {
            let (src_dim, dst_dim) = (64 << 16 | 256, 80 << 16 | 240);
            GxCommand::DisplayTransfer { src, dst, src_dim, dst_dim, flags: flags | 2 << 12 }
        };
        let plain = transfer(0);
        assert_eq!(source_of(&memory, &plain), Some((PAddr(0x2000_0100), 256 * 80 * 4)));
        assert_eq!(targets_of(&memory, &plain).unwrap()[0], (PAddr(0x1800_1000), 240 * 80 * 2));
        let cropped = transfer(FLIP | CROP);
        assert_eq!(targets_of(&memory, &cropped).unwrap()[0].1, 240 * 80 * 2 + 16 * 79 * 2);
        assert_eq!(output_of(&memory, &cropped).unwrap().1, 240 * 80 * 2);
        let copies = transfer(IS_COPY);
        assert_eq!((source_of(&memory, &copies), output_of(&memory, &copies)), (None, None));
        assert!(targets_of(&memory, &copies).is_none());

        let copy = |len, gap, flags| GxCommand::TextureCopy { src, dst, len, src_gap: gap, dst_gap: 0, flags };
        assert_eq!(source_of(&memory, &copy(0x100, 2 << 16 | 4, 8)), Some((PAddr(0x2000_0100), 3 * 0x60 + 0x40)));
        assert_eq!(targets_of(&memory, &copy(0x100, 2 << 16 | 4, 8)).unwrap()[0], (PAddr(0x1800_1000), 0x100));
        assert_eq!(source_of(&memory, &copy(0x40, 2 << 16 | 4, 8)).unwrap().1, 0x40, "one row has no gap");
        assert_eq!(source_of(&memory, &copy(0x100, 0, 0)), None);
        assert_eq!((copy_extent(0x50, 4, 0), rows_extent(0x50, 4, 0), rows_extent(0x50, 0, 1)), (0x50, 0x40, 0x50));

        let unit = |start, end| FillUnit { start: VAddr(start), end: VAddr(end), ..FillUnit::default() };
        let fill = GxCommand::Fill([unit(0x1F00_0000, 0x1F00_0100), unit(0, 0x1F00_0100)]);
        assert_eq!(targets_of(&memory, &fill), Some([(PAddr(0x1800_0000), 0x100), (PAddr(0), 0)]));
        assert_eq!(pixel_bytes(PixelFormat(5)), 0);
    }
}
