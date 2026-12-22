// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/memory.h. Copyright Citra / Azahar Emulator Project contributors.
//! Address map of the console. `*_PADDR` are physical, `*_VADDR` virtual. Plain `u32`, because they
//! are used in range arithmetic; wrap them in [`crate::PAddr`] or [`crate::VAddr`] at a call.

/// Guest page size.
pub const PAGE_SIZE: u32 = 0x1000;
pub const PAGE_MASK: u32 = PAGE_SIZE - 1;
pub const PAGE_BITS: u32 = 12;
/// Pages in the 32-bit guest address space.
pub const PAGE_COUNT: usize = 1 << (32 - PAGE_BITS);

pub const IO_AREA_PADDR: u32 = 0x1010_0000;
/// IO area size (4MB)
pub const IO_AREA_SIZE: u32 = 0x0040_0000;
pub const IO_AREA_PADDR_END: u32 = IO_AREA_PADDR + IO_AREA_SIZE;
pub const MPCORE_RAM_PADDR: u32 = 0x17E0_0000;
/// MPCore internal memory size (8KB)
pub const MPCORE_RAM_SIZE: u32 = 0x00002000;
pub const MPCORE_RAM_PADDR_END: u32 = MPCORE_RAM_PADDR + MPCORE_RAM_SIZE;
pub const VRAM_PADDR: u32 = 0x1800_0000;
/// VRAM size (6MB)
pub const VRAM_SIZE: u32 = 0x0060_0000;
pub const VRAM_PADDR_END: u32 = VRAM_PADDR + VRAM_SIZE;
pub const N3DS_EXTRA_RAM_PADDR: u32 = 0x1F00_0000;
/// New 3DS additional memory size (4MB)
pub const N3DS_EXTRA_RAM_SIZE: u32 = 0x0040_0000;
pub const N3DS_EXTRA_RAM_PADDR_END: u32 = N3DS_EXTRA_RAM_PADDR + N3DS_EXTRA_RAM_SIZE;
pub const DSP_RAM_PADDR: u32 = 0x1FF0_0000;
/// DSP memory size (512KB)
pub const DSP_RAM_SIZE: u32 = 0x0008_0000;
pub const DSP_RAM_PADDR_END: u32 = DSP_RAM_PADDR + DSP_RAM_SIZE;
pub const AXI_WRAM_PADDR: u32 = 0x1FF8_0000;
/// AXI WRAM size (512KB)
pub const AXI_WRAM_SIZE: u32 = 0x0008_0000;
pub const AXI_WRAM_PADDR_END: u32 = AXI_WRAM_PADDR + AXI_WRAM_SIZE;
pub const FCRAM_PADDR: u32 = 0x2000_0000;
/// FCRAM size on the Old 3DS (128MB)
pub const FCRAM_SIZE: u32 = 0x0800_0000;
/// FCRAM size on the New 3DS (256MB)
pub const FCRAM_N3DS_SIZE: u32 = 0x1000_0000;
pub const FCRAM_PADDR_END: u32 = FCRAM_PADDR + FCRAM_SIZE;
pub const FCRAM_N3DS_PADDR_END: u32 = FCRAM_PADDR + FCRAM_N3DS_SIZE;
pub const PROCESS_IMAGE_VADDR: u32 = 0x0010_0000;
pub const PROCESS_IMAGE_MAX_SIZE: u32 = 0x03F0_0000;
pub const PROCESS_IMAGE_VADDR_END: u32 = PROCESS_IMAGE_VADDR + PROCESS_IMAGE_MAX_SIZE;
pub const IPC_MAPPING_VADDR: u32 = 0x0400_0000;
pub const IPC_MAPPING_SIZE: u32 = 0x0400_0000;
pub const IPC_MAPPING_VADDR_END: u32 = IPC_MAPPING_VADDR + IPC_MAPPING_SIZE;
pub const HEAP_VADDR: u32 = 0x0800_0000;
pub const HEAP_SIZE: u32 = 0x0800_0000;
pub const HEAP_VADDR_END: u32 = HEAP_VADDR + HEAP_SIZE;
pub const SHARED_MEMORY_VADDR: u32 = 0x1000_0000;
pub const SHARED_MEMORY_SIZE: u32 = 0x0400_0000;
pub const SHARED_MEMORY_VADDR_END: u32 = SHARED_MEMORY_VADDR + SHARED_MEMORY_SIZE;
pub const LINEAR_HEAP_VADDR: u32 = 0x1400_0000;
pub const LINEAR_HEAP_SIZE: u32 = 0x0800_0000;
pub const LINEAR_HEAP_VADDR_END: u32 = LINEAR_HEAP_VADDR + LINEAR_HEAP_SIZE;
pub const N3DS_EXTRA_RAM_VADDR: u32 = 0x1E80_0000;
pub const N3DS_EXTRA_RAM_VADDR_END: u32 = N3DS_EXTRA_RAM_VADDR + N3DS_EXTRA_RAM_SIZE;
pub const IO_AREA_VADDR: u32 = 0x1EC0_0000;
pub const IO_AREA_VADDR_END: u32 = IO_AREA_VADDR + IO_AREA_SIZE;
pub const VRAM_VADDR: u32 = 0x1F00_0000;
pub const VRAM_VADDR_END: u32 = VRAM_VADDR + VRAM_SIZE;
pub const DSP_RAM_VADDR: u32 = 0x1FF0_0000;
pub const DSP_RAM_VADDR_END: u32 = DSP_RAM_VADDR + DSP_RAM_SIZE;
pub const CONFIG_MEMORY_VADDR: u32 = 0x1FF8_0000;
pub const CONFIG_MEMORY_SIZE: u32 = 0x00001000;
pub const CONFIG_MEMORY_VADDR_END: u32 = CONFIG_MEMORY_VADDR + CONFIG_MEMORY_SIZE;
pub const SHARED_PAGE_VADDR: u32 = 0x1FF8_1000;
pub const SHARED_PAGE_SIZE: u32 = 0x00001000;
pub const SHARED_PAGE_VADDR_END: u32 = SHARED_PAGE_VADDR + SHARED_PAGE_SIZE;
pub const TLS_AREA_VADDR: u32 = 0x1FF8_2000;
pub const TLS_ENTRY_SIZE: u32 = 0x200;
pub const NEW_LINEAR_HEAP_VADDR: u32 = 0x3000_0000;
pub const NEW_LINEAR_HEAP_SIZE: u32 = 0x1000_0000;
pub const NEW_LINEAR_HEAP_VADDR_END: u32 = NEW_LINEAR_HEAP_VADDR + NEW_LINEAR_HEAP_SIZE;
pub const PLUGIN_3GX_FB_VADDR: u32 = 0x0600_0000;
pub const PLUGIN_3GX_FB_SIZE: u32 = 0x000A_9000;
pub const PLUGIN_3GX_FB_VADDR_END: u32 = PLUGIN_3GX_FB_VADDR + PLUGIN_3GX_FB_SIZE;
