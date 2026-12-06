//! 3DS ARM11 Virtual Memory System (`calamansi-3ds-rs`).
//!
//! Maps the standard Horizon OS userland address regions:
//! - `0x0010_0000`: Application `.text` / `.rodata` / `.data` / `.bss`
//! - `0x0800_0000`: Application Heap (allocated via `svcControlMemory`)
//! - `0x0FFF_0000..0x1000_0000`: Main Thread Stack (64 KiB+)
//! - `0x1000_0000`: HID Shared Memory (live gamepad + touch input)
//! - `0x1400_0000`: Linear FCRAM Heap (DMA/GPU accessible)
//! - `0x1F00_0000`: VRAM (6 MiB — holds GSP top/bottom framebuffers)
//! - `0x1FF0_0000`: DSP RAM (512 KiB)
//! - `0x1FF8_0000`: Shared Page + Config Memory
//! - `0x1FF8_2000`: Thread Local Storage (TLS + IPC command buffer at `+0x80`)

use ctr_recomp::ncch::CtrDumpInfo;

pub const CODE_BASE: u32 = 0x0010_0000;
pub const HEAP_BASE: u32 = 0x0800_0000;
pub const MAP_BASE: u32 = 0x0E00_0000;
pub const STACK_BASE: u32 = 0x0FF0_0000;
pub const STACK_TOP: u32 = 0x1000_0000;
pub const HID_SHMEM_BASE: u32 = 0x1000_0000;
pub const GSP_SHMEM_BASE: u32 = 0x1000_4000;
pub const LINEAR_HEAP_BASE: u32 = 0x1400_0000;
/// Placed at top of the 128 MiB linear FCRAM window (`0x1400_0000..0x1C00_0000`) so extended-memory
/// titles (80/96 MiB linear heap) never collide AND `osConvertVirtToPhys` maps it cleanly to FCRAM!
pub const SHARED_FONT_BASE: u32 = 0x1B80_0000;
pub const SHARED_FONT_SIZE: usize = 0x0034_0000; // 3.25 MiB (0x80 header + 3.19 MiB cbf_std.bcfnt)
pub const VRAM_BASE: u32 = 0x1F00_0000;
pub const VRAM_SIZE: usize = 6 * 1024 * 1024;
pub const DSP_RAM_BASE: u32 = 0x1FF0_0000;
pub const SHARED_PAGE_BASE: u32 = 0x1FF8_0000;
pub const TLS_BASE: u32 = 0x1FF8_2000;
pub const TLS_SLOT_SIZE: u32 = 0x200;
pub const TLS_TOTAL_SIZE: usize = 0x10000; // 128 thread TLS slots
pub const IPC_CMD_BUF_ADDR: u32 = TLS_BASE + 0x80;

/// 4 KiB page table covering `0x0000_0000..0x2000_0000` (512 MiB = 131,072 pages = 1 MiB).
pub const FASTMEM_PAGES: usize = 0x2000_0000 >> 12;

pub struct MappedRegion {
    pub base: u32,
    pub data: Vec<u8>,
}

pub struct Memory3ds {
    pub code: Vec<u8>,
    /// Dynamic virtual mappings (CRO/CRS modules in `0x0010_0000..0x0400_0000`, etc.)
    pub mapped_regions: Vec<MappedRegion>,
    pub heap: Vec<u8>,
    pub map_area: Vec<u8>,
    pub stack: Vec<u8>,
    pub hid_shmem: Vec<u8>,
    pub hid_vaddr: u32,
    pub gsp_shmem: Vec<u8>,
    pub gsp_vaddr: u32,
    pub linear_heap: Vec<u8>,
    pub shared_font: Vec<u8>,
    pub shared_font_vaddr: u32,
    pub vram: Vec<u8>,
    pub dsp_ram: Vec<u8>,
    pub shared_page: Vec<u8>,
    pub tls: Vec<u8>,
    /// Fast 4 KiB software/JIT page table pointing directly into owned backing `Vec<u8>` buffers.
    pub page_table: Vec<*mut u8>,
    /// Monotonic generation bumped whenever executable code or CRO mappings change (invalidates JIT cache).
    pub code_gen: u64,
    pub app_mem_alloc: u32,
    pub unmapped_reads: u64,
    pub unmapped_writes: u64,
    pub last_unmapped_read: u32,
    pub last_unmapped_write: u32,
}

// `page_table` pointers exclusively alias `Memory3ds`'s own owned `Vec<u8>` heap allocations
// and are rebuilt whenever any region moves or resizes.
unsafe impl Send for Memory3ds {}

impl Memory3ds {
    pub fn new() -> Self {
        let mut shared_page = vec![0u8; 0x2000];
        // 0x1FF8_0000..0x1FF8_1000: Horizon OS ConfigMem
        shared_page[0x02] = 0x3A; // kernel_version_min
        shared_page[0x03] = 0x02; // kernel_version_maj
        shared_page[0x10..0x14].copy_from_slice(&2u32.to_le_bytes()); // sys_core_ver
        shared_page[0x14] = 0x01; // unit_info (retail)
        shared_page[0x16] = 0x01; // prev_firm
        shared_page[0x18..0x1C].copy_from_slice(&0x0000_F450u32.to_le_bytes()); // ctr_sdk_ver
        shared_page[0x30..0x34].copy_from_slice(&0u32.to_le_bytes()); // app_mem_type (64 MiB Old3DS)
        shared_page[0x40..0x44].copy_from_slice(&0x0400_0000u32.to_le_bytes()); // app_mem_alloc (64 MiB)
        shared_page[0x44..0x48].copy_from_slice(&0x02C0_0000u32.to_le_bytes()); // sys_mem_alloc
        shared_page[0x48..0x4C].copy_from_slice(&0x0140_0000u32.to_le_bytes()); // base_mem_alloc
        shared_page[0x62] = 0x3A; // firm_version_min
        shared_page[0x63] = 0x02; // firm_version_maj
        shared_page[0x64..0x68].copy_from_slice(&2u32.to_le_bytes()); // firm_sys_core_ver
        shared_page[0x68..0x6C].copy_from_slice(&0x0000_F450u32.to_le_bytes()); // firm_ctr_sdk_ver
        // 0x1FF8_1000..0x1FF8_2000: SharedPage
        shared_page[0x1004] = 0x01; // running_hw: Retail
        shared_page[0x1066] = 0x03; // wifi_link_level: full
        shared_page[0x1080..0x1084].copy_from_slice(&0.0f32.to_le_bytes()); // sliderstate_3d: 0.0 (2D mode)
        shared_page[0x1084] = 0x01; // ledstate_3d: off
        shared_page[0x1085] = 0x15; // battery_state: adapter connected + full

        let mut mem = Self {
            code: Vec::new(),
            mapped_regions: Vec::new(),
            heap: vec![0u8; 64 * 1024 * 1024],        // 64+ MiB user heap (expands for ext-mem titles)
            map_area: vec![0u8; 16 * 1024 * 1024],    // 16 MiB 0x0E00_0000 MAP/thread-stack region
            stack: vec![0u8; 1024 * 1024],            // 1 MiB stack window
            hid_shmem: vec![0u8; 0x4000],             // 16 KiB HID shared memory
            hid_vaddr: HID_SHMEM_BASE,
            gsp_shmem: vec![0u8; 0x4000],             // 16 KiB GSP interrupt/cmd relay
            gsp_vaddr: GSP_SHMEM_BASE,
            linear_heap: vec![0u8; 64 * 1024 * 1024], // 64+ MiB linear FCRAM (expands for ext-mem titles)
            shared_font: vec![0u8; SHARED_FONT_SIZE], // 3.25 MiB SharedFont BCFNT (0x1B80_0000..0x1BB4_0000)
            shared_font_vaddr: SHARED_FONT_BASE,
            vram: vec![0u8; VRAM_SIZE],               // 6 MiB VRAM
            dsp_ram: vec![0u8; 512 * 1024],           // 512 KiB DSP RAM
            shared_page,
            tls: vec![0u8; TLS_TOTAL_SIZE],           // 128 x 0x200 TLS + IPC command buffers
            page_table: vec![std::ptr::null_mut(); FASTMEM_PAGES],
            code_gen: 1,
            app_mem_alloc: 0x0400_0000,
            unmapped_reads: 0,
            unmapped_writes: 0,
            last_unmapped_read: 0,
            last_unmapped_write: 0,
        };
        mem.rebuild_page_table();
        mem
    }

    /// Rebuild the 4 KiB fastmem page table in exact `resolve_slice` priority order.
    pub fn rebuild_page_table(&mut self) {
        self.page_table.fill(std::ptr::null_mut());
        fn map_buf(table: &mut [*mut u8], base: u32, buf: &mut [u8]) {
            if (base & 0xFFF) != 0 || buf.len() < 0x1000 {
                return;
            }
            let start_page = (base >> 12) as usize;
            let num_pages = buf.len() >> 12;
            let base_ptr = buf.as_mut_ptr();
            for p in 0..num_pages {
                let idx = start_page + p;
                if idx >= table.len() {
                    break;
                }
                table[idx] = unsafe { base_ptr.add(p << 12) };
            }
        }
        // Lowest priority first -> highest priority overwrites (mirrors `resolve_slice` top-to-bottom)
        map_buf(&mut self.page_table, TLS_BASE, &mut self.tls);
        map_buf(&mut self.page_table, SHARED_PAGE_BASE, &mut self.shared_page);
        map_buf(&mut self.page_table, DSP_RAM_BASE, &mut self.dsp_ram);
        map_buf(&mut self.page_table, VRAM_BASE, &mut self.vram);
        map_buf(&mut self.page_table, SHARED_FONT_BASE, &mut self.shared_font);
        map_buf(&mut self.page_table, self.shared_font_vaddr, &mut self.shared_font);
        map_buf(&mut self.page_table, LINEAR_HEAP_BASE, &mut self.linear_heap);
        map_buf(&mut self.page_table, GSP_SHMEM_BASE, &mut self.gsp_shmem);
        map_buf(&mut self.page_table, HID_SHMEM_BASE, &mut self.hid_shmem);
        map_buf(&mut self.page_table, self.gsp_vaddr, &mut self.gsp_shmem);
        map_buf(&mut self.page_table, self.hid_vaddr, &mut self.hid_shmem);
        map_buf(&mut self.page_table, STACK_BASE, &mut self.stack);
        map_buf(&mut self.page_table, MAP_BASE, &mut self.map_area);
        map_buf(&mut self.page_table, HEAP_BASE, &mut self.heap);
        for r in self.mapped_regions.iter_mut().rev() {
            if r.base < HEAP_BASE {
                map_buf(&mut self.page_table, r.base, &mut r.data);
            }
        }
        map_buf(&mut self.page_table, CODE_BASE, &mut self.code);
    }

    pub fn set_hid_vaddr(&mut self, addr: u32) {
        self.hid_vaddr = addr;
        self.rebuild_page_table();
    }

    pub fn set_gsp_vaddr(&mut self, addr: u32) {
        self.gsp_vaddr = addr;
        self.rebuild_page_table();
    }

    pub fn set_shared_font_vaddr(&mut self, addr: u32) {
        self.shared_font_vaddr = addr;
        self.rebuild_page_table();
    }

    pub fn invalidate_code(&mut self) {
        self.code_gen = self.code_gen.wrapping_add(1);
    }

    /// Map an unpacked 3DS application's `.text`, `.rodata`, `.data`, and `.bss` into `0x0010_0000`,
    /// and configure ConfigMem / heap sizes from ExHeader `system_mode` (including 80/96/124 MiB Extended Memory!).
    pub fn map_app(&mut self, app: &CtrDumpInfo, code_bytes: &[u8]) {
        self.mapped_regions.clear();
        // Horizon OS memory_region_sizes table:
        let (mem_type, app_alloc, sys_alloc, base_alloc): (u32, u32, u32, u32) = match app.n3ds_mode {
            1 => (6, 0x07C0_0000, 0x0640_0000, 0x0200_0000), // New3DS Prod (124 MiB)
            2 => (7, 0x0B20_0000, 0x02E0_0000, 0x0200_0000), // New3DS Dev1 (178 MiB)
            _ => match app.system_mode {
                2 => (2, 0x0600_0000, 0x00C0_0000, 0x0140_0000), // Old3DS Dev1 (96 MiB)
                3 => (3, 0x0500_0000, 0x01C0_0000, 0x0140_0000), // Old3DS Dev2 ExtMem (80 MiB — Ultra Sun!)
                4 => (4, 0x0480_0000, 0x0240_0000, 0x0140_0000), // Old3DS Dev3 (72 MiB)
                5 => (5, 0x0200_0000, 0x04C0_0000, 0x0140_0000), // Old3DS Dev4 (32 MiB)
                _ => (0, 0x0400_0000, 0x02C0_0000, 0x0140_0000), // Old3DS Prod (64 MiB)
            },
        };
        self.app_mem_alloc = app_alloc;
        self.shared_page[0x30..0x34].copy_from_slice(&mem_type.to_le_bytes());
        self.shared_page[0x40..0x44].copy_from_slice(&app_alloc.to_le_bytes());
        self.shared_page[0x44..0x48].copy_from_slice(&sys_alloc.to_le_bytes());
        self.shared_page[0x48..0x4C].copy_from_slice(&base_alloc.to_le_bytes());
        // Expand user heap and linear heap when an Extended-Memory title needs > 64 MiB (cap linear at 120 MiB below SHARED_FONT_BASE)
        let target_heap = (app_alloc as usize).clamp(64 * 1024 * 1024, 128 * 1024 * 1024);
        if self.heap.len() < target_heap {
            self.heap.resize(target_heap, 0);
        }
        let target_linear = (app_alloc as usize).clamp(64 * 1024 * 1024, 120 * 1024 * 1024);
        if self.linear_heap.len() < target_linear {
            self.linear_heap.resize(target_linear, 0);
        }

        let text_len = (app.text.num_pages as usize) * 0x1000;
        let ro_len = (app.rodata.num_pages as usize) * 0x1000;
        let data_len = (app.data.num_pages as usize) * 0x1000;
        let bss_len = (app.bss_size as usize).next_multiple_of(0x1000);

        let min_len = (text_len + ro_len + data_len + bss_len).max(code_bytes.len().next_multiple_of(0x1000));
        let total = min_len.clamp(0x10000, 64 * 1024 * 1024);
        self.code = vec![0u8; total];

        if !code_bytes.is_empty() {
            // Copy contiguous code image into page-aligned segments matching ExHeader layout
            let mut src_off = 0usize;
            if text_len > 0 && app.text.vaddr >= CODE_BASE {
                let dst = (app.text.vaddr - CODE_BASE) as usize;
                let n = text_len.min(code_bytes.len().saturating_sub(src_off)).min(total.saturating_sub(dst));
                self.code[dst..dst + n].copy_from_slice(&code_bytes[src_off..src_off + n]);
                src_off += n;
            }
            if ro_len > 0 && app.rodata.vaddr >= CODE_BASE {
                let dst = (app.rodata.vaddr - CODE_BASE) as usize;
                let n = ro_len.min(code_bytes.len().saturating_sub(src_off)).min(total.saturating_sub(dst));
                self.code[dst..dst + n].copy_from_slice(&code_bytes[src_off..src_off + n]);
                src_off += n;
            }
            if data_len > 0 && app.data.vaddr >= CODE_BASE {
                let dst = (app.data.vaddr - CODE_BASE) as usize;
                let n = data_len.min(code_bytes.len().saturating_sub(src_off)).min(total.saturating_sub(dst));
                self.code[dst..dst + n].copy_from_slice(&code_bytes[src_off..src_off + n]);
                src_off += n;
            }
            if src_off == 0 {
                let n = code_bytes.len().min(total);
                self.code[..n].copy_from_slice(&code_bytes[..n]);
            }
        }
        self.rebuild_page_table();
        self.invalidate_code();
    }

    /// Map a dynamic CRO/CRS memory range at `dst_vaddr` initialized from `src_vaddr` (`size` bytes).
    pub fn map_region_from_vaddr(&mut self, dst_vaddr: u32, src_vaddr: u32, size: u32) {
        let len = (size as usize).min(32 * 1024 * 1024);
        let data = self.read_bytes(src_vaddr, len);
        self.mapped_regions.retain(|r| {
            let r_end = r.base.saturating_add(r.data.len() as u32);
            let d_end = dst_vaddr.saturating_add(len as u32);
            r_end <= dst_vaddr || r.base >= d_end
        });
        self.mapped_regions.push(MappedRegion {
            base: dst_vaddr,
            data,
        });
        self.rebuild_page_table();
        self.invalidate_code();
    }

    /// Unmap (or crop tail of) a dynamic CRO/CRS memory range, copying its modified bytes back to `dst_buf_vaddr`.
    pub fn unmap_region_to_vaddr(&mut self, region_vaddr: u32, dst_buf_vaddr: u32, size: u32) {
        let len = (size as usize).min(32 * 1024 * 1024);
        let bytes = self.read_bytes(region_vaddr, len);
        if dst_buf_vaddr != 0 && !bytes.is_empty() {
            self.write_bytes(dst_buf_vaddr, &bytes);
        }
        let u_end = region_vaddr.saturating_add(len as u32);
        let mut updated = Vec::with_capacity(self.mapped_regions.len());
        for r in self.mapped_regions.drain(..) {
            let r_end = r.base.saturating_add(r.data.len() as u32);
            if u_end <= r.base || region_vaddr >= r_end {
                updated.push(r);
            } else if region_vaddr > r.base && u_end >= r_end {
                // Trim tail (exact `LoadCRO` `Fix()` tail unmap case!)
                let keep = (region_vaddr - r.base) as usize;
                let mut trimmed = r;
                trimmed.data.truncate(keep);
                updated.push(trimmed);
            }
            // Otherwise fully unmapped
        }
        self.mapped_regions = updated;
        self.rebuild_page_table();
        self.invalidate_code();
    }

    pub fn query_mapped_region(&self, addr: u32) -> Option<(u32, u32)> {
        for r in &self.mapped_regions {
            if addr >= r.base && (addr - r.base) < r.data.len() as u32 {
                return Some((r.base, r.data.len() as u32));
            }
        }
        None
    }

    #[inline(always)]
    fn resolve_slice(&self, addr: u32) -> Option<(&[u8], usize)> {
        if addr >= CODE_BASE && (addr - CODE_BASE) < self.code.len() as u32 {
            return Some((&self.code, (addr - CODE_BASE) as usize));
        }
        if !self.mapped_regions.is_empty() && addr < HEAP_BASE {
            for r in &self.mapped_regions {
                if addr >= r.base && (addr - r.base) < r.data.len() as u32 {
                    return Some((&r.data, (addr - r.base) as usize));
                }
            }
        }
        if addr >= HEAP_BASE && (addr - HEAP_BASE) < self.heap.len() as u32 {
            return Some((&self.heap, (addr - HEAP_BASE) as usize));
        }
        if addr >= MAP_BASE && (addr - MAP_BASE) < self.map_area.len() as u32 {
            return Some((&self.map_area, (addr - MAP_BASE) as usize));
        }
        if addr >= STACK_BASE && addr < STACK_TOP {
            return Some((&self.stack, (addr - STACK_BASE) as usize));
        }
        if addr >= self.hid_vaddr && (addr - self.hid_vaddr) < self.hid_shmem.len() as u32 {
            return Some((&self.hid_shmem, (addr - self.hid_vaddr) as usize));
        }
        if addr >= self.gsp_vaddr && (addr - self.gsp_vaddr) < self.gsp_shmem.len() as u32 {
            return Some((&self.gsp_shmem, (addr - self.gsp_vaddr) as usize));
        }
        if addr >= HID_SHMEM_BASE && (addr - HID_SHMEM_BASE) < self.hid_shmem.len() as u32 {
            return Some((&self.hid_shmem, (addr - HID_SHMEM_BASE) as usize));
        }
        if addr >= GSP_SHMEM_BASE && (addr - GSP_SHMEM_BASE) < self.gsp_shmem.len() as u32 {
            return Some((&self.gsp_shmem, (addr - GSP_SHMEM_BASE) as usize));
        }
        if addr >= LINEAR_HEAP_BASE && (addr - LINEAR_HEAP_BASE) < self.linear_heap.len() as u32 {
            return Some((&self.linear_heap, (addr - LINEAR_HEAP_BASE) as usize));
        }
        if addr >= self.shared_font_vaddr
            && (addr - self.shared_font_vaddr) < self.shared_font.len() as u32
        {
            return Some((&self.shared_font, (addr - self.shared_font_vaddr) as usize));
        }
        if addr >= SHARED_FONT_BASE && (addr - SHARED_FONT_BASE) < self.shared_font.len() as u32 {
            return Some((&self.shared_font, (addr - SHARED_FONT_BASE) as usize));
        }
        if addr >= VRAM_BASE && (addr - VRAM_BASE) < self.vram.len() as u32 {
            return Some((&self.vram, (addr - VRAM_BASE) as usize));
        }
        if addr >= DSP_RAM_BASE && (addr - DSP_RAM_BASE) < self.dsp_ram.len() as u32 {
            return Some((&self.dsp_ram, (addr - DSP_RAM_BASE) as usize));
        }
        if addr >= SHARED_PAGE_BASE && (addr - SHARED_PAGE_BASE) < self.shared_page.len() as u32 {
            return Some((&self.shared_page, (addr - SHARED_PAGE_BASE) as usize));
        }
        if addr >= TLS_BASE && (addr - TLS_BASE) < self.tls.len() as u32 {
            return Some((&self.tls, (addr - TLS_BASE) as usize));
        }
        None
    }

    #[inline(always)]
    fn resolve_slice_mut(&mut self, addr: u32) -> Option<(&mut [u8], usize)> {
        if addr >= CODE_BASE && (addr - CODE_BASE) < self.code.len() as u32 {
            return Some((&mut self.code, (addr - CODE_BASE) as usize));
        }
        if !self.mapped_regions.is_empty() && addr < HEAP_BASE {
            for r in &mut self.mapped_regions {
                if addr >= r.base && (addr - r.base) < r.data.len() as u32 {
                    let off = (addr - r.base) as usize;
                    return Some((&mut r.data, off));
                }
            }
        }
        if addr >= HEAP_BASE && (addr - HEAP_BASE) < self.heap.len() as u32 {
            return Some((&mut self.heap, (addr - HEAP_BASE) as usize));
        }
        if addr >= MAP_BASE && (addr - MAP_BASE) < self.map_area.len() as u32 {
            return Some((&mut self.map_area, (addr - MAP_BASE) as usize));
        }
        if addr >= STACK_BASE && addr < STACK_TOP {
            return Some((&mut self.stack, (addr - STACK_BASE) as usize));
        }
        if addr >= self.hid_vaddr && (addr - self.hid_vaddr) < self.hid_shmem.len() as u32 {
            return Some((&mut self.hid_shmem, (addr - self.hid_vaddr) as usize));
        }
        if addr >= self.gsp_vaddr && (addr - self.gsp_vaddr) < self.gsp_shmem.len() as u32 {
            return Some((&mut self.gsp_shmem, (addr - self.gsp_vaddr) as usize));
        }
        if addr >= HID_SHMEM_BASE && (addr - HID_SHMEM_BASE) < self.hid_shmem.len() as u32 {
            return Some((&mut self.hid_shmem, (addr - HID_SHMEM_BASE) as usize));
        }
        if addr >= GSP_SHMEM_BASE && (addr - GSP_SHMEM_BASE) < self.gsp_shmem.len() as u32 {
            return Some((&mut self.gsp_shmem, (addr - GSP_SHMEM_BASE) as usize));
        }
        if addr >= LINEAR_HEAP_BASE && (addr - LINEAR_HEAP_BASE) < self.linear_heap.len() as u32 {
            return Some((&mut self.linear_heap, (addr - LINEAR_HEAP_BASE) as usize));
        }
        if addr >= self.shared_font_vaddr
            && (addr - self.shared_font_vaddr) < self.shared_font.len() as u32
        {
            return Some((&mut self.shared_font, (addr - self.shared_font_vaddr) as usize));
        }
        if addr >= SHARED_FONT_BASE && (addr - SHARED_FONT_BASE) < self.shared_font.len() as u32 {
            return Some((&mut self.shared_font, (addr - SHARED_FONT_BASE) as usize));
        }
        if addr >= VRAM_BASE && (addr - VRAM_BASE) < self.vram.len() as u32 {
            return Some((&mut self.vram, (addr - VRAM_BASE) as usize));
        }
        if addr >= DSP_RAM_BASE && (addr - DSP_RAM_BASE) < self.dsp_ram.len() as u32 {
            return Some((&mut self.dsp_ram, (addr - DSP_RAM_BASE) as usize));
        }
        if addr >= SHARED_PAGE_BASE && (addr - SHARED_PAGE_BASE) < self.shared_page.len() as u32 {
            return Some((&mut self.shared_page, (addr - SHARED_PAGE_BASE) as usize));
        }
        if addr >= TLS_BASE && (addr - TLS_BASE) < self.tls.len() as u32 {
            return Some((&mut self.tls, (addr - TLS_BASE) as usize));
        }
        None
    }

    #[inline(always)]
    pub fn slice_at(&self, addr: u32) -> Option<&[u8]> {
        self.resolve_slice(addr).map(|(s, off)| &s[off..])
    }

    #[inline(always)]
    pub fn slice_at_mut(&mut self, addr: u32) -> Option<&mut [u8]> {
        self.resolve_slice_mut(addr).map(|(s, off)| &mut s[off..])
    }

    #[inline(always)]
    pub fn read8(&mut self, addr: u32) -> u8 {
        let page = (addr >> 12) as usize;
        if page < FASTMEM_PAGES {
            let ptr = unsafe { *self.page_table.get_unchecked(page) };
            if !ptr.is_null() {
                return unsafe { *ptr.add((addr & 0xFFF) as usize) };
            }
        }
        if let Some((s, off)) = self.resolve_slice(addr) {
            s[off]
        } else {
            self.unmapped_reads += 1;
            self.last_unmapped_read = addr;
            0
        }
    }

    #[inline(always)]
    pub fn read16(&mut self, addr: u32) -> u16 {
        let page = (addr >> 12) as usize;
        let off = (addr & 0xFFF) as usize;
        if page < FASTMEM_PAGES && off <= 0xFFE {
            let ptr = unsafe { *self.page_table.get_unchecked(page) };
            if !ptr.is_null() {
                return unsafe { std::ptr::read_unaligned(ptr.add(off) as *const u16) }.to_le();
            }
        }
        if let Some((s, off)) = self.resolve_slice(addr) {
            if off + 2 <= s.len() {
                return u16::from_le_bytes([s[off], s[off + 1]]);
            }
        }
        self.unmapped_reads += 1;
        self.last_unmapped_read = addr;
        0
    }

    #[inline(always)]
    pub fn read32(&mut self, addr: u32) -> u32 {
        let page = (addr >> 12) as usize;
        let off = (addr & 0xFFF) as usize;
        if page < FASTMEM_PAGES && off <= 0xFFC {
            let ptr = unsafe { *self.page_table.get_unchecked(page) };
            if !ptr.is_null() {
                return unsafe { std::ptr::read_unaligned(ptr.add(off) as *const u32) }.to_le();
            }
        }
        if let Some((s, off)) = self.resolve_slice(addr) {
            if off + 4 <= s.len() {
                return u32::from_le_bytes([s[off], s[off + 1], s[off + 2], s[off + 3]]);
            }
        }
        self.unmapped_reads += 1;
        self.last_unmapped_read = addr;
        0
    }

    #[inline(always)]
    pub fn write8(&mut self, addr: u32, val: u8) {
        let page = (addr >> 12) as usize;
        if page < FASTMEM_PAGES {
            let ptr = unsafe { *self.page_table.get_unchecked(page) };
            if !ptr.is_null() {
                unsafe { *ptr.add((addr & 0xFFF) as usize) = val };
                return;
            }
        }
        if let Some((s, off)) = self.resolve_slice_mut(addr) {
            s[off] = val;
        } else {
            self.unmapped_writes += 1;
            self.last_unmapped_write = addr;
        }
    }

    #[inline(always)]
    pub fn write16(&mut self, addr: u32, val: u16) {
        let page = (addr >> 12) as usize;
        let off = (addr & 0xFFF) as usize;
        if page < FASTMEM_PAGES && off <= 0xFFE {
            let ptr = unsafe { *self.page_table.get_unchecked(page) };
            if !ptr.is_null() {
                unsafe { std::ptr::write_unaligned(ptr.add(off) as *mut u16, val.to_le()) };
                return;
            }
        }
        if let Some((s, off)) = self.resolve_slice_mut(addr) {
            if off + 2 <= s.len() {
                let b = val.to_le_bytes();
                s[off] = b[0];
                s[off + 1] = b[1];
                return;
            }
        }
        self.unmapped_writes += 1;
        self.last_unmapped_write = addr;
    }

    #[inline(always)]
    pub fn write32(&mut self, addr: u32, val: u32) {
        let page = (addr >> 12) as usize;
        let off = (addr & 0xFFF) as usize;
        if page < FASTMEM_PAGES && off <= 0xFFC {
            let ptr = unsafe { *self.page_table.get_unchecked(page) };
            if !ptr.is_null() {
                unsafe { std::ptr::write_unaligned(ptr.add(off) as *mut u32, val.to_le()) };
                return;
            }
        }
        if let Some((s, off)) = self.resolve_slice_mut(addr) {
            if off + 4 <= s.len() {
                let b = val.to_le_bytes();
                s[off..off + 4].copy_from_slice(&b);
                return;
            }
        }
        self.unmapped_writes += 1;
        self.last_unmapped_write = addr;
    }

    /// Map a physical GPU address (`0x1800_0000` VRAM, `0x2000_0000` FCRAM) to a virtual address.
    pub fn phys_to_virt(paddr: u32) -> u32 {
        if (0x1800_0000..0x1860_0000).contains(&paddr) {
            VRAM_BASE + (paddr - 0x1800_0000)
        } else if (0x2000_0000..0x2800_0000).contains(&paddr) {
            LINEAR_HEAP_BASE + (paddr - 0x2000_0000)
        } else {
            paddr
        }
    }

    pub fn copy_bytes(&mut self, dst: u32, src: u32, len: usize) {
        let clamped = len.min(32 * 1024 * 1024);
        let mut done = 0usize;
        while done < clamped {
            let s_addr = src.wrapping_add(done as u32);
            let d_addr = dst.wrapping_add(done as u32);
            let sp = (s_addr >> 12) as usize;
            let dp = (d_addr >> 12) as usize;
            let so = (s_addr & 0xFFF) as usize;
            let do_ = (d_addr & 0xFFF) as usize;
            if sp < FASTMEM_PAGES && dp < FASTMEM_PAGES {
                let sptr = unsafe { *self.page_table.get_unchecked(sp) };
                let dptr = unsafe { *self.page_table.get_unchecked(dp) };
                if !sptr.is_null() && !dptr.is_null() {
                    let chunk = (clamped - done).min(0x1000 - so).min(0x1000 - do_);
                    unsafe {
                        std::ptr::copy(sptr.add(so), dptr.add(do_), chunk);
                    }
                    done += chunk;
                    continue;
                }
            }
            let b = self.read8(s_addr);
            self.write8(d_addr, b);
            done += 1;
        }
    }

    pub fn write_bytes(&mut self, dst: u32, src: &[u8]) {
        let mut done = 0usize;
        let len = src.len();
        while done < len {
            let d_addr = dst.wrapping_add(done as u32);
            let dp = (d_addr >> 12) as usize;
            let do_ = (d_addr & 0xFFF) as usize;
            if dp < FASTMEM_PAGES {
                let dptr = unsafe { *self.page_table.get_unchecked(dp) };
                if !dptr.is_null() {
                    let chunk = (len - done).min(0x1000 - do_);
                    unsafe {
                        std::ptr::copy_nonoverlapping(src.as_ptr().add(done), dptr.add(do_), chunk);
                    }
                    done += chunk;
                    continue;
                }
            }
            self.write8(d_addr, src[done]);
            done += 1;
        }
    }

    pub fn read_bytes(&mut self, src: u32, len: usize) -> Vec<u8> {
        let clamped = len.min(32 * 1024 * 1024);
        let mut out = vec![0u8; clamped];
        let mut done = 0usize;
        while done < clamped {
            let s_addr = src.wrapping_add(done as u32);
            let sp = (s_addr >> 12) as usize;
            let so = (s_addr & 0xFFF) as usize;
            if sp < FASTMEM_PAGES {
                let sptr = unsafe { *self.page_table.get_unchecked(sp) };
                if !sptr.is_null() {
                    let chunk = (clamped - done).min(0x1000 - so);
                    unsafe {
                        std::ptr::copy_nonoverlapping(sptr.add(so), out.as_mut_ptr().add(done), chunk);
                    }
                    done += chunk;
                    continue;
                }
            }
            out[done] = self.read8(s_addr);
            done += 1;
        }
        out
    }

    pub fn read_utf16le_str(&mut self, addr: u32, byte_len: usize) -> String {
        let raw = self.read_bytes(addr, byte_len);
        let units: Vec<u16> = raw
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&u| u != 0)
            .collect();
        String::from_utf16_lossy(&units)
    }

    pub fn read_cstr(&mut self, addr: u32, max_len: usize) -> String {
        let mut bytes = Vec::with_capacity(max_len.min(64));
        for i in 0..max_len {
            let b = self.read8(addr.wrapping_add(i as u32));
            if b == 0 {
                break;
            }
            bytes.push(b);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl Default for Memory3ds {
    fn default() -> Self {
        Self::new()
    }
}
