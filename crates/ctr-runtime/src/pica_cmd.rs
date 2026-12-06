//! Pure-Rust PICA200 GPU Command Processor, Vertex Shader VM & Software Rasterizer (`calamansi-3ds-rs`).
//!
//! Pure-Rust PICA200 command processor, vertex/geometry shader VM, software rasterizer,
//! and Vulkan 1.1 bridge:
//! - Processes PICA200 command lists (`GX cmd 0x01`) + nested subroutine command buffers (`0x23C`/`0x23D`)
//! - Unpacks Float24/Float32 uniforms, default attributes, shader bytecode, and swizzle tables
//! - Executes the full PICA200 vertex shader instruction set (`ADD`, `MUL`, `MAD`, `MADI`, `DP3`, `DP4`,
//!   `DPH`, `RCP`, `RSQ`, `MAX`, `MIN`, `FLR`, `SGE`, `SLT`, `MOV`, `MOVA`, `CMP`, `EX2`, `LG2`,
//!   `IFU`, `IFC`, `CALL`, `CALLU`, `CALLC`, `JMPC`, `JMPU`, `LOOP`, `BREAK`, `END`)
//! - Rasterizes Triangles/Strips/Fans with perspective-correct color & UV interpolation
//! - Samples all 14 PICA200 Morton-tiled texture formats (including ETC1 and ETC1A4!)
//! - Evaluates the 6-stage TEV combiner, alpha test, depth test, and alpha blending
//! - Executes `MemoryFill` (`0x02`), `DisplayTransfer` (`0x03`), and `TextureCopy` (`0x04`).

use crate::hos::{
    GxWorkItem, PendingDisplayTransfer, PendingMemoryFill, PendingPicaCmdList, PendingTextureCopy,
};
use crate::mem::Memory3ds;
use crate::vk3x::{
    VkDrawBatch, VkPicaUbo, VkPicaVertex, VkPipelineKey, VulkanPicaBackend,
};
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

const MORTON_X: [u32; 8] = [0, 1, 4, 5, 16, 17, 20, 21];
const MORTON_Y: [u32; 8] = [0, 2, 8, 10, 32, 34, 40, 42];

const ETC1_MODIFIER_TABLE: [[i32; 2]; 8] = [
    [2, 8],
    [5, 17],
    [9, 29],
    [13, 42],
    [18, 60],
    [24, 80],
    [33, 106],
    [47, 183],
];

#[inline]
fn morton_interleave(x: u32, y: u32) -> u32 {
    MORTON_X[(x & 7) as usize] | MORTON_Y[(y & 7) as usize]
}

#[inline]
fn morton_offset(x: u32, y: u32, width: u32, bpp: u32) -> u32 {
    let coarse_x = x & !7;
    let coarse_y = y & !7;
    ((coarse_y * width) + (coarse_x * 8) + morton_interleave(x, y)) * bpp
}

/// Convert PICA200 24-bit float (`1 sign, 7 exp, 16 mantissa`) to IEEE-754 `f32`.
#[inline]
pub fn f24_to_f32(raw: u32) -> f32 {
    let hex = raw & 0x00FF_FFFF;
    let sign = (hex >> 23) << 31;
    let exp = ((hex >> 16) & 0x7F) as i32;
    let mant = hex & 0xFFFF;
    if exp == 0 && mant == 0 {
        return f32::from_bits(sign);
    }
    if exp == 0 {
        let mut e = 64i32;
        let mut m = mant;
        while (m & 0x10000) == 0 {
            e -= 1;
            m <<= 1;
        }
        m &= 0xFFFF;
        return f32::from_bits(sign | ((e as u32) << 23) | (m << 7));
    }
    if exp == 0x7F {
        return f32::from_bits(sign | (0xFF << 23) | (mant << 7));
    }
    f32::from_bits(sign | (((exp + 64) as u32) << 23) | (mant << 7))
}

#[inline(always)]
fn pica_mul(a: f32, b: f32) -> f32 {
    let r = a * b;
    if r.is_nan() && !a.is_nan() && !b.is_nan() {
        0.0
    } else {
        r
    }
}

#[cold]
#[inline(never)]
fn pica_mul4_slow(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        pica_mul(a[0], b[0]),
        pica_mul(a[1], b[1]),
        pica_mul(a[2], b[2]),
        pica_mul(a[3], b[3]),
    ]
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn pica_mul4(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    unsafe {
        use std::arch::aarch64::*;
        let va = vld1q_f32(a.as_ptr());
        let vb = vld1q_f32(b.as_ptr());
        let prod = vmulq_f32(va, vb);
        if vminvq_u32(vceqq_f32(prod, prod)) == 0 {
            return pica_mul4_slow(a, b);
        }
        let mut out = [0.0f32; 4];
        vst1q_f32(out.as_mut_ptr(), prod);
        out
    }
}

#[cfg(not(target_arch = "aarch64"))]
#[inline(always)]
fn pica_mul4(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let r = [a[0] * b[0], a[1] * b[1], a[2] * b[2], a[3] * b[3]];
    if (r[0] + r[1] + r[2] + r[3]).is_nan() {
        pica_mul4_slow(a, b)
    } else {
        r
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn pica_mad4(a: [f32; 4], b: [f32; 4], c: [f32; 4]) -> [f32; 4] {
    unsafe {
        use std::arch::aarch64::*;
        let va = vld1q_f32(a.as_ptr());
        let vb = vld1q_f32(b.as_ptr());
        let prod = vmulq_f32(va, vb);
        if vminvq_u32(vceqq_f32(prod, prod)) == 0 {
            let p = pica_mul4_slow(a, b);
            return [p[0] + c[0], p[1] + c[1], p[2] + c[2], p[3] + c[3]];
        }
        let vc = vld1q_f32(c.as_ptr());
        let sum = vaddq_f32(prod, vc);
        let mut out = [0.0f32; 4];
        vst1q_f32(out.as_mut_ptr(), sum);
        out
    }
}

#[cfg(not(target_arch = "aarch64"))]
#[inline(always)]
fn pica_mad4(a: [f32; 4], b: [f32; 4], c: [f32; 4]) -> [f32; 4] {
    let p = pica_mul4(a, b);
    [p[0] + c[0], p[1] + c[1], p[2] + c[2], p[3] + c[3]]
}

/// Pre-decoded PICA200 vertex shader instruction (avoids per-vertex bitfield decoding & swizzle lookup).
#[derive(Clone, Copy, Default)]
struct DecodedVsInsn {
    op: u8,
    dest: u8,
    dmask: u8,
    idx_mode: u8,
    s1: u8,
    s2: u8,
    s3: u8,
    sw1: u8,
    sw2: u8,
    sw3: u8,
    flags: u8, // bit0=neg1, bit1=neg2, bit2=neg3, bit3=is_madi, bit4=is_inv
    raw: u32,
}

#[derive(Debug, Clone, Default)]
struct PackedQueue {
    buf: [u32; 4],
    idx: usize,
}

impl PackedQueue {
    fn reset(&mut self) {
        self.idx = 0;
    }

    fn push(&mut self, word: u32, is_f32: bool) -> Option<[f32; 4]> {
        self.buf[self.idx] = word;
        self.idx += 1;
        let needed = if is_f32 { 4 } else { 3 };
        if self.idx >= needed {
            self.idx = 0;
            if is_f32 {
                Some([
                    f32::from_bits(self.buf[3]),
                    f32::from_bits(self.buf[2]),
                    f32::from_bits(self.buf[1]),
                    f32::from_bits(self.buf[0]),
                ])
            } else {
                let x = self.buf[2] & 0x00FF_FFFF;
                let y = ((self.buf[1] & 0xFFFF) << 8) | ((self.buf[2] >> 24) & 0xFF);
                let z = ((self.buf[0] & 0xFF) << 16) | ((self.buf[1] >> 16) & 0xFFFF);
                let w = self.buf[0] >> 8;
                Some([f24_to_f32(x), f24_to_f32(y), f24_to_f32(z), f24_to_f32(w)])
            }
        } else {
            None
        }
    }
}

#[derive(Clone)]
struct CachedTexture {
    fingerprint: u64,
    rgba: Arc<Vec<u8>>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct OutputVertex {
    pub pos: [f32; 4],
    pub color: [f32; 4],
    pub tc0: [f32; 2],
    pub tc0_w: f32,
    pub tc1: [f32; 2],
    pub tc2: [f32; 2],
}

pub struct Pica200 {
    pub regs: [u32; 0x400],
    pub cmd_lists_processed: u64,
    pub draw_calls: u64,
    pub triangles_drawn: u64,
    pub display_transfers: u64,
    pub mem_fills: u64,
    pub vs_program: Vec<u32>,
    pub vs_swizzle: Vec<u32>,
    pub vs_uniform_f: [[f32; 4]; 96],
    pub gs_program: Vec<u32>,
    pub gs_swizzle: Vec<u32>,
    pub gs_uniform_f: [[f32; 4]; 96],
    pub vs_default_attrs: [[f32; 4]; 16],
    pub debug_draws: bool,
    /// Calamansi critical fix: skip full-screen bloom/blur composite draws (FE Fates / Echoes).
    pub disable_game_post_fx: bool,
    pub post_fx_skipped_draws: u64,
    /// Virtual address intervals `[start, end)` flagged as downscaled bloom/blur render targets.
    post_fx_regions: Vec<(u32, u32)>,
    vs_uniform_queue: PackedQueue,
    gs_uniform_queue: PackedQueue,
    default_attr_queue: PackedQueue,
    imm_input_attrs: [[f32; 4]; 16],
    imm_cur_attr: usize,
    imm_prim_buf: [OutputVertex; 2],
    imm_prim_idx: usize,
    imm_strip_ready: bool,
    tex_cache: HashMap<(u32, u32, u32, u32), CachedTexture>,
    vs_decoded: Vec<DecodedVsInsn>,
    vs_dirty: bool,
    vs_slot_tag: Vec<u32>,
    vs_slot_val: Vec<u32>,
    vs_slot_gen: u32,
    vk_verts_buf: Vec<VkPicaVertex>,
    dt_scratch: Vec<u8>,
    pub stereo_mode: u8,
    right_eye_fbs: Vec<u32>,
    left_eye_fbs: Vec<u32>,
    pub top_lcd_fbs: Vec<u32>,
    pub bottom_lcd_fbs: Vec<u32>,
    pub gpu_display_used: [bool; 2],
    pub linear_filter: bool,
    vk_requested: bool,
    vk_custom_driver: Option<PathBuf>,
    vk_cache_dir: PathBuf,
    vk: Option<VulkanPicaBackend>,
    vk_status_note: String,
}

impl Pica200 {
    pub fn new() -> Self {
        let mut regs = [0u32; 0x400];
        regs[0x0034] = 1; // irq_autostop
        Self {
            regs,
            cmd_lists_processed: 0,
            draw_calls: 0,
            triangles_drawn: 0,
            display_transfers: 0,
            mem_fills: 0,
            vs_program: vec![0u32; 4096],
            vs_swizzle: vec![0u32; 4096],
            vs_uniform_f: [[0.0; 4]; 96],
            gs_program: vec![0u32; 4096],
            gs_swizzle: vec![0u32; 4096],
            gs_uniform_f: [[0.0; 4]; 96],
            vs_default_attrs: [[0.0, 0.0, 0.0, 1.0]; 16],
            debug_draws: false,
            disable_game_post_fx: false,
            post_fx_skipped_draws: 0,
            post_fx_regions: Vec::new(),
            vs_uniform_queue: PackedQueue::default(),
            gs_uniform_queue: PackedQueue::default(),
            default_attr_queue: PackedQueue::default(),
            imm_input_attrs: [[0.0, 0.0, 0.0, 1.0]; 16],
            imm_cur_attr: 0,
            imm_prim_buf: [OutputVertex::default(); 2],
            imm_prim_idx: 0,
            imm_strip_ready: false,
            tex_cache: HashMap::new(),
            vs_decoded: Vec::new(),
            vs_dirty: true,
            vs_slot_tag: vec![0u32; 16_384],
            vs_slot_val: vec![0u32; 16_384],
            vs_slot_gen: 1,
            vk_verts_buf: Vec::with_capacity(4096),
            dt_scratch: Vec::new(),
            stereo_mode: 0,
            right_eye_fbs: Vec::new(),
            left_eye_fbs: Vec::new(),
            top_lcd_fbs: Vec::new(),
            bottom_lcd_fbs: Vec::new(),
            gpu_display_used: [false; 2],
            linear_filter: true,
            vk_requested: false,
            vk_custom_driver: None,
            vk_cache_dir: std::env::temp_dir().join("calamansi_vk_cache"),
            vk: None,
            vk_status_note: "Software (CPU)".to_owned(),
        }
    }

    pub fn configure_graphics_backend(
        &mut self,
        api: &str,
        custom_driver: Option<&Path>,
        cache_dir: &Path,
    ) {
        let want_vk = !api.eq_ignore_ascii_case("software");
        let new_drv = custom_driver.map(|p| p.to_path_buf());
        if want_vk == self.vk_requested
            && new_drv == self.vk_custom_driver
            && cache_dir == self.vk_cache_dir.as_path()
            && (self.vk.is_some() || !want_vk)
        {
            return;
        }
        self.vk_requested = want_vk;
        self.vk_custom_driver = new_drv;
        self.vk_cache_dir = cache_dir.to_path_buf();
        self.vk = None;
        if !want_vk {
            self.vk_status_note = "Software (CPU)".to_owned();
            return;
        }
        match VulkanPicaBackend::try_init(self.vk_custom_driver.as_deref(), &self.vk_cache_dir) {
            Ok(backend) => {
                self.vk_status_note = backend.display_label();
                self.vk = Some(backend);
            }
            Err(err) => {
                self.vk_status_note = format!("Software fallback ({err})");
            }
        }
    }

    pub fn active_backend_label(&self) -> String {
        if let Some(ref vk) = self.vk {
            vk.display_label()
        } else {
            self.vk_status_note.clone()
        }
    }

    pub fn is_vulkan_active(&self) -> bool {
        self.vk.is_some()
    }

    pub fn tick_frame(&mut self) {
        if !self.disable_game_post_fx {
            self.post_fx_regions.clear();
        }
    }

    pub fn register_lcd_framebuffer(&mut self, screen_id: usize, vaddr: u32) {
        if vaddr == 0 {
            return;
        }
        let list = if screen_id == 0 {
            &mut self.top_lcd_fbs
        } else {
            &mut self.bottom_lcd_fbs
        };
        if !list.contains(&vaddr) {
            if list.len() >= 6 {
                list.remove(0);
            }
            list.push(vaddr);
        }
    }

    pub fn vk_mut(&mut self) -> Option<&mut VulkanPicaBackend> {
        self.vk.as_mut()
    }

    pub fn vk_ref(&self) -> Option<&VulkanPicaBackend> {
        self.vk.as_ref()
    }

    pub fn register_eye_framebuffers(&mut self, left_vaddr: u32, right_vaddr: u32) {
        if left_vaddr != 0 && !self.left_eye_fbs.contains(&left_vaddr) {
            if self.left_eye_fbs.len() >= 8 {
                self.left_eye_fbs.remove(0);
            }
            self.left_eye_fbs.push(left_vaddr);
            self.right_eye_fbs.retain(|&a| a != left_vaddr);
        }
        if right_vaddr != 0
            && right_vaddr != left_vaddr
            && !self.left_eye_fbs.contains(&right_vaddr)
            && !self.right_eye_fbs.contains(&right_vaddr)
        {
            if self.right_eye_fbs.len() >= 8 {
                self.right_eye_fbs.remove(0);
            }
            self.right_eye_fbs.push(right_vaddr);
        }
    }

    fn ensure_vs_decoded(&mut self) {
        if !self.vs_dirty && self.vs_decoded.len() == self.vs_program.len() {
            return;
        }
        self.vs_decoded.clear();
        self.vs_decoded.reserve(self.vs_program.len());
        for &instr in &self.vs_program {
            let op = (instr >> 26) as u8;
            if op >= 0x30 {
                let is_madi = op < 0x38;
                let sw = self.vs_swizzle[(instr & 0x1F) as usize];
                let (s1, s2, s3) = if is_madi {
                    (((instr >> 17) & 0x1F) as u8, ((instr >> 12) & 0x1F) as u8, ((instr >> 5) & 0x7F) as u8)
                } else {
                    (((instr >> 17) & 0x1F) as u8, ((instr >> 10) & 0x7F) as u8, ((instr >> 5) & 0x1F) as u8)
                };
                let sw1 = ((sw >> 5) & 0xFF) as u8;
                let sw2 = ((sw >> 14) & 0xFF) as u8;
                let sw3 = ((sw >> 23) & 0xFF) as u8;
                let neg1 = ((sw >> 4) & 1) as u8;
                let neg2 = ((sw >> 13) & 1) as u8;
                let neg3 = ((sw >> 22) & 1) as u8;
                let flags = neg1
                    | (neg2 << 1)
                    | (neg3 << 2)
                    | (u8::from(is_madi) << 3)
                    | (u8::from(sw1 == 0x1B && neg1 == 0) << 5)
                    | (u8::from(sw2 == 0x1B && neg2 == 0) << 6)
                    | (u8::from(sw3 == 0x1B && neg3 == 0) << 7);
                let raw_dest = ((instr >> 24) & 0x1F) as u8;
                let dest = if raw_dest < 0x10 { raw_dest + 32 } else { raw_dest };
                let idx_mode = ((instr >> 22) & 3) as u8;
                self.vs_decoded.push(DecodedVsInsn {
                    op: if idx_mode == 0 { 0x31 } else { 0x30 },
                    dest,
                    dmask: (sw & 0xF) as u8,
                    idx_mode,
                    s1,
                    s2,
                    s3,
                    sw1,
                    sw2,
                    sw3,
                    flags,
                    raw: instr,
                });
            } else {
                let sw = self.vs_swizzle[(instr & 0x7F) as usize];
                let is_inv = matches!(op, 0x18..=0x1B);
                let (s1, s2) = if is_inv {
                    (((instr >> 14) & 0x1F) as u8, ((instr >> 7) & 0x7F) as u8)
                } else {
                    (((instr >> 12) & 0x7F) as u8, ((instr >> 7) & 0x1F) as u8)
                };
                let sw1 = ((sw >> 5) & 0xFF) as u8;
                let sw2 = ((sw >> 14) & 0xFF) as u8;
                let neg1 = ((sw >> 4) & 1) as u8;
                let neg2 = ((sw >> 13) & 1) as u8;
                let flags = neg1
                    | (neg2 << 1)
                    | (u8::from(is_inv) << 4)
                    | (u8::from(sw1 == 0x1B && neg1 == 0) << 5)
                    | (u8::from(sw2 == 0x1B && neg2 == 0) << 6);
                let raw_dest = ((instr >> 21) & 0x1F) as u8;
                let dest = if raw_dest < 0x10 { raw_dest + 32 } else { raw_dest };
                self.vs_decoded.push(DecodedVsInsn {
                    op,
                    dest,
                    dmask: (sw & 0xF) as u8,
                    idx_mode: ((instr >> 19) & 3) as u8,
                    s1,
                    s2,
                    s3: 0,
                    sw1,
                    sw2,
                    sw3: 0,
                    flags,
                    raw: instr,
                });
            }
        }
        self.vs_dirty = false;
    }

    fn post_fx_intersects(&self, start: u32, end: u32) -> bool {
        self.post_fx_regions
            .iter()
            .any(|&(a, b)| start < b && end > a)
    }

    fn post_fx_contains(&self, addr: u32) -> bool {
        self.post_fx_regions
            .iter()
            .any(|&(a, b)| addr >= a && addr < b)
    }

    fn post_fx_add(&mut self, start: u32, end: u32) {
        if end <= start {
            return;
        }
        self.post_fx_erase(start, end);
        if self.post_fx_regions.len() >= 64 {
            self.post_fx_regions.remove(0);
        }
        self.post_fx_regions.push((start, end));
    }

    fn post_fx_erase(&mut self, start: u32, end: u32) {
        if end <= start {
            return;
        }
        self.post_fx_regions.retain(|&(a, b)| !(start < b && end > a));
    }

    /// Detect full-screen post-FX composite draws (`disable_game_post_fx`):
    /// skips full-screen 6-vertex quads sampling both the active color framebuffer and a
    /// downscaled bloom/blur target (fixes ghostly bloom/blur in Fire Emblem Fates & Echoes).
    fn is_post_fx_composite_draw(&self, num_verts: usize, color_vaddr: u32) -> bool {
        if !self.disable_game_post_fx || self.post_fx_regions.is_empty() || num_verts != 6 {
            return false;
        }
        if self.post_fx_contains(color_vaddr) {
            return false;
        }
        let tex_cfg = self.regs[0x080];
        let mut framebuffer_units = 0u32;
        let mut effect_units = 0u32;
        for unit in 0..3usize {
            if ((tex_cfg >> unit) & 1) == 0 {
                continue;
            }
            let Some(td) = self.tex_unit_desc(unit) else {
                continue;
            };
            if td.vaddr == color_vaddr {
                framebuffer_units |= 1u32 << unit;
            } else if self.post_fx_contains(td.vaddr) {
                effect_units |= 1u32 << unit;
            }
        }
        if framebuffer_units == 0 || effect_units == 0 {
            return false;
        }
        // Verify TEV stages reference at least one framebuffer unit and one effect unit
        const STAGE_BASES: [usize; 6] = [0x0C0, 0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8];
        let mut used_textures = 0u32;
        for &b in &STAGE_BASES {
            let src = self.regs[b];
            for shift in [0, 4, 8, 16, 20, 24] {
                match (src >> shift) & 0xF {
                    3 => used_textures |= 1 << 0,
                    4 => used_textures |= 1 << 1,
                    5 => used_textures |= 1 << 2,
                    _ => {}
                }
            }
        }
        (used_textures & framebuffer_units) != 0 && (used_textures & effect_units) != 0
    }

    pub fn execute_work(&mut self, item: GxWorkItem, mem: &mut Memory3ds) {
        match item {
            GxWorkItem::ProcessCmdList(cmd) => self.process_command_list(cmd, mem, 0),
            GxWorkItem::MemoryFill(fill) => self.execute_memory_fill(fill, mem),
            GxWorkItem::DisplayTransfer(dt) => self.execute_display_transfer(dt, mem),
            GxWorkItem::TextureCopy(tc) => self.execute_texture_copy(tc, mem),
        }
    }

    fn process_command_list(&mut self, cmd: PendingPicaCmdList, mem: &mut Memory3ds, depth: u32) {
        if depth > 4 || cmd.addr == 0 || cmd.size < 8 {
            return;
        }
        self.cmd_lists_processed = self.cmd_lists_processed.wrapping_add(1);
        let mut cursor = cmd.addr;
        let end = cmd.addr.wrapping_add(cmd.size.min(4 * 1024 * 1024));
        let mut safety = 0usize;

        while cursor + 8 <= end && safety < 65_536 {
            safety += 1;
            let first_param = mem.read32(cursor);
            let header = mem.read32(cursor + 4);
            cursor = cursor.wrapping_add(8);

            let cmd_id = (header & 0xFFFF) as usize;
            let mask_bits = (header >> 16) & 0xF;
            let extra_len = ((header >> 20) & 0xFF) as usize;
            let group_inc = (header >> 31) != 0;

            let mut write_mask = 0u32;
            if (mask_bits & 1) != 0 { write_mask |= 0x0000_00FF; }
            if (mask_bits & 2) != 0 { write_mask |= 0x0000_FF00; }
            if (mask_bits & 4) != 0 { write_mask |= 0x00FF_0000; }
            if (mask_bits & 8) != 0 { write_mask |= 0xFF00_0000; }

            self.write_reg(cmd_id, first_param, write_mask, mem, depth);

            for i in 0..extra_len {
                if cursor + 4 > end {
                    break;
                }
                let param = mem.read32(cursor);
                cursor = cursor.wrapping_add(4);
                let target_reg = if group_inc { cmd_id + 1 + i } else { cmd_id };
                self.write_reg(target_reg, param, write_mask, mem, depth);
            }

            if (extra_len & 1) != 0 {
                cursor = cursor.wrapping_add(4);
            }
        }
    }

    fn write_reg(&mut self, reg: usize, value: u32, mask: u32, mem: &mut Memory3ds, depth: u32) {
        if reg >= self.regs.len() {
            return;
        }
        let cur = self.regs[reg];
        let new_val = (cur & !mask) | (value & mask);
        self.regs[reg] = new_val;

        match reg {
            0x22E => {
                self.draw_calls = self.draw_calls.wrapping_add(1);
                self.execute_draw(false, mem);
            }
            0x22F => {
                self.draw_calls = self.draw_calls.wrapping_add(1);
                self.execute_draw(true, mem);
            }
            0x232 => {
                // vs_default_attributes_setup.index (0..14 = default attr, 15 = immediate mode vertex)
                self.default_attr_queue.reset();
                self.imm_cur_attr = 0;
            }
            0x233..=0x235 => {
                if let Some(vec4) = self.default_attr_queue.push(new_val, false) {
                    let idx = (self.regs[0x232] as usize) & 0xF;
                    if idx < 15 {
                        self.vs_default_attrs[idx] = vec4;
                        self.regs[0x232] = (idx as u32) + 1;
                    } else {
                        // Immediate-mode vertex submission (`regs[0x232] == 0xF`)
                        let cur = self.imm_cur_attr.min(15);
                        self.imm_input_attrs[cur] = vec4;
                        let max_attr = (self.regs[0x242] & 0xF) as usize;
                        if cur < max_attr {
                            self.imm_cur_attr = cur + 1;
                        } else {
                            self.imm_cur_attr = 0;
                            self.submit_immediate_vertex(mem);
                        }
                    }
                }
            }
            0x23C | 0x23D => {
                // Nested command buffer subroutine call!
                let ch = reg - 0x23C;
                let sub_size = (self.regs[0x238 + ch] & 0x000F_FFFF) * 8;
                let sub_paddr = (self.regs[0x23A + ch] & 0x0FFF_FFFF) * 8;
                let sub_vaddr = Memory3ds::phys_to_virt(sub_paddr);
                self.process_command_list(
                    PendingPicaCmdList {
                        addr: sub_vaddr,
                        size: sub_size,
                    },
                    mem,
                    depth + 1,
                );
            }
            0x25E | 0x25F => {
                // triangle_topology / restart_primitive -> reset immediate primitive assembler
                self.imm_prim_idx = 0;
                self.imm_strip_ready = false;
            }
            0x290 => {
                self.gs_uniform_queue.reset();
            }
            0x291..=0x298 => {
                let is_f32 = (self.regs[0x290] >> 31) != 0;
                if let Some(vec4) = self.gs_uniform_queue.push(new_val, is_f32) {
                    let idx = (self.regs[0x290] & 0x7F) as usize;
                    if idx < 96 {
                        self.gs_uniform_f[idx] = vec4;
                        self.regs[0x290] = (self.regs[0x290] & !0x7F) | (((idx + 1) as u32) & 0x7F);
                    }
                }
            }
            0x29C..=0x2A3 => {
                let off = (self.regs[0x29B] as usize) & 0xFFF;
                self.gs_program[off] = new_val;
                self.regs[0x29B] = ((off + 1) & 0xFFF) as u32;
            }
            0x2A6..=0x2AD => {
                let off = (self.regs[0x2A5] as usize) & 0xFFF;
                self.gs_swizzle[off] = new_val;
                self.regs[0x2A5] = ((off + 1) & 0xFFF) as u32;
            }
            0x2B0 => {
                if (self.regs[0x244] & 1) == 0 && (self.regs[0x229] & 3) == 0 {
                    self.regs[0x280] = new_val;
                }
            }
            0x2B1..=0x2B4 => {
                if (self.regs[0x244] & 1) == 0 && (self.regs[0x229] & 3) == 0 {
                    self.regs[reg - 0x30] = new_val;
                }
            }
            0x2BD => {
                if (self.regs[0x244] & 1) == 0 && (self.regs[0x229] & 3) == 0 {
                    self.regs[0x28D] = new_val;
                }
            }
            0x2C0 => {
                // vs.uniform_setup
                self.vs_uniform_queue.reset();
            }
            0x2C1..=0x2C8 => {
                let is_f32 = (self.regs[0x2C0] >> 31) != 0;
                if let Some(vec4) = self.vs_uniform_queue.push(new_val, is_f32) {
                    let idx = (self.regs[0x2C0] & 0x7F) as usize;
                    if idx < 96 {
                        self.vs_uniform_f[idx] = vec4;
                        if (self.regs[0x244] & 1) == 0 && (self.regs[0x229] & 3) == 0 {
                            self.gs_uniform_f[idx] = vec4;
                        }
                        self.regs[0x2C0] = (self.regs[0x2C0] & !0x7F) | (((idx + 1) as u32) & 0x7F);
                    }
                }
            }
            0x2CC..=0x2D3 => {
                // vs.program.set_word[0..7]
                let off = (self.regs[0x2CB] as usize) & 0xFFF;
                self.vs_program[off] = new_val;
                self.vs_dirty = true;
                if (self.regs[0x244] & 1) == 0 && (self.regs[0x229] & 3) == 0 {
                    self.gs_program[off] = new_val;
                }
                self.regs[0x2CB] = ((off + 1) & 0xFFF) as u32;
            }
            0x2D6..=0x2DD => {
                // vs.swizzle_patterns.set_word[0..7]
                let off = (self.regs[0x2D5] as usize) & 0xFFF;
                self.vs_swizzle[off] = new_val;
                self.vs_dirty = true;
                if (self.regs[0x244] & 1) == 0 && (self.regs[0x229] & 3) == 0 {
                    self.gs_swizzle[off] = new_val;
                }
                self.regs[0x2D5] = ((off + 1) & 0xFFF) as u32;
            }
            _ => {}
        }
    }

    fn execute_draw(&mut self, indexed: bool, mem: &mut Memory3ds) {
        let fb_loc = self.regs[0x11D];
        if fb_loc == 0 {
            return;
        }
        let use_gs = (self.regs[0x229] & 3) == 2;
        let num_verts = self.regs[0x228].min(65536) as usize;
        if !use_gs && num_verts < 3 {
            return;
        }
        if num_verts == 0 {
            return;
        }
        let fb_vaddr_check = Memory3ds::phys_to_virt(fb_loc << 3);
        if self.is_post_fx_composite_draw(num_verts, fb_vaddr_check) {
            self.post_fx_skipped_draws = self.post_fx_skipped_draws.wrapping_add(1);
            return;
        }
        let fb_dim = self.regs[0x11E];
        let fb_w = (fb_dim & 0x7FF).clamp(1, 1024);
        let fb_h = (((fb_dim >> 12) & 0x3FF) + 1).clamp(1, 1024);

        let base_paddr = ((self.regs[0x200] >> 1) & 0x0FFF_FFFF) << 4;
        let index_reg = self.regs[0x227];
        let index_vaddr = Memory3ds::phys_to_virt(base_paddr.wrapping_add(index_reg & 0x0FFF_FFFF));
        let index_short = (index_reg >> 31) != 0;
        let vert_offset = self.regs[0x22A];
        let fb_vaddr = Memory3ds::phys_to_virt(fb_loc << 3);
        let fb_fmt = (self.regs[0x117] >> 16) & 7;
        let depth_loc = self.regs[0x11C];
        let depth_vaddr = if depth_loc != 0 {
            Memory3ds::phys_to_virt(depth_loc << 3)
        } else {
            0
        };

        if use_gs {
            self.execute_gs_draw(
                indexed,
                num_verts,
                base_paddr,
                index_vaddr,
                index_short,
                vert_offset,
                fb_vaddr,
                depth_vaddr,
                fb_w,
                fb_h,
                fb_fmt,
                mem,
            );
            return;
        }

        // Pre-decode VS program + vertex attribute loaders ONCE per draw.
        // For indexed draws, deduplicate all unique vertices in O(1) (zero HashMap!) and shade in parallel
        // across multi-core Snapdragon/host CPUs via rayon for heavy 3D meshes.
        self.ensure_vs_decoded();
        let vtx_layout = self.prepare_vertex_layout(base_paddr);
        let out_pack = OutputPackMap::from_regs(&self.regs);
        let attr_map = (self.regs[0x2BB] as u64) | ((self.regs[0x2BC] as u64) << 32);
        let max_in = ((self.regs[0x2B9] & 0xF) as usize + 1).min(16);
        let mut default_vs_in = [[0.0f32; 4]; 16];
        for i in 0..max_in {
            let reg_idx = ((attr_map >> (i * 4)) & 0xF) as usize;
            default_vs_in[reg_idx] = self.vs_default_attrs[i];
        }
        let mut loaders = [ResolvedAttrLoader::empty(); 16];
        let mut loader_count = 0usize;
        for &(comp_id, fmt, elems, elem_bytes, paddr, stride) in &vtx_layout.0[..vtx_layout.1] {
            if (comp_id as usize) < max_in {
                let dst_reg = ((attr_map >> ((comp_id as usize) * 4)) & 0xF) as u8;
                let slice = mem.slice_at(Memory3ds::phys_to_virt(paddr)).unwrap_or(&[]);
                loaders[loader_count] = ResolvedAttrLoader {
                    dst_reg,
                    fmt,
                    elems,
                    elem_bytes,
                    stride,
                    slice,
                };
                loader_count += 1;
            }
        }
        let active_loaders = &loaders[..loader_count];
        let mut first_attr0 = [0.0f32; 4];
        let verts: Vec<OutputVertex> = if indexed {
            self.vs_slot_gen = self.vs_slot_gen.wrapping_add(1);
            if self.vs_slot_gen == 0 {
                self.vs_slot_tag.fill(0);
                self.vs_slot_gen = 1;
            }
            let slot_gen = self.vs_slot_gen;
            let mut remap: Vec<u32> = Vec::with_capacity(num_verts);
            let mut unique_ids: Vec<u32> = Vec::with_capacity(num_verts.min(2048));
            let mut overflow_map: Option<HashMap<u32, u32>> = None;
            let idx_slice = mem.slice_at(index_vaddr).unwrap_or(&[]);
            for i in 0..num_verts {
                let v_idx = if index_short {
                    let o = i * 2;
                    if o + 2 <= idx_slice.len() {
                        u16::from_le_bytes([idx_slice[o], idx_slice[o + 1]]) as u32
                    } else {
                        0
                    }
                } else if i < idx_slice.len() {
                    idx_slice[i] as u32
                } else {
                    0
                };
                let slot = if (v_idx as usize) < self.vs_slot_tag.len() {
                    let u = v_idx as usize;
                    if self.vs_slot_tag[u] == slot_gen {
                        self.vs_slot_val[u]
                    } else {
                        let s = unique_ids.len() as u32;
                        unique_ids.push(v_idx);
                        self.vs_slot_tag[u] = slot_gen;
                        self.vs_slot_val[u] = s;
                        s
                    }
                } else {
                    let map = overflow_map.get_or_insert_with(HashMap::new);
                    *map.entry(v_idx).or_insert_with(|| {
                        let s = unique_ids.len() as u32;
                        unique_ids.push(v_idx);
                        s
                    })
                };
                remap.push(slot);
            }
            if let Some(&v0_id) = unique_ids.first() {
                first_attr0 = load_vertex_attributes_slice(&default_vs_in, active_loaders, v0_id)[0];
            }
            let regs_ref = &self.regs;
            let prog_ref = &self.vs_decoded;
            let unif_ref = &self.vs_uniform_f;
            let shaded_unique: Vec<OutputVertex> = if unique_ids.len() >= 192 {
                vs_thread_pool().install(|| {
                    unique_ids
                        .par_iter()
                        .map(|&v_idx| {
                            let attrs = load_vertex_attributes_slice(&default_vs_in, active_loaders, v_idx);
                            run_vs_decoded_pure(regs_ref, prog_ref, unif_ref, &out_pack, &attrs)
                        })
                        .collect()
                })
            } else {
                unique_ids
                    .iter()
                    .map(|&v_idx| {
                        let attrs = load_vertex_attributes_slice(&default_vs_in, active_loaders, v_idx);
                        run_vs_decoded_pure(regs_ref, prog_ref, unif_ref, &out_pack, &attrs)
                    })
                    .collect()
            };
            remap.into_iter().map(|s| shaded_unique[s as usize]).collect()
        } else {
            if num_verts > 0 {
                first_attr0 = load_vertex_attributes_slice(&default_vs_in, active_loaders, vert_offset)[0];
            }
            let regs_ref = &self.regs;
            let prog_ref = &self.vs_decoded;
            let unif_ref = &self.vs_uniform_f;
            if num_verts >= 192 {
                vs_thread_pool().install(|| {
                    (0..num_verts)
                        .into_par_iter()
                        .map(|i| {
                            let attrs = load_vertex_attributes_slice(
                                &default_vs_in,
                                active_loaders,
                                vert_offset.wrapping_add(i as u32),
                            );
                            run_vs_decoded_pure(regs_ref, prog_ref, unif_ref, &out_pack, &attrs)
                        })
                        .collect()
                })
            } else {
                (0..num_verts)
                    .map(|i| {
                        let attrs = load_vertex_attributes_slice(
                            &default_vs_in,
                            active_loaders,
                            vert_offset.wrapping_add(i as u32),
                        );
                        run_vs_decoded_pure(regs_ref, prog_ref, unif_ref, &out_pack, &attrs)
                    })
                    .collect()
            }
        };

        if self.debug_draws && (self.draw_calls <= 15 || (1060..=1075).contains(&self.display_transfers)) {
            let hx = f24_to_f32(self.regs[0x041]);
            let hy = f24_to_f32(self.regs[0x043]);
            let ds = f24_to_f32(self.regs[0x04D]);
            let doff = f24_to_f32(self.regs[0x04E]);
            let wb = (self.regs[0x06D] & 1) == 0;
            let t0 = self.tex_unit_desc(0).map(|d| (d.vaddr, d.w, d.h, d.fmt));
            let t1 = self.tex_unit_desc(1).map(|d| (d.vaddr, d.w, d.h, d.fmt));
            let v0 = verts.first().copied().unwrap_or_default();
            eprintln!(
                "DRAW #{} dt={} n={} fb={:#x}({}x{} dv={:#x} wb={} ds={:.6} doff={:.4} cull={} r107={:#x} r100={:#x} r101={:#x} r104={:#x} tev0={:#x}/{:#x}) t0={:?} t1={:?} vp=({:.0},{:.0}) a0={:?} v0={:?}",
                self.draw_calls, self.display_transfers, num_verts,
                fb_vaddr, fb_w, fb_h, depth_vaddr, wb, ds, doff, self.regs[0x040] & 3,
                self.regs[0x107], self.regs[0x100], self.regs[0x101], self.regs[0x104],
                self.regs[0x0C0], self.regs[0x0C2], t0, t1,
                hx, hy, first_attr0, v0.pos
            );
        }
        let topo = (self.regs[0x25E] >> 8) & 3;

        // Hardware Vulkan 1.1 path (executes full 6-stage TEV + alpha test + Z/W depth + blend on GPU)
        if self.vk.is_some() && self.try_draw_vulkan(&verts, topo, fb_vaddr, depth_vaddr, fb_w, fb_h, mem) {
            return;
        }

        match topo {
            1 => {
                // TriangleStrip
                for i in 0..verts.len().saturating_sub(2) {
                    if (i & 1) == 0 {
                        self.rasterize_triangle(verts[i], verts[i + 1], verts[i + 2], fb_vaddr, depth_vaddr, fb_w, fb_h, fb_fmt, mem);
                    } else {
                        self.rasterize_triangle(verts[i + 1], verts[i], verts[i + 2], fb_vaddr, depth_vaddr, fb_w, fb_h, fb_fmt, mem);
                    }
                }
            }
            2 => {
                // TriangleFan
                for i in 1..verts.len().saturating_sub(1) {
                    self.rasterize_triangle(verts[0], verts[i], verts[i + 1], fb_vaddr, depth_vaddr, fb_w, fb_h, fb_fmt, mem);
                }
            }
            _ => {
                // Triangles (0) or GeometryPrim (3)
                for tri in verts.chunks_exact(3) {
                    self.rasterize_triangle(tri[0], tri[1], tri[2], fb_vaddr, depth_vaddr, fb_w, fb_h, fb_fmt, mem);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn try_draw_vulkan(
        &mut self,
        verts: &[OutputVertex],
        topo: u32,
        fb_vaddr: u32,
        depth_vaddr: u32,
        fb_w: u32,
        fb_h: u32,
        mem: &mut Memory3ds,
    ) -> bool {
        let half_x = f24_to_f32(self.regs[0x041]);
        let half_y = f24_to_f32(self.regs[0x043]);
        if half_x.abs() < 0.5 || half_y.abs() < 0.5 {
            return true;
        }
        // Support both standard Z-buffering and hardware W-buffering on Vulkan 1.1!
        let w_buffering = (self.regs[0x06D] & 1) == 0;
        let depth_mask = self.regs[0x107];
        let depth_test_en = (depth_mask & 1) != 0 && depth_vaddr != 0;

        self.vk_verts_buf.clear();
        match topo {
            1 => {
                for i in 0..verts.len().saturating_sub(2) {
                    if (i & 1) == 0 {
                        self.vk_verts_buf.push(VkPicaVertex::from_output(&verts[i]));
                        self.vk_verts_buf.push(VkPicaVertex::from_output(&verts[i + 1]));
                        self.vk_verts_buf.push(VkPicaVertex::from_output(&verts[i + 2]));
                    } else {
                        self.vk_verts_buf.push(VkPicaVertex::from_output(&verts[i + 1]));
                        self.vk_verts_buf.push(VkPicaVertex::from_output(&verts[i]));
                        self.vk_verts_buf.push(VkPicaVertex::from_output(&verts[i + 2]));
                    }
                }
            }
            2 => {
                for i in 1..verts.len().saturating_sub(1) {
                    self.vk_verts_buf.push(VkPicaVertex::from_output(&verts[0]));
                    self.vk_verts_buf.push(VkPicaVertex::from_output(&verts[i]));
                    self.vk_verts_buf.push(VkPicaVertex::from_output(&verts[i + 1]));
                }
            }
            _ => {
                for tri in verts.chunks_exact(3) {
                    self.vk_verts_buf.push(VkPicaVertex::from_output(&tri[0]));
                    self.vk_verts_buf.push(VkPicaVertex::from_output(&tri[1]));
                    self.vk_verts_buf.push(VkPicaVertex::from_output(&tri[2]));
                }
            }
        }
        if self.vk_verts_buf.is_empty() {
            return true;
        }

        const STAGE_BASES: [usize; 6] = [0x0C0, 0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8];
        let mut active_tev_stages = 6u32;
        while active_tev_stages > 1 {
            let b = STAGE_BASES[(active_tev_stages - 1) as usize];
            let s = self.regs[b];
            let m = self.regs[b + 1];
            let o = self.regs[b + 2];
            let sc = self.regs[b + 4];
            if (o & 0xF) == 0
                && ((o >> 16) & 0xF) == 0
                && (s & 0xF) == 0xF
                && ((s >> 16) & 0xF) == 0xF
                && (m & 0xF) == 0
                && ((m >> 12) & 7) == 0
                && (sc & 3) == 0
                && ((sc >> 16) & 3) == 0
            {
                active_tev_stages -= 1;
            } else {
                break;
            }
        }

        let mut stage_cfg = [[0u32; 4]; 6];
        let mut stage_const = [[0.0f32; 4]; 6];
        for (i, &b) in STAGE_BASES.iter().enumerate() {
            stage_cfg[i] = [self.regs[b], self.regs[b + 1], self.regs[b + 2], self.regs[b + 4]];
            let c = self.regs[b + 3];
            stage_const[i] = [
                ((c & 0xFF) as f32) / 255.0,
                (((c >> 8) & 0xFF) as f32) / 255.0,
                (((c >> 16) & 0xFF) as f32) / 255.0,
                (((c >> 24) & 0xFF) as f32) / 255.0,
            ];
        }
        let bi = self.regs[0x0FD];
        let buf_init = [
            ((bi & 0xFF) as f32) / 255.0,
            (((bi >> 8) & 0xFF) as f32) / 255.0,
            (((bi >> 16) & 0xFF) as f32) / 255.0,
            (((bi >> 24) & 0xFF) as f32) / 255.0,
        ];

        let tex_cfg = self.regs[0x080];
        let mut tex_keys: [Option<(u32, u32, u32, u32, u64)>; 3] = [None, None, None];
        let mut tex_rgba: [Option<Arc<Vec<u8>>>; 3] = [None, None, None];
        let mut is_proj0 = false;
        for u in 0..3usize {
            if ((tex_cfg >> u) & 1) != 0 {
                if let Some(td) = self.tex_unit_desc(u) {
                    if u == 0 {
                        is_proj0 = td.is_proj;
                    }
                    // Zero-copy GPU-to-GPU Render-Target-as-Texture (RTT): bind Vulkan RT image directly!
                    let rt_dims = if td.vaddr != fb_vaddr {
                        self.vk.as_ref().and_then(|vk| vk.find_render_target_dims(td.vaddr))
                    } else {
                        None
                    };
                    if rt_dims == Some((td.w, td.h)) {
                        tex_keys[u] = Some((td.vaddr, td.w, td.h, td.fmt, u64::MAX));
                        tex_rgba[u] = None;
                    } else {
                        if let Some((rw, rh)) = rt_dims {
                            // Mismatched dimensions: read back Vulkan RT into guest Morton VRAM so texture decode sees live pixels
                            if let Some((vk_w, vk_h, vk_rgba)) = self.vk.as_mut().and_then(|vk| vk.readback_target(td.vaddr)) {
                                let bpp = fmt_bpp(td.fmt);
                                let cw = rw.min(vk_w);
                                let ch = rh.min(vk_h);
                                for y in 0..ch {
                                    let row = (y * vk_w) as usize;
                                    for x in 0..cw {
                                        let so = (row + x as usize) * 4;
                                        let dst = td.vaddr.wrapping_add(morton_offset(x, y, cw, bpp));
                                        write_int_pixel(mem, dst, td.fmt, vk_rgba[so], vk_rgba[so + 1], vk_rgba[so + 2], vk_rgba[so + 3]);
                                    }
                                }
                            }
                        }
                        let (fp, rgba) = self.get_decoded_texture_with_fp(&td, mem);
                        tex_keys[u] = Some((td.vaddr, td.w, td.h, td.fmt, fp));
                        tex_rgba[u] = Some(rgba);
                    }
                }
            }
        }

        let tex2_use_tc1 = ((tex_cfg >> 13) & 1) != 0;
        let ubo = VkPicaUbo {
            stage_cfg,
            stage_const,
            buf_init,
            flags: [
                tex_cfg,
                self.regs[0x0E0],
                self.regs[0x104],
                active_tev_stages | (u32::from(is_proj0) << 8) | (u32::from(tex2_use_tc1) << 9),
            ],
            depth_params: [
                f24_to_f32(self.regs[0x04D]),
                f24_to_f32(self.regs[0x04E]),
                if w_buffering { 1.0 } else { 0.0 },
                0.0,
            ],
        };

        let corner = self.regs[0x068];
        let vp_x = (((corner & 0x3FF) << 22) as i32 >> 22) as f32;
        let vp_y = ((((corner >> 16) & 0x3FF) << 22) as i32 >> 22) as f32;
        let scissor_mode = self.regs[0x065] & 3;
        let scissor_rect = [
            (self.regs[0x066] & 0x3FF) as i32,
            ((self.regs[0x066] >> 16) & 0x3FF) as i32,
            (self.regs[0x067] & 0x3FF) as i32,
            ((self.regs[0x067] >> 16) & 0x3FF) as i32,
        ];

        let color_mask = if (self.regs[0x113] & 0xF) != 0 {
            (depth_mask >> 8) & 0xF
        } else {
            0
        };
        let pipeline_key = VkPipelineKey {
            blend_en: ((self.regs[0x100] >> 8) & 1) != 0,
            blend_reg: self.regs[0x101],
            blend_const: self.regs[0x103],
            depth_test_en,
            depth_write_en: ((depth_mask >> 12) & 1) != 0 && depth_vaddr != 0,
            depth_func: (depth_mask >> 4) & 7,
            cull_mode: self.regs[0x040] & 3,
            color_mask,
            w_buffering,
        };

        let tri_count = (self.vk_verts_buf.len() / 3) as u64;
        let batch = VkDrawBatch {
            fb_vaddr,
            depth_vaddr,
            fb_w,
            fb_h,
            fb_fmt: (self.regs[0x117] >> 16) & 7,
            vp_x,
            vp_y,
            half_x,
            half_y,
            scissor_mode,
            scissor_rect,
            pipeline_key,
            ubo,
            tex_keys,
            tex_rgba,
            vertices: &self.vk_verts_buf,
        };
        let lin = self.linear_filter;
        if let Some(ref mut vk) = self.vk {
            if vk.draw_batch(&batch, lin).is_ok() {
                self.triangles_drawn = self.triangles_drawn.wrapping_add(tri_count);
                return true;
            }
        }
        false
    }

    fn prepare_vertex_layout(&self, base_paddr: u32) -> ([(u8, u8, u8, u8, u32, u32); 16], usize) {
        let mut entries = [(0u8, 0u8, 0u8, 0u8, 0u32, 0u32); 16];
        let mut count = 0usize;
        let fmt_lo = self.regs[0x201];
        let fmt_hi = self.regs[0x202];
        let attr_mask = (fmt_hi >> 16) & 0xFFF;

        let get_fmt_size = |id: usize| -> (u32, u32) {
            let bits = if id < 8 {
                (fmt_lo >> (id * 4)) & 0xF
            } else {
                (fmt_hi >> ((id - 8) * 4)) & 0xF
            };
            (bits & 3, ((bits >> 2) & 3) + 1)
        };

        for loader in 0..12usize {
            let lbase = 0x203 + loader * 3;
            let data_off = self.regs[lbase] & 0x0FFF_FFFF;
            let comp_lo = self.regs[lbase + 1];
            let comp_hi = self.regs[lbase + 2];
            let byte_count = (comp_hi >> 16) & 0xFF;
            let comp_count = ((comp_hi >> 28) & 0xF) as usize;
            if comp_count == 0 {
                continue;
            }
            let mut paddr = base_paddr.wrapping_add(data_off);
            for c in 0..comp_count.min(12) {
                let comp_id = if c < 8 {
                    ((comp_lo >> (c * 4)) & 0xF) as usize
                } else {
                    ((comp_hi >> ((c - 8) * 4)) & 0xF) as usize
                };
                if comp_id >= 12 {
                    paddr = paddr.wrapping_add(((comp_id - 11) * 4) as u32);
                    continue;
                }
                let (fmt, elems) = get_fmt_size(comp_id);
                let elem_bytes = match fmt {
                    3 => 4u32,
                    2 => 2u32,
                    _ => 1u32,
                };
                if (attr_mask & (1 << comp_id)) == 0 && count < 16 {
                    entries[count] = (
                        comp_id as u8,
                        fmt as u8,
                        elems.min(4) as u8,
                        elem_bytes as u8,
                        paddr,
                        byte_count,
                    );
                    count += 1;
                }
                paddr = paddr.wrapping_add(elems * elem_bytes);
            }
        }
        (entries, count)
    }

    #[inline]
    fn load_vertex_attributes_fast(
        &self,
        layout: &([(u8, u8, u8, u8, u32, u32); 16], usize),
        v_idx: u32,
        mem: &mut Memory3ds,
    ) -> [[f32; 4]; 16] {
        let mut attrs = self.vs_default_attrs;
        let (entries, count) = layout;
        for &(comp_id, fmt, elems, elem_bytes, base_paddr, stride) in &entries[..*count] {
            let paddr = base_paddr.wrapping_add(v_idx.wrapping_mul(stride));
            let vaddr = Memory3ds::phys_to_virt(paddr);
            let mut v = [0.0f32, 0.0, 0.0, 1.0];
            match fmt {
                0 => {
                    for e in 0..(elems as usize) {
                        v[e] = (mem.read8(vaddr.wrapping_add(e as u32)) as i8) as f32;
                    }
                }
                1 => {
                    for e in 0..(elems as usize) {
                        v[e] = mem.read8(vaddr.wrapping_add(e as u32)) as f32;
                    }
                }
                2 => {
                    for e in 0..(elems as usize) {
                        v[e] = (mem.read16(vaddr.wrapping_add((e as u32) * 2)) as i16) as f32;
                    }
                }
                _ => {
                    for e in 0..(elems as usize) {
                        v[e] = f32::from_bits(mem.read32(vaddr.wrapping_add((e as u32) * (elem_bytes as u32))));
                    }
                }
            }
            attrs[comp_id as usize] = v;
        }
        attrs
    }

    /// Fast pre-decoded PICA200 vertex shader execution (delegates to Sync-safe free function).
    #[allow(dead_code)]
    fn run_vertex_shader_decoded(&self, raw_attrs: &[[f32; 4]; 16]) -> OutputVertex {
        let mut input = [[0.0f32; 4]; 16];
        let attr_map = (self.regs[0x2BB] as u64) | ((self.regs[0x2BC] as u64) << 32);
        let max_in = ((self.regs[0x2B9] & 0xF) as usize + 1).min(16);
        for (i, &attr) in raw_attrs.iter().enumerate().take(max_in) {
            let reg_idx = ((attr_map >> (i * 4)) & 0xF) as usize;
            input[reg_idx] = attr;
        }
        let pack = OutputPackMap::from_regs(&self.regs);
        run_vs_decoded_pure(&self.regs, &self.vs_decoded, &self.vs_uniform_f, &pack, &input)
    }

    /// Execute the uploaded PICA200 vertex shader for one vertex (`regs[0x2BA]` main offset).
    fn run_vertex_shader(&self, raw_attrs: &[[f32; 4]; 16]) -> OutputVertex {
        let mut input = [[0.0f32; 4]; 16];
        let map_lo = self.regs[0x2BB] as u64;
        let map_hi = self.regs[0x2BC] as u64;
        let attr_map = map_lo | (map_hi << 32);
        let max_in = ((self.regs[0x2B9] & 0xF) as usize + 1).min(16);
        for i in 0..max_in {
            let reg_idx = ((attr_map >> (i * 4)) & 0xF) as usize;
            input[reg_idx] = raw_attrs[i];
        }

        let mut temp = [[0.0f32; 4]; 16];
        let mut output = [[0.0f32; 4]; 16];
        let mut addr_reg = [0i32; 3]; // a0, a1, aL
        let mut cond_code = [false; 2];

        let bool_uniforms = self.regs[0x2B0];
        let int_uniforms = [
            self.regs[0x2B1],
            self.regs[0x2B2],
            self.regs[0x2B3],
            self.regs[0x2B4],
        ];

        let mut if_stack = [(0u32, 0u32); 16];
        let mut if_sp = 0usize;
        let mut call_stack = [(0u32, 0u32); 16];
        let mut call_sp = 0usize;
        let mut loop_stack = [(0u32, 0u32, 0u8, 0u8, 0i32); 8];
        let mut loop_sp = 0usize;

        let mut pc = self.regs[0x2BA] & 0xFFF;
        let mut steps = 0usize;

        let read_src = |src: u32, idx_mode: u32, input: &[[f32; 4]; 16], temp: &[[f32; 4]; 16], addr_reg: &[i32; 3]| -> [f32; 4] {
            if src < 0x10 {
                input[src as usize]
            } else if src < 0x20 {
                temp[(src - 0x10) as usize]
            } else {
                let mut u_idx = (src - 0x20) as i32;
                if idx_mode != 0 && idx_mode <= 3 {
                    let off = addr_reg[(idx_mode - 1) as usize].clamp(-128, 127);
                    u_idx = (u_idx + off) & 0x7F;
                }
                if (0..96).contains(&u_idx) {
                    self.vs_uniform_f[u_idx as usize]
                } else {
                    [1.0, 1.0, 1.0, 1.0]
                }
            }
        };

        let swizzle_vec = |v: [f32; 4], sel_bits: u32, neg: bool| -> [f32; 4] {
            let mut out = [
                v[((sel_bits >> 6) & 3) as usize],
                v[((sel_bits >> 4) & 3) as usize],
                v[((sel_bits >> 2) & 3) as usize],
                v[(sel_bits & 3) as usize],
            ];
            if neg {
                for c in &mut out {
                    *c = -*c;
                }
            }
            out
        };

        let write_dest = |dest: u32, mask: u32, val: [f32; 4], output: &mut [[f32; 4]; 16], temp: &mut [[f32; 4]; 16]| {
            let slot = if dest < 0x10 {
                &mut output[dest as usize]
            } else if dest < 0x20 {
                &mut temp[(dest - 0x10) as usize]
            } else {
                return;
            };
            if (mask & 8) != 0 { slot[0] = val[0]; }
            if (mask & 4) != 0 { slot[1] = val[1]; }
            if (mask & 2) != 0 { slot[2] = val[2]; }
            if (mask & 1) != 0 { slot[3] = val[3]; }
        };

        let eval_cond = |instr: u32, cc: [bool; 2]| -> bool {
            let op = (instr >> 22) & 3;
            let refx = ((instr >> 25) & 1) != 0;
            let refy = ((instr >> 24) & 1) != 0;
            let rx = cc[0] == refx;
            let ry = cc[1] == refy;
            match op {
                0 => rx || ry,
                1 => rx && ry,
                2 => rx,
                _ => ry,
            }
        };

        while steps < 512 && (pc as usize) < self.vs_program.len() {
            steps += 1;
            let instr = self.vs_program[pc as usize];
            let op = instr >> 26;

            if op >= 0x30 {
                // MAD (0x38..0x3F) or MADI (0x30..0x37)
                let is_madi = op < 0x38;
                let opdesc = (instr & 0x1F) as usize;
                let sw = self.vs_swizzle[opdesc];
                let dmask = sw & 0xF;
                let dest = (instr >> 24) & 0x1F;
                let idx_mode = (instr >> 22) & 3;
                let (s1_id, s2_id, s3_id) = if is_madi {
                    ((instr >> 17) & 0x1F, (instr >> 12) & 0x1F, (instr >> 5) & 0x7F)
                } else {
                    ((instr >> 17) & 0x1F, (instr >> 10) & 0x7F, (instr >> 5) & 0x1F)
                };
                let v1 = swizzle_vec(
                    read_src(s1_id, 0, &input, &temp, &addr_reg),
                    (sw >> 5) & 0xFF,
                    ((sw >> 4) & 1) != 0,
                );
                let v2 = swizzle_vec(
                    read_src(s2_id, if is_madi { 0 } else { idx_mode }, &input, &temp, &addr_reg),
                    (sw >> 14) & 0xFF,
                    ((sw >> 13) & 1) != 0,
                );
                let v3 = swizzle_vec(
                    read_src(s3_id, if is_madi { idx_mode } else { 0 }, &input, &temp, &addr_reg),
                    (sw >> 23) & 0xFF,
                    ((sw >> 22) & 1) != 0,
                );
                let res = [
                    pica_mul(v1[0], v2[0]) + v3[0],
                    pica_mul(v1[1], v2[1]) + v3[1],
                    pica_mul(v1[2], v2[2]) + v3[2],
                    pica_mul(v1[3], v2[3]) + v3[3],
                ];
                write_dest(dest, dmask, res, &mut output, &mut temp);
            } else {
                let opdesc = (instr & 0x7F) as usize;
                let sw = self.vs_swizzle[opdesc];
                let dmask = sw & 0xF;
                let dest = (instr >> 21) & 0x1F;
                let idx_mode = (instr >> 19) & 3;
                let is_inv = matches!(op, 0x18..=0x1B);
                let (s1_id, s2_id) = if is_inv {
                    ((instr >> 14) & 0x1F, (instr >> 7) & 0x7F)
                } else {
                    ((instr >> 12) & 0x7F, (instr >> 7) & 0x1F)
                };

                match op {
                    0x00..=0x1B | 0x2E | 0x2F => {
                        let v1 = swizzle_vec(
                            read_src(s1_id, if is_inv { 0 } else { idx_mode }, &input, &temp, &addr_reg),
                            (sw >> 5) & 0xFF,
                            ((sw >> 4) & 1) != 0,
                        );
                        let v2 = swizzle_vec(
                            read_src(s2_id, if is_inv { idx_mode } else { 0 }, &input, &temp, &addr_reg),
                            (sw >> 14) & 0xFF,
                            ((sw >> 13) & 1) != 0,
                        );
                        match op {
                            0x00 => {
                                // ADD
                                write_dest(dest, dmask, [v1[0] + v2[0], v1[1] + v2[1], v1[2] + v2[2], v1[3] + v2[3]], &mut output, &mut temp);
                            }
                            0x01 => {
                                // DP3
                                let d = pica_mul(v1[0], v2[0]) + pica_mul(v1[1], v2[1]) + pica_mul(v1[2], v2[2]);
                                write_dest(dest, dmask, [d; 4], &mut output, &mut temp);
                            }
                            0x02 => {
                                // DP4
                                let d = pica_mul(v1[0], v2[0]) + pica_mul(v1[1], v2[1]) + pica_mul(v1[2], v2[2]) + pica_mul(v1[3], v2[3]);
                                write_dest(dest, dmask, [d; 4], &mut output, &mut temp);
                            }
                            0x03 | 0x18 => {
                                // DPH / DPHI
                                let d = pica_mul(v1[0], v2[0]) + pica_mul(v1[1], v2[1]) + pica_mul(v1[2], v2[2]) + v2[3];
                                write_dest(dest, dmask, [d; 4], &mut output, &mut temp);
                            }
                            0x04 | 0x19 => {
                                // DST / DSTI
                                write_dest(dest, dmask, [1.0, pica_mul(v1[1], v2[1]), v1[2], v2[3]], &mut output, &mut temp);
                            }
                            0x05 => {
                                let r = v1[0].exp2();
                                write_dest(dest, dmask, [r; 4], &mut output, &mut temp);
                            }
                            0x06 => {
                                let r = v1[0].log2();
                                write_dest(dest, dmask, [r; 4], &mut output, &mut temp);
                            }
                            0x08 => {
                                // MUL
                                write_dest(dest, dmask, [pica_mul(v1[0], v2[0]), pica_mul(v1[1], v2[1]), pica_mul(v1[2], v2[2]), pica_mul(v1[3], v2[3])], &mut output, &mut temp);
                            }
                            0x09 | 0x1A => {
                                // SGE / SGEI
                                write_dest(dest, dmask, [
                                    if v1[0] >= v2[0] { 1.0 } else { 0.0 },
                                    if v1[1] >= v2[1] { 1.0 } else { 0.0 },
                                    if v1[2] >= v2[2] { 1.0 } else { 0.0 },
                                    if v1[3] >= v2[3] { 1.0 } else { 0.0 },
                                ], &mut output, &mut temp);
                            }
                            0x0A | 0x1B => {
                                // SLT / SLTI
                                write_dest(dest, dmask, [
                                    if v1[0] < v2[0] { 1.0 } else { 0.0 },
                                    if v1[1] < v2[1] { 1.0 } else { 0.0 },
                                    if v1[2] < v2[2] { 1.0 } else { 0.0 },
                                    if v1[3] < v2[3] { 1.0 } else { 0.0 },
                                ], &mut output, &mut temp);
                            }
                            0x0B => {
                                // FLR
                                write_dest(dest, dmask, [v1[0].floor(), v1[1].floor(), v1[2].floor(), v1[3].floor()], &mut output, &mut temp);
                            }
                            0x0C => {
                                // MAX
                                write_dest(dest, dmask, [
                                    if v1[0] > v2[0] { v1[0] } else { v2[0] },
                                    if v1[1] > v2[1] { v1[1] } else { v2[1] },
                                    if v1[2] > v2[2] { v1[2] } else { v2[2] },
                                    if v1[3] > v2[3] { v1[3] } else { v2[3] },
                                ], &mut output, &mut temp);
                            }
                            0x0D => {
                                // MIN
                                write_dest(dest, dmask, [
                                    if v1[0] < v2[0] { v1[0] } else { v2[0] },
                                    if v1[1] < v2[1] { v1[1] } else { v2[1] },
                                    if v1[2] < v2[2] { v1[2] } else { v2[2] },
                                    if v1[3] < v2[3] { v1[3] } else { v2[3] },
                                ], &mut output, &mut temp);
                            }
                            0x0E => {
                                // RCP
                                let r = if v1[0] != 0.0 { 1.0 / v1[0] } else { 0.0 };
                                write_dest(dest, dmask, [r; 4], &mut output, &mut temp);
                            }
                            0x0F => {
                                // RSQ
                                let r = if v1[0] > 0.0 { 1.0 / v1[0].sqrt() } else { 0.0 };
                                write_dest(dest, dmask, [r; 4], &mut output, &mut temp);
                            }
                            0x12 => {
                                // MOVA
                                if (dmask & 8) != 0 { addr_reg[0] = v1[0] as i32; }
                                if (dmask & 4) != 0 { addr_reg[1] = v1[1] as i32; }
                            }
                            0x13 => {
                                // MOV
                                write_dest(dest, dmask, v1, &mut output, &mut temp);
                            }
                            0x2E | 0x2F => {
                                // CMP
                                let cmp_x = (instr >> 24) & 7;
                                let cmp_y = (instr >> 21) & 7;
                                let do_cmp = |a: f32, b: f32, mode: u32| match mode {
                                    0 => a == b,
                                    1 => a != b,
                                    2 => a < b,
                                    3 => a <= b,
                                    4 => a > b,
                                    5 => a >= b,
                                    _ => true,
                                };
                                cond_code[0] = do_cmp(v1[0], v2[0], cmp_x);
                                cond_code[1] = do_cmp(v1[1], v2[1], cmp_y);
                            }
                            _ => {}
                        }
                    }
                    0x21 => {} // NOP
                    0x22 => break, // END
                    0x24 => {
                        // CALL
                        let dst_off = (instr >> 10) & 0xFFF;
                        let num = instr & 0xFF;
                        if call_sp < call_stack.len() {
                            call_stack[call_sp] = (dst_off + num, pc + 1);
                            call_sp += 1;
                        }
                        pc = dst_off.wrapping_sub(1);
                    }
                    0x25 => {
                        // CALLC
                        if eval_cond(instr, cond_code) {
                            let dst_off = (instr >> 10) & 0xFFF;
                            let num = instr & 0xFF;
                            if call_sp < call_stack.len() {
                                call_stack[call_sp] = (dst_off + num, pc + 1);
                                call_sp += 1;
                            }
                            pc = dst_off.wrapping_sub(1);
                        }
                    }
                    0x26 => {
                        // CALLU
                        let bid = (instr >> 22) & 0xF;
                        if ((bool_uniforms >> bid) & 1) != 0 {
                            let dst_off = (instr >> 10) & 0xFFF;
                            let num = instr & 0xFF;
                            if call_sp < call_stack.len() {
                                call_stack[call_sp] = (dst_off + num, pc + 1);
                                call_sp += 1;
                            }
                            pc = dst_off.wrapping_sub(1);
                        }
                    }
                    0x27 => {
                        // IFU
                        let bid = (instr >> 22) & 0xF;
                        let dst_off = (instr >> 10) & 0xFFF;
                        let num = instr & 0xFF;
                        if ((bool_uniforms >> bid) & 1) != 0 {
                            if if_sp < if_stack.len() {
                                if_stack[if_sp] = (dst_off, dst_off + num);
                                if_sp += 1;
                            }
                        } else {
                            pc = dst_off.wrapping_sub(1);
                        }
                    }
                    0x28 => {
                        // IFC
                        let dst_off = (instr >> 10) & 0xFFF;
                        let num = instr & 0xFF;
                        if eval_cond(instr, cond_code) {
                            if if_sp < if_stack.len() {
                                if_stack[if_sp] = (dst_off, dst_off + num);
                                if_sp += 1;
                            }
                        } else {
                            pc = dst_off.wrapping_sub(1);
                        }
                    }
                    0x29 => {
                        // LOOP
                        let iid = ((instr >> 22) & 3) as usize;
                        let iv = int_uniforms[iid];
                        let count = (iv & 0xFF) as u8;
                        let start = ((iv >> 8) & 0xFF) as i32;
                        let inc = ((iv >> 16) & 0xFF) as u8;
                        let dst_off = (instr >> 10) & 0xFFF;
                        if loop_sp < loop_stack.len() {
                            loop_stack[loop_sp] = (pc + 1, dst_off + 1, count, inc, addr_reg[2]);
                            loop_sp += 1;
                        }
                        addr_reg[2] = start;
                    }
                    0x2C => {
                        // JMPC
                        if eval_cond(instr, cond_code) {
                            pc = ((instr >> 10) & 0xFFF).wrapping_sub(1);
                        }
                    }
                    0x2D => {
                        // JMPU
                        let bid = (instr >> 22) & 0xF;
                        let inv = (instr & 1) != 0;
                        let val = ((bool_uniforms >> bid) & 1) != 0;
                        if val == !inv {
                            pc = ((instr >> 10) & 0xFFF).wrapping_sub(1);
                        }
                    }
                    _ => {}
                }
            }

            pc = pc.wrapping_add(1);
            // Process flow-control stack returns
            while if_sp > 0 {
                let (else_pc, end_pc) = if_stack[if_sp - 1];
                if pc == else_pc {
                    pc = end_pc;
                    if_sp -= 1;
                } else {
                    break;
                }
            }
            while loop_sp > 0 {
                let (entry_pc, end_pc, rem, inc, prev_al) = &mut loop_stack[loop_sp - 1];
                if pc == *end_pc {
                    if *rem > 0 {
                        *rem -= 1;
                        addr_reg[2] = addr_reg[2].wrapping_add(*inc as i32);
                        pc = *entry_pc;
                        break;
                    } else {
                        addr_reg[2] = *prev_al;
                        loop_sp -= 1;
                    }
                } else {
                    break;
                }
            }
            while call_sp > 0 {
                let (end_pc, ret_pc) = call_stack[call_sp - 1];
                if pc == end_pc {
                    pc = ret_pc;
                    call_sp -= 1;
                } else {
                    break;
                }
            }
        }

        // Map shader output registers to vertex semantics (`regs[0x050..0x057]`)
        // compacted by `vs.output_mask` (`regs[0x2BD]`).
        self.pack_output_vertex(&output, self.regs[0x2BD] & 0xFFFF)
    }

    fn pack_output_vertex(&self, output: &[[f32; 4]; 16], output_mask: u32) -> OutputVertex {
        let mut compacted = [[0.0f32; 4]; 16];
        let src: &[[f32; 4]; 16] = if output_mask != 0 {
            let mut dst = 0usize;
            for (reg, &val) in output.iter().enumerate() {
                if ((output_mask >> reg) & 1) != 0 {
                    compacted[dst] = val;
                    dst += 1;
                    if dst >= 16 {
                        break;
                    }
                }
            }
            &compacted
        } else {
            output
        };
        let mut v = OutputVertex {
            pos: [0.0, 0.0, 0.0, 1.0],
            color: [1.0, 1.0, 1.0, 1.0],
            tc0: [0.0, 0.0],
            tc0_w: 1.0,
            tc1: [0.0, 0.0],
            tc2: [0.0, 0.0],
        };
        let total = (self.regs[0x04F] & 7).min(7) as usize;
        for out_idx in 0..total {
            let map = self.regs[0x050 + out_idx];
            for comp in 0..4usize {
                let sem = (map >> (comp * 8)) & 0x1F;
                let val = src[out_idx][comp];
                match sem {
                    0 => v.pos[0] = val,
                    1 => v.pos[1] = val,
                    2 => v.pos[2] = val,
                    3 => v.pos[3] = val,
                    8 => v.color[0] = val.clamp(0.0, 1.0),
                    9 => v.color[1] = val.clamp(0.0, 1.0),
                    10 => v.color[2] = val.clamp(0.0, 1.0),
                    11 => v.color[3] = val.clamp(0.0, 1.0),
                    12 => v.tc0[0] = val,
                    13 => v.tc0[1] = val,
                    14 => v.tc1[0] = val,
                    15 => v.tc1[1] = val,
                    16 => v.tc0_w = val,
                    22 => v.tc2[0] = val,
                    23 => v.tc2[1] = val,
                    _ => {}
                }
            }
        }
        v
    }

    /// Submit one completed immediate-mode vertex (`regs[0x232] == 0xF`) through VS + primitive assembly.
    fn submit_immediate_vertex(&mut self, mem: &mut Memory3ds) {
        let fb_loc = self.regs[0x11D];
        if fb_loc == 0 {
            return;
        }
        let fb_dim = self.regs[0x11E];
        let fb_w = (fb_dim & 0x7FF).clamp(1, 1024);
        let fb_h = (((fb_dim >> 12) & 0x3FF) + 1).clamp(1, 1024);
        let fb_vaddr = Memory3ds::phys_to_virt(fb_loc << 3);
        let fb_fmt = (self.regs[0x117] >> 16) & 7;
        let depth_loc = self.regs[0x11C];
        let depth_vaddr = if depth_loc != 0 {
            Memory3ds::phys_to_virt(depth_loc << 3)
        } else {
            0
        };

        let attrs = self.imm_input_attrs;
        let use_gs = (self.regs[0x229] & 3) == 2;
        if use_gs {
            let vs_out = self.run_vs_raw_output(&attrs);
            let tris = self.run_gs_on_single_input(&vs_out);
            for (a, b, c) in tris {
                self.rasterize_triangle(a, b, c, fb_vaddr, depth_vaddr, fb_w, fb_h, fb_fmt, mem);
            }
            return;
        }

        let vtx = self.run_vertex_shader(&attrs);
        let topo = (self.regs[0x25E] >> 8) & 3;
        match topo {
            1 => {
                // TriangleStrip
                if self.imm_strip_ready {
                    self.draw_calls = self.draw_calls.wrapping_add(1);
                    self.rasterize_triangle(
                        self.imm_prim_buf[0],
                        self.imm_prim_buf[1],
                        vtx,
                        fb_vaddr,
                        depth_vaddr,
                        fb_w,
                        fb_h,
                        fb_fmt,
                        mem,
                    );
                }
                self.imm_prim_buf[self.imm_prim_idx] = vtx;
                self.imm_strip_ready |= self.imm_prim_idx == 1;
                self.imm_prim_idx = 1 - self.imm_prim_idx;
            }
            2 => {
                // TriangleFan
                if self.imm_strip_ready {
                    self.draw_calls = self.draw_calls.wrapping_add(1);
                    self.rasterize_triangle(
                        self.imm_prim_buf[0],
                        self.imm_prim_buf[1],
                        vtx,
                        fb_vaddr,
                        depth_vaddr,
                        fb_w,
                        fb_h,
                        fb_fmt,
                        mem,
                    );
                }
                self.imm_prim_buf[self.imm_prim_idx] = vtx;
                self.imm_strip_ready |= self.imm_prim_idx == 1;
                self.imm_prim_idx = 1;
            }
            _ => {
                // List / Shader
                if self.imm_prim_idx < 2 {
                    self.imm_prim_buf[self.imm_prim_idx] = vtx;
                    self.imm_prim_idx += 1;
                } else {
                    self.imm_prim_idx = 0;
                    self.draw_calls = self.draw_calls.wrapping_add(1);
                    self.rasterize_triangle(
                        self.imm_prim_buf[0],
                        self.imm_prim_buf[1],
                        vtx,
                        fb_vaddr,
                        depth_vaddr,
                        fb_w,
                        fb_h,
                        fb_fmt,
                        mem,
                    );
                }
            }
        }
    }

    fn run_vs_raw_output(&self, raw_attrs: &[[f32; 4]; 16]) -> [[f32; 4]; 16] {
        let mut input = [[0.0f32; 4]; 16];
        let attr_map = (self.regs[0x2BB] as u64) | ((self.regs[0x2BC] as u64) << 32);
        let max_in = ((self.regs[0x2B9] & 0xF) as usize + 1).min(16);
        for i in 0..max_in {
            let reg_idx = ((attr_map >> (i * 4)) & 0xF) as usize;
            input[reg_idx] = raw_attrs[i];
        }
        let (out, _) = self.exec_shader_program(
            &self.vs_program,
            &self.vs_swizzle,
            &self.vs_uniform_f,
            self.regs[0x2B0],
            [self.regs[0x2B1], self.regs[0x2B2], self.regs[0x2B3], self.regs[0x2B4]],
            self.regs[0x2BA] & 0xFFF,
            &input,
            false,
        );
        // Pack VS outputs compacted by output_mask (`regs[0x2BD]`) into sequential attribute slots
        let mask = self.regs[0x2BD] & 0xFFFF;
        let mut packed = [[0.0f32; 4]; 16];
        let mut dst = 0usize;
        for i in 0..16 {
            if mask == 0 || ((mask >> i) & 1) != 0 {
                packed[dst] = out[i];
                dst += 1;
                if dst >= 16 {
                    break;
                }
            }
        }
        packed
    }

    fn run_gs_on_single_input(&self, vs_out: &[[f32; 4]; 16]) -> Vec<(OutputVertex, OutputVertex, OutputVertex)> {
        let mut gs_in = [[0.0f32; 4]; 16];
        let attr_map = (self.regs[0x28B] as u64) | ((self.regs[0x28C] as u64) << 32);
        let max_in = ((self.regs[0x289] & 0xF) as usize + 1).min(16);
        for i in 0..max_in {
            let reg_idx = ((attr_map >> (i * 4)) & 0xF) as usize;
            gs_in[reg_idx] = vs_out[i];
        }
        let (_, tris) = self.exec_shader_program(
            &self.gs_program,
            &self.gs_swizzle,
            &self.gs_uniform_f,
            self.regs[0x280],
            [self.regs[0x281], self.regs[0x282], self.regs[0x283], self.regs[0x284]],
            self.regs[0x28A] & 0xFFF,
            &gs_in,
            true,
        );
        tris
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_gs_draw(
        &mut self,
        indexed: bool,
        num_verts: usize,
        base_paddr: u32,
        index_vaddr: u32,
        index_short: bool,
        vert_offset: u32,
        fb_vaddr: u32,
        depth_vaddr: u32,
        fb_w: u32,
        fb_h: u32,
        fb_fmt: u32,
        mem: &mut Memory3ds,
    ) {
        let vs_out_num = ((self.regs[0x24A] & 0xF) as usize + 1).clamp(1, 16);
        let gs_mode = self.regs[0x252] & 0xFF;
        let input_to_uniform = ((self.regs[0x289] >> 8) & 0xFF) != 0;

        let vtx_layout = self.prepare_vertex_layout(base_paddr);
        let mut all_tris: Vec<(OutputVertex, OutputVertex, OutputVertex)> = Vec::new();
        if gs_mode == 2 && input_to_uniform {
            // FixedPrimitive mode (particles/sprites): buffer into gs_uniform_f[start_index..]
            let vtx_per_prim = (((self.regs[0x252] >> 8) & 0xF) as usize + 1).max(1);
            let start_idx = ((self.regs[0x252] >> 16) & 0xFF) as usize;
            let mut cur_vtx = 0usize;
            for i in 0..num_verts {
                let v_idx = if indexed {
                    if index_short {
                        mem.read16(index_vaddr.wrapping_add((i * 2) as u32)) as u32
                    } else {
                        mem.read8(index_vaddr.wrapping_add(i as u32)) as u32
                    }
                } else {
                    vert_offset.wrapping_add(i as u32)
                };
                let attrs = self.load_vertex_attributes_fast(&vtx_layout, v_idx, mem);
                let vs_out = self.run_vs_raw_output(&attrs);
                let u_base = start_idx + cur_vtx * vs_out_num;
                for k in 0..vs_out_num {
                    if u_base + k < 96 {
                        self.gs_uniform_f[u_base + k] = vs_out[k];
                    }
                }
                cur_vtx += 1;
                if cur_vtx >= vtx_per_prim {
                    cur_vtx = 0;
                    let empty = [[0.0f32; 4]; 16];
                    let (_, tris) = self.exec_shader_program(
                        &self.gs_program,
                        &self.gs_swizzle,
                        &self.gs_uniform_f,
                        self.regs[0x280],
                        [self.regs[0x281], self.regs[0x282], self.regs[0x283], self.regs[0x284]],
                        self.regs[0x28A] & 0xFFF,
                        &empty,
                        true,
                    );
                    all_tris.extend(tris);
                }
            }
        } else {
            // Point mode (default GS mode): accumulate vs_out_num attributes until gs_in_num filled
            let gs_in_num = ((self.regs[0x289] & 0xF) as usize + 1).clamp(1, 16);
            let mut buf = [[0.0f32; 4]; 16];
            let mut cursor = 0usize;
            for i in 0..num_verts {
                let v_idx = if indexed {
                    if index_short {
                        mem.read16(index_vaddr.wrapping_add((i * 2) as u32)) as u32
                    } else {
                        mem.read8(index_vaddr.wrapping_add(i as u32)) as u32
                    }
                } else {
                    vert_offset.wrapping_add(i as u32)
                };
                let attrs = self.load_vertex_attributes_fast(&vtx_layout, v_idx, mem);
                let vs_out = self.run_vs_raw_output(&attrs);
                for k in 0..vs_out_num {
                    if cursor < 16 {
                        buf[cursor] = vs_out[k];
                        cursor += 1;
                    }
                }
                if cursor >= gs_in_num {
                    cursor = 0;
                    all_tris.extend(self.run_gs_on_single_input(&buf));
                }
            }
        }
        if self.vk.is_some() && !all_tris.is_empty() {
            let mut flat = Vec::with_capacity(all_tris.len() * 3);
            for &(a, b, c) in &all_tris {
                flat.push(a);
                flat.push(b);
                flat.push(c);
            }
            if self.try_draw_vulkan(&flat, 0, fb_vaddr, depth_vaddr, fb_w, fb_h, mem) {
                return;
            }
        }
        for (a, b, c) in all_tris {
            self.rasterize_triangle(a, b, c, fb_vaddr, depth_vaddr, fb_w, fb_h, fb_fmt, mem);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_shader_program(
        &self,
        program: &[u32],
        swizzle_tbl: &[u32],
        uniform_f: &[[f32; 4]; 96],
        bool_uniforms: u32,
        int_uniforms: [u32; 4],
        entry_pc: u32,
        input: &[[f32; 4]; 16],
        is_gs: bool,
    ) -> ([[f32; 4]; 16], Vec<(OutputVertex, OutputVertex, OutputVertex)>) {
        let mut temp = [[0.0f32; 4]; 16];
        let mut output = [[0.0f32; 4]; 16];
        let mut addr_reg = [0i32; 3];
        let mut cond_code = [false; 2];

        let mut if_stack = [(0u32, 0u32); 16];
        let mut if_sp = 0usize;
        let mut call_stack = [(0u32, 0u32); 16];
        let mut call_sp = 0usize;
        let mut loop_stack = [(0u32, 0u32, 0u8, 0u8, 0i32); 8];
        let mut loop_sp = 0usize;

        // Geometry shader emit state
        let mut emit_buf: [OutputVertex; 3] = Default::default();
        let mut emit_vid: usize = 0;
        let mut emit_prim = false;
        let mut emit_winding = false;
        let mut emitted_tris: Vec<(OutputVertex, OutputVertex, OutputVertex)> = Vec::new();

        let mut pc = entry_pc;
        let mut steps = 0usize;

        let read_src = |src: u32, idx_mode: u32, temp: &[[f32; 4]; 16], addr_reg: &[i32; 3]| -> [f32; 4] {
            if src < 0x10 {
                input[src as usize]
            } else if src < 0x20 {
                temp[(src - 0x10) as usize]
            } else {
                let mut u_idx = (src - 0x20) as i32;
                if idx_mode != 0 && idx_mode <= 3 {
                    let off = addr_reg[(idx_mode - 1) as usize].clamp(-128, 127);
                    u_idx = (u_idx + off) & 0x7F;
                }
                if (0..96).contains(&u_idx) {
                    uniform_f[u_idx as usize]
                } else {
                    [1.0, 1.0, 1.0, 1.0]
                }
            }
        };

        let swizzle_vec = |v: [f32; 4], sel_bits: u32, neg: bool| -> [f32; 4] {
            let mut out = [
                v[((sel_bits >> 6) & 3) as usize],
                v[((sel_bits >> 4) & 3) as usize],
                v[((sel_bits >> 2) & 3) as usize],
                v[(sel_bits & 3) as usize],
            ];
            if neg {
                for c in &mut out {
                    *c = -*c;
                }
            }
            out
        };

        let write_dest = |dest: u32, mask: u32, val: [f32; 4], output: &mut [[f32; 4]; 16], temp: &mut [[f32; 4]; 16]| {
            let slot = if dest < 0x10 {
                &mut output[dest as usize]
            } else if dest < 0x20 {
                &mut temp[(dest - 0x10) as usize]
            } else {
                return;
            };
            if (mask & 8) != 0 { slot[0] = val[0]; }
            if (mask & 4) != 0 { slot[1] = val[1]; }
            if (mask & 2) != 0 { slot[2] = val[2]; }
            if (mask & 1) != 0 { slot[3] = val[3]; }
        };

        let eval_cond = |instr: u32, cc: [bool; 2]| -> bool {
            let op = (instr >> 22) & 3;
            let refx = ((instr >> 25) & 1) != 0;
            let refy = ((instr >> 24) & 1) != 0;
            let rx = cc[0] == refx;
            let ry = cc[1] == refy;
            match op {
                0 => rx || ry,
                1 => rx && ry,
                2 => rx,
                _ => ry,
            }
        };

        while steps < 1024 && (pc as usize) < program.len() {
            steps += 1;
            let instr = program[pc as usize];
            let op = instr >> 26;
            let mut do_break = false;

            if op >= 0x30 {
                let is_madi = op < 0x38;
                let opdesc = (instr & 0x1F) as usize;
                let sw = swizzle_tbl[opdesc];
                let dmask = sw & 0xF;
                let dest = (instr >> 24) & 0x1F;
                let idx_mode = (instr >> 22) & 3;
                let (s1_id, s2_id, s3_id) = if is_madi {
                    ((instr >> 17) & 0x1F, (instr >> 12) & 0x1F, (instr >> 5) & 0x7F)
                } else {
                    ((instr >> 17) & 0x1F, (instr >> 10) & 0x7F, (instr >> 5) & 0x1F)
                };
                let v1 = swizzle_vec(read_src(s1_id, 0, &temp, &addr_reg), (sw >> 5) & 0xFF, ((sw >> 4) & 1) != 0);
                let v2 = swizzle_vec(
                    read_src(s2_id, if is_madi { 0 } else { idx_mode }, &temp, &addr_reg),
                    (sw >> 14) & 0xFF,
                    ((sw >> 13) & 1) != 0,
                );
                let v3 = swizzle_vec(
                    read_src(s3_id, if is_madi { idx_mode } else { 0 }, &temp, &addr_reg),
                    (sw >> 23) & 0xFF,
                    ((sw >> 22) & 1) != 0,
                );
                let res = [
                    pica_mul(v1[0], v2[0]) + v3[0],
                    pica_mul(v1[1], v2[1]) + v3[1],
                    pica_mul(v1[2], v2[2]) + v3[2],
                    pica_mul(v1[3], v2[3]) + v3[3],
                ];
                write_dest(dest, dmask, res, &mut output, &mut temp);
            } else {
                let opdesc = (instr & 0x7F) as usize;
                let sw = swizzle_tbl[opdesc];
                let dmask = sw & 0xF;
                let dest = (instr >> 21) & 0x1F;
                let idx_mode = (instr >> 19) & 3;
                let is_inv = matches!(op, 0x18..=0x1B);
                let (s1_id, s2_id) = if is_inv {
                    ((instr >> 14) & 0x1F, (instr >> 7) & 0x7F)
                } else {
                    ((instr >> 12) & 0x7F, (instr >> 7) & 0x1F)
                };

                match op {
                    0x00..=0x1B | 0x2E | 0x2F => {
                        let v1 = swizzle_vec(
                            read_src(s1_id, if is_inv { 0 } else { idx_mode }, &temp, &addr_reg),
                            (sw >> 5) & 0xFF,
                            ((sw >> 4) & 1) != 0,
                        );
                        let v2 = swizzle_vec(
                            read_src(s2_id, if is_inv { idx_mode } else { 0 }, &temp, &addr_reg),
                            (sw >> 14) & 0xFF,
                            ((sw >> 13) & 1) != 0,
                        );
                        match op {
                            0x00 => write_dest(dest, dmask, [v1[0] + v2[0], v1[1] + v2[1], v1[2] + v2[2], v1[3] + v2[3]], &mut output, &mut temp),
                            0x01 => {
                                let d = pica_mul(v1[0], v2[0]) + pica_mul(v1[1], v2[1]) + pica_mul(v1[2], v2[2]);
                                write_dest(dest, dmask, [d; 4], &mut output, &mut temp);
                            }
                            0x02 => {
                                let d = pica_mul(v1[0], v2[0]) + pica_mul(v1[1], v2[1]) + pica_mul(v1[2], v2[2]) + pica_mul(v1[3], v2[3]);
                                write_dest(dest, dmask, [d; 4], &mut output, &mut temp);
                            }
                            0x03 | 0x18 => {
                                let d = pica_mul(v1[0], v2[0]) + pica_mul(v1[1], v2[1]) + pica_mul(v1[2], v2[2]) + v2[3];
                                write_dest(dest, dmask, [d; 4], &mut output, &mut temp);
                            }
                            0x04 | 0x19 => write_dest(dest, dmask, [1.0, pica_mul(v1[1], v2[1]), v1[2], v2[3]], &mut output, &mut temp),
                            0x05 => write_dest(dest, dmask, [v1[0].exp2(); 4], &mut output, &mut temp),
                            0x06 => write_dest(dest, dmask, [v1[0].log2(); 4], &mut output, &mut temp),
                            0x08 => write_dest(dest, dmask, [pica_mul(v1[0], v2[0]), pica_mul(v1[1], v2[1]), pica_mul(v1[2], v2[2]), pica_mul(v1[3], v2[3])], &mut output, &mut temp),
                            0x09 | 0x1A => write_dest(dest, dmask, [
                                if v1[0] >= v2[0] { 1.0 } else { 0.0 },
                                if v1[1] >= v2[1] { 1.0 } else { 0.0 },
                                if v1[2] >= v2[2] { 1.0 } else { 0.0 },
                                if v1[3] >= v2[3] { 1.0 } else { 0.0 },
                            ], &mut output, &mut temp),
                            0x0A | 0x1B => write_dest(dest, dmask, [
                                if v1[0] < v2[0] { 1.0 } else { 0.0 },
                                if v1[1] < v2[1] { 1.0 } else { 0.0 },
                                if v1[2] < v2[2] { 1.0 } else { 0.0 },
                                if v1[3] < v2[3] { 1.0 } else { 0.0 },
                            ], &mut output, &mut temp),
                            0x0B => write_dest(dest, dmask, [v1[0].floor(), v1[1].floor(), v1[2].floor(), v1[3].floor()], &mut output, &mut temp),
                            0x0C => write_dest(dest, dmask, [v1[0].max(v2[0]), v1[1].max(v2[1]), v1[2].max(v2[2]), v1[3].max(v2[3])], &mut output, &mut temp),
                            0x0D => write_dest(dest, dmask, [v1[0].min(v2[0]), v1[1].min(v2[1]), v1[2].min(v2[2]), v1[3].min(v2[3])], &mut output, &mut temp),
                            0x0E => {
                                let r = if v1[0] != 0.0 { 1.0 / v1[0] } else { 0.0 };
                                write_dest(dest, dmask, [r; 4], &mut output, &mut temp);
                            }
                            0x0F => {
                                let r = if v1[0] > 0.0 { 1.0 / v1[0].sqrt() } else { 0.0 };
                                write_dest(dest, dmask, [r; 4], &mut output, &mut temp);
                            }
                            0x12 => {
                                if (dmask & 8) != 0 { addr_reg[0] = v1[0] as i32; }
                                if (dmask & 4) != 0 { addr_reg[1] = v1[1] as i32; }
                            }
                            0x13 => write_dest(dest, dmask, v1, &mut output, &mut temp),
                            0x2E | 0x2F => {
                                let cmp_x = (instr >> 24) & 7;
                                let cmp_y = (instr >> 21) & 7;
                                let do_cmp = |a: f32, b: f32, mode: u32| match mode {
                                    0 => a == b,
                                    1 => a != b,
                                    2 => a < b,
                                    3 => a <= b,
                                    4 => a > b,
                                    5 => a >= b,
                                    _ => true,
                                };
                                cond_code[0] = do_cmp(v1[0], v2[0], cmp_x);
                                cond_code[1] = do_cmp(v1[1], v2[1], cmp_y);
                            }
                            _ => {}
                        }
                    }
                    0x20 => do_break = true, // BREAK
                    0x21 => {}               // NOP
                    0x22 => break,           // END
                    0x23 => {
                        // BREAKC
                        if eval_cond(instr, cond_code) {
                            do_break = true;
                        }
                    }
                    0x24 => {
                        let dst_off = (instr >> 10) & 0xFFF;
                        let num = instr & 0xFF;
                        if call_sp < call_stack.len() {
                            call_stack[call_sp] = (dst_off + num, pc + 1);
                            call_sp += 1;
                        }
                        pc = dst_off.wrapping_sub(1);
                    }
                    0x25 => {
                        if eval_cond(instr, cond_code) {
                            let dst_off = (instr >> 10) & 0xFFF;
                            let num = instr & 0xFF;
                            if call_sp < call_stack.len() {
                                call_stack[call_sp] = (dst_off + num, pc + 1);
                                call_sp += 1;
                            }
                            pc = dst_off.wrapping_sub(1);
                        }
                    }
                    0x26 => {
                        let bid = (instr >> 22) & 0xF;
                        if ((bool_uniforms >> bid) & 1) != 0 {
                            let dst_off = (instr >> 10) & 0xFFF;
                            let num = instr & 0xFF;
                            if call_sp < call_stack.len() {
                                call_stack[call_sp] = (dst_off + num, pc + 1);
                                call_sp += 1;
                            }
                            pc = dst_off.wrapping_sub(1);
                        }
                    }
                    0x27 => {
                        let bid = (instr >> 22) & 0xF;
                        let dst_off = (instr >> 10) & 0xFFF;
                        let num = instr & 0xFF;
                        if ((bool_uniforms >> bid) & 1) != 0 {
                            if if_sp < if_stack.len() {
                                if_stack[if_sp] = (dst_off, dst_off + num);
                                if_sp += 1;
                            }
                        } else {
                            pc = dst_off.wrapping_sub(1);
                        }
                    }
                    0x28 => {
                        let dst_off = (instr >> 10) & 0xFFF;
                        let num = instr & 0xFF;
                        if eval_cond(instr, cond_code) {
                            if if_sp < if_stack.len() {
                                if_stack[if_sp] = (dst_off, dst_off + num);
                                if_sp += 1;
                            }
                        } else {
                            pc = dst_off.wrapping_sub(1);
                        }
                    }
                    0x29 => {
                        let iid = ((instr >> 22) & 3) as usize;
                        let iv = int_uniforms[iid];
                        let count = (iv & 0xFF) as u8;
                        let start = ((iv >> 8) & 0xFF) as i32;
                        let inc = ((iv >> 16) & 0xFF) as u8;
                        let dst_off = (instr >> 10) & 0xFFF;
                        if loop_sp < loop_stack.len() {
                            loop_stack[loop_sp] = (pc + 1, dst_off + 1, count, inc, addr_reg[2]);
                            loop_sp += 1;
                        }
                        addr_reg[2] = start;
                    }
                    0x2A => {
                        // EMIT (Geometry Shader) — compact by `gs.output_mask` (`regs[0x28D]`)
                        if is_gs {
                            let vtx = self.pack_output_vertex(&output, self.regs[0x28D] & 0xFFFF);
                            if emit_vid < 3 {
                                emit_buf[emit_vid] = vtx;
                            }
                            if emit_prim {
                                if emit_winding {
                                    emitted_tris.push((emit_buf[1], emit_buf[0], emit_buf[2]));
                                } else {
                                    emitted_tris.push((emit_buf[0], emit_buf[1], emit_buf[2]));
                                }
                                emit_prim = false;
                                emit_winding = false;
                            }
                        }
                    }
                    0x2B => {
                        // SETEMIT (Geometry Shader)
                        emit_vid = ((instr >> 24) & 3) as usize;
                        emit_prim = ((instr >> 23) & 1) != 0;
                        emit_winding = ((instr >> 22) & 1) != 0;
                    }
                    0x2C => {
                        if eval_cond(instr, cond_code) {
                            pc = ((instr >> 10) & 0xFFF).wrapping_sub(1);
                        }
                    }
                    0x2D => {
                        let bid = (instr >> 22) & 0xF;
                        let inv = (instr & 1) != 0;
                        let val = ((bool_uniforms >> bid) & 1) != 0;
                        if val == !inv {
                            pc = ((instr >> 10) & 0xFFF).wrapping_sub(1);
                        }
                    }
                    _ => {}
                }
            }

            if do_break {
                if loop_sp > 0 {
                    loop_sp -= 1;
                    let (_, end_pc, _, _, prev_al) = loop_stack[loop_sp];
                    addr_reg[2] = prev_al;
                    pc = end_pc;
                    continue;
                }
            }

            pc = pc.wrapping_add(1);
            while if_sp > 0 {
                let (else_pc, end_pc) = if_stack[if_sp - 1];
                if pc == else_pc {
                    pc = end_pc;
                    if_sp -= 1;
                } else {
                    break;
                }
            }
            while loop_sp > 0 {
                let (entry_pc, end_pc, rem, inc, prev_al) = &mut loop_stack[loop_sp - 1];
                if pc == *end_pc {
                    if *rem > 0 {
                        *rem -= 1;
                        addr_reg[2] = addr_reg[2].wrapping_add(*inc as i32);
                        pc = *entry_pc;
                        break;
                    } else {
                        addr_reg[2] = *prev_al;
                        loop_sp -= 1;
                    }
                } else {
                    break;
                }
            }
            while call_sp > 0 {
                let (end_pc, ret_pc) = call_stack[call_sp - 1];
                if pc == end_pc {
                    pc = ret_pc;
                    call_sp -= 1;
                } else {
                    break;
                }
            }
        }
        (output, emitted_tris)
    }

    #[allow(clippy::too_many_arguments)]
    fn rasterize_triangle(
        &mut self,
        v0: OutputVertex,
        v1: OutputVertex,
        v2: OutputVertex,
        fb_vaddr: u32,
        depth_vaddr: u32,
        fb_w: u32,
        fb_h: u32,
        fb_fmt: u32,
        mem: &mut Memory3ds,
    ) {
        // Near-plane clipping (`z <= 0` and `w > 0` in PICA200 clip space: -w <= z <= 0)
        // Clip against w >= 1e-4 so triangles crossing behind the camera never explode across screen.
        const W_EPS: f32 = 1e-4;
        let in0 = v0.pos[3] >= W_EPS;
        let in1 = v1.pos[3] >= W_EPS;
        let in2 = v2.pos[3] >= W_EPS;
        if !in0 && !in1 && !in2 {
            return;
        }
        if in0 && in1 && in2 {
            self.rasterize_clipped_tri(v0, v1, v2, fb_vaddr, depth_vaddr, fb_w, fb_h, fb_fmt, mem);
            return;
        }
        let lerp_v = |a: &OutputVertex, b: &OutputVertex, t: f32| -> OutputVertex {
            let mut o = OutputVertex::default();
            for i in 0..4 {
                o.pos[i] = a.pos[i] + (b.pos[i] - a.pos[i]) * t;
                o.color[i] = a.color[i] + (b.color[i] - a.color[i]) * t;
            }
            for i in 0..2 {
                o.tc0[i] = a.tc0[i] + (b.tc0[i] - a.tc0[i]) * t;
                o.tc1[i] = a.tc1[i] + (b.tc1[i] - a.tc1[i]) * t;
                o.tc2[i] = a.tc2[i] + (b.tc2[i] - a.tc2[i]) * t;
            }
            o.tc0_w = a.tc0_w + (b.tc0_w - a.tc0_w) * t;
            o
        };
        let poly_in = [v0, v1, v2];
        let mut poly_out: [OutputVertex; 4] = Default::default();
        let mut out_len = 0usize;
        for i in 0..3 {
            let a = &poly_in[i];
            let b = &poly_in[(i + 1) % 3];
            let da = a.pos[3] - W_EPS;
            let db = b.pos[3] - W_EPS;
            if da >= 0.0 {
                poly_out[out_len] = *a;
                out_len += 1;
            }
            if (da >= 0.0) != (db >= 0.0) {
                let t = da / (da - db);
                poly_out[out_len] = lerp_v(a, b, t);
                out_len += 1;
            }
        }
        if out_len >= 3 {
            self.rasterize_clipped_tri(poly_out[0], poly_out[1], poly_out[2], fb_vaddr, depth_vaddr, fb_w, fb_h, fb_fmt, mem);
            if out_len == 4 {
                self.rasterize_clipped_tri(poly_out[0], poly_out[2], poly_out[3], fb_vaddr, depth_vaddr, fb_w, fb_h, fb_fmt, mem);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rasterize_clipped_tri(
        &mut self,
        v0: OutputVertex,
        v1: OutputVertex,
        v2: OutputVertex,
        fb_vaddr: u32,
        depth_vaddr: u32,
        fb_w: u32,
        fb_h: u32,
        fb_fmt: u32,
        mem: &mut Memory3ds,
    ) {
        let half_x = f24_to_f32(self.regs[0x041]);
        let half_y = f24_to_f32(self.regs[0x043]);
        if half_x.abs() < 0.5 || half_y.abs() < 0.5 {
            return;
        }
        let corner = self.regs[0x068];
        // Signed 10-bit viewport corner
        let vp_x = (((corner & 0x3FF) << 22) as i32 >> 22) as f32;
        let vp_y = ((((corner >> 16) & 0x3FF) << 22) as i32 >> 22) as f32;

        let to_screen = |v: &OutputVertex| -> (f32, f32, f32, f32) {
            let inv_w = 1.0 / v.pos[3];
            let sx = (v.pos[0] * inv_w + 1.0) * half_x + vp_x;
            let sy = (v.pos[1] * inv_w + 1.0) * half_y + vp_y;
            let sz = v.pos[2] * inv_w;
            (sx, sy, sz, inv_w)
        };

        let (x0, y0, z0, iw0) = to_screen(&v0);
        let (x1, y1, z1, iw1) = to_screen(&v1);
        let (x2, y2, z2, iw2) = to_screen(&v2);

        let area = (x1 - x0) * (y2 - y0) - (y1 - y0) * (x2 - x0);
        if area.abs() < 1e-4 {
            return;
        }
        let cull = self.regs[0x040] & 3;
        if (cull == 1 && area > 0.0) || (cull == 2 && area < 0.0) {
            return;
        }

        let min_x = x0.min(x1).min(x2).floor().max(0.0) as i32;
        let max_x = x0.max(x1).max(x2).ceil().min((fb_w - 1) as f32) as i32;
        let min_y = y0.min(y1).min(y2).floor().max(0.0) as i32;
        let max_y = y0.max(y1).max(y2).ceil().min((fb_h - 1) as f32) as i32;
        if min_x > max_x || min_y > max_y {
            return;
        }

        self.triangles_drawn = self.triangles_drawn.wrapping_add(1);
        let bpp = fmt_bpp(fb_fmt);
        let blend_en = ((self.regs[0x100] >> 8) & 1) != 0;
        let blend_reg = self.regs[0x101];
        let blend_const = self.regs[0x103];
        let alpha_test = self.regs[0x104];
        let alpha_test_en = (alpha_test & 1) != 0;
        let alpha_func = (alpha_test >> 4) & 7;
        let alpha_ref = ((alpha_test >> 8) & 0xFF) as u8;
        let depth_mask = self.regs[0x107];
        let depth_test_en = (depth_mask & 1) != 0 && depth_vaddr != 0;
        let depth_write_en = ((depth_mask >> 12) & 1) != 0 && depth_vaddr != 0;
        let depth_func = (depth_mask >> 4) & 7;
        let depth_fmt = self.regs[0x116] & 3;
        let depth_max = if depth_fmt >= 2 { 16_777_215.0f32 } else { 65535.0f32 };
        let depth_scale = f24_to_f32(self.regs[0x04D]);
        let depth_offset = f24_to_f32(self.regs[0x04E]);
        let w_buffering = (self.regs[0x06D] & 1) == 0;
        let tex2_use_tc1 = ((self.regs[0x080] >> 13) & 1) != 0;
        let color_mask_r = ((depth_mask >> 8) & 1) != 0;
        let color_mask_g = ((depth_mask >> 9) & 1) != 0;
        let color_mask_b = ((depth_mask >> 10) & 1) != 0;
        let color_mask_a = ((depth_mask >> 11) & 1) != 0;
        let any_color_write = (self.regs[0x113] & 0xF) != 0
            && (color_mask_r || color_mask_g || color_mask_b || color_mask_a);
        let tex_cfg = self.regs[0x080];
        let tex0_en = (tex_cfg & 1) != 0;
        let tex1_en = (tex_cfg & 2) != 0;
        let tex2_en = (tex_cfg & 4) != 0;

        // Pre-fetch texture unit descriptors & decoded RGBA8 buffers once per triangle (10x-20x speedup!)
        let tex0_desc = if tex0_en { self.tex_unit_desc(0) } else { None };
        let tex1_desc = if tex1_en { self.tex_unit_desc(1) } else { None };
        let tex2_desc = if tex2_en { self.tex_unit_desc(2) } else { None };
        let tex0_rgba = tex0_desc.map(|td| self.get_decoded_texture(&td, mem));
        let tex1_rgba = tex1_desc.map(|td| self.get_decoded_texture(&td, mem));
        let tex2_rgba = tex2_desc.map(|td| self.get_decoded_texture(&td, mem));

        // Determine how many TEV stages are actually active (skip pure pass-through tail)
        const STAGE_BASES: [usize; 6] = [0x0C0, 0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8];
        let mut active_tev_stages = 6usize;
        while active_tev_stages > 1 {
            let b = STAGE_BASES[active_tev_stages - 1];
            let s = self.regs[b];
            let m = self.regs[b + 1];
            let o = self.regs[b + 2];
            let sc = self.regs[b + 4];
            if (o & 0xF) == 0
                && ((o >> 16) & 0xF) == 0
                && (s & 0xF) == 0xF
                && ((s >> 16) & 0xF) == 0xF
                && (m & 0xF) == 0
                && ((m >> 12) & 7) == 0
                && (sc & 3) == 0
                && ((sc >> 16) & 3) == 0
            {
                active_tev_stages -= 1;
            } else {
                break;
            }
        }

        // Scissor test (`regs[0x065]` mode, `0x066` min, `0x067` max)
        let scissor_mode = self.regs[0x065] & 3;
        let sc_min_x = (self.regs[0x066] & 0x3FF) as i32;
        let sc_min_y = ((self.regs[0x066] >> 16) & 0x3FF) as i32;
        let sc_max_x = (self.regs[0x067] & 0x3FF) as i32;
        let sc_max_y = ((self.regs[0x067] >> 16) & 0x3FF) as i32;

        let (y_start, y_end, x_start, x_end) = if scissor_mode == 3 {
            (
                min_y.max(sc_min_y),
                max_y.min(sc_max_y),
                min_x.max(sc_min_x),
                max_x.min(sc_max_x),
            )
        } else {
            (min_y, max_y, min_x, max_x)
        };
        if x_start > x_end || y_start > y_end {
            return;
        }

        // Exact 28.4 fixed-point edge functions with top-left fill rule (matches PICA200
        // hardware): eliminates both inter-triangle cracks and double-blended diagonal seams.
        let ix0 = (x0 * 16.0).round() as i64;
        let iy0 = (y0 * 16.0).round() as i64;
        let ix1 = (x1 * 16.0).round() as i64;
        let iy1 = (y1 * 16.0).round() as i64;
        let ix2 = (x2 * 16.0).round() as i64;
        let iy2 = (y2 * 16.0).round() as i64;
        let area_fp = (ix1 - ix0) * (iy2 - iy0) - (iy1 - iy0) * (ix2 - ix0);
        if area_fp == 0 {
            return;
        }
        let sgn: i64 = if area_fp > 0 { 1 } else { -1 };
        let abs_area_fp = area_fp * sgn;
        let inv_area_fp = 1.0 / (abs_area_fp as f32);

        // Directed CCW edge (u -> v) in Y-up PICA200 coordinates: top-left iff (dy < 0) || (dy == 0 && dx < 0)
        let edge_bias = |ux: i64, uy: i64, vx: i64, vy: i64| -> i64 {
            let (dx, dy) = if sgn > 0 {
                (vx - ux, vy - uy)
            } else {
                (ux - vx, uy - vy)
            };
            if dy < 0 || (dy == 0 && dx < 0) { 0 } else { -1 }
        };
        let bias0 = edge_bias(ix1, iy1, ix2, iy2);
        let bias1 = edge_bias(ix2, iy2, ix0, iy0);
        let bias2 = edge_bias(ix0, iy0, ix1, iy1);

        let de0_dx = (iy1 - iy2) * 16 * sgn;
        let de1_dx = (iy2 - iy0) * 16 * sgn;
        let de2_dx = (iy0 - iy1) * 16 * sgn;
        let need_dst = blend_en || !(color_mask_r && color_mask_g && color_mask_b && color_mask_a);

        for py in y_start..=y_end {
            let py_fp = (py as i64) * 16 + 8;
            // PICA200 framebuffers are laid out bottom-to-top!
            let fb_y = (fb_h - 1).saturating_sub(py as u32);
            let px0_fp = (x_start as i64) * 16 + 8;
            let mut e0 = ((ix1 - px0_fp) * (iy2 - py_fp) - (iy1 - py_fp) * (ix2 - px0_fp)) * sgn;
            let mut e1 = ((ix2 - px0_fp) * (iy0 - py_fp) - (iy2 - py_fp) * (ix0 - px0_fp)) * sgn;
            let mut e2 = ((ix0 - px0_fp) * (iy1 - py_fp) - (iy0 - py_fp) * (ix1 - px0_fp)) * sgn;

            for px in x_start..=x_end {
                if (e0 + bias0) >= 0 && (e1 + bias1) >= 0 && (e2 + bias2) >= 0 {
                    let w0 = (e0 as f32) * inv_area_fp;
                    let w1 = (e1 as f32) * inv_area_fp;
                    let w2 = (e2 as f32) * inv_area_fp;
                    if scissor_mode == 1
                        && px >= sc_min_x
                        && px <= sc_max_x
                        && py >= sc_min_y
                        && py <= sc_max_y
                    {
                        e0 += de0_dx;
                        e1 += de1_dx;
                        e2 += de2_dx;
                        continue;
                    }

                    // Depth test (PICA200 Z-buffer or W-buffer)
                    let z_over_w = w0 * z0 + w1 * z1 + w2 * z2;
                    let denom = w0 * iw0 + w1 * iw1 + w2 * iw2;
                    let inv_d = if denom > 1e-8 { 1.0 / denom } else { 1.0 };
                    let mut depth_raw = z_over_w * depth_scale + depth_offset;
                    if w_buffering {
                        depth_raw *= inv_d;
                    }
                    let depth_f = depth_raw.clamp(0.0, 1.0);
                    let new_d = (depth_f * depth_max) as u32;
                    if depth_test_en {
                        let cur_d = read_depth(mem, depth_vaddr, px as u32, fb_y, fb_w, depth_fmt);
                        let pass = match depth_func {
                            0 => false,
                            1 => true,
                            2 => new_d == cur_d,
                            3 => new_d != cur_d,
                            4 => new_d < cur_d,
                            5 => new_d <= cur_d,
                            6 => new_d > cur_d,
                            _ => new_d >= cur_d,
                        };
                        if !pass {
                            e0 += de0_dx;
                            e1 += de1_dx;
                            e2 += de2_dx;
                            continue;
                        }
                    }

                    // Perspective-correct interpolation
                    let bw0 = w0 * iw0 * inv_d;
                    let bw1 = w1 * iw1 * inv_d;
                    let bw2 = w2 * iw2 * inv_d;

                    let prim = [
                        ((bw0 * v0.color[0] + bw1 * v1.color[0] + bw2 * v2.color[0]).clamp(0.0, 1.0) * 255.0) as u8,
                        ((bw0 * v0.color[1] + bw1 * v1.color[1] + bw2 * v2.color[1]).clamp(0.0, 1.0) * 255.0) as u8,
                        ((bw0 * v0.color[2] + bw1 * v1.color[2] + bw2 * v2.color[2]).clamp(0.0, 1.0) * 255.0) as u8,
                        ((bw0 * v0.color[3] + bw1 * v1.color[3] + bw2 * v2.color[3]).clamp(0.0, 1.0) * 255.0) as u8,
                    ];

                    let tex0 = if let (Some(td), Some(rgba)) = (&tex0_desc, &tex0_rgba) {
                        let mut u = bw0 * v0.tc0[0] + bw1 * v1.tc0[0] + bw2 * v2.tc0[0];
                        let mut v = bw0 * v0.tc0[1] + bw1 * v1.tc0[1] + bw2 * v2.tc0[1];
                        if td.is_proj {
                            let tc0_w = bw0 * v0.tc0_w + bw1 * v1.tc0_w + bw2 * v2.tc0_w;
                            if tc0_w.abs() > 1e-6 {
                                u /= tc0_w;
                                v /= tc0_w;
                            }
                        }
                        sample_cached_tex(td, rgba, u, v)
                    } else {
                        [255, 255, 255, 255]
                    };
                    let tex1 = if let (Some(td), Some(rgba)) = (&tex1_desc, &tex1_rgba) {
                        let u = bw0 * v0.tc1[0] + bw1 * v1.tc1[0] + bw2 * v2.tc1[0];
                        let v = bw0 * v0.tc1[1] + bw1 * v1.tc1[1] + bw2 * v2.tc1[1];
                        sample_cached_tex(td, rgba, u, v)
                    } else {
                        [255, 255, 255, 255]
                    };
                    let tex2 = if let (Some(td), Some(rgba)) = (&tex2_desc, &tex2_rgba) {
                        let (u, v) = if tex2_use_tc1 {
                            (
                                bw0 * v0.tc1[0] + bw1 * v1.tc1[0] + bw2 * v2.tc1[0],
                                bw0 * v0.tc1[1] + bw1 * v1.tc1[1] + bw2 * v2.tc1[1],
                            )
                        } else {
                            (
                                bw0 * v0.tc2[0] + bw1 * v1.tc2[0] + bw2 * v2.tc2[0],
                                bw0 * v0.tc2[1] + bw1 * v1.tc2[1] + bw2 * v2.tc2[1],
                            )
                        };
                        sample_cached_tex(td, rgba, u, v)
                    } else {
                        [255, 255, 255, 255]
                    };

                    let mut frag = self.eval_tev(prim, tex0, tex1, tex2, active_tev_stages);

                    if alpha_test_en {
                        let a = frag[3];
                        let pass = match alpha_func {
                            0 => false,
                            1 => true,
                            2 => a == alpha_ref,
                            3 => a != alpha_ref,
                            4 => a < alpha_ref,
                            5 => a <= alpha_ref,
                            6 => a > alpha_ref,
                            _ => a >= alpha_ref,
                        };
                        if !pass {
                            e0 += de0_dx;
                            e1 += de1_dx;
                            e2 += de2_dx;
                            continue;
                        }
                    }

                    if depth_write_en {
                        write_depth(mem, depth_vaddr, px as u32, fb_y, fb_w, depth_fmt, new_d);
                    }

                    if any_color_write {
                        let off = morton_offset(px as u32, fb_y, fb_w, bpp);
                        let addr = fb_vaddr.wrapping_add(off);
                        let dst_px = if need_dst {
                            let (dr, dg, db, da) = read_int_pixel(mem, addr, fb_fmt);
                            [dr, dg, db, da]
                        } else {
                            [0, 0, 0, 255]
                        };
                        if blend_en {
                            frag = blend_frag(frag, dst_px, blend_reg, blend_const);
                        }
                        let out_r = if color_mask_r { frag[0] } else { dst_px[0] };
                        let out_g = if color_mask_g { frag[1] } else { dst_px[1] };
                        let out_b = if color_mask_b { frag[2] } else { dst_px[2] };
                        let out_a = if color_mask_a { frag[3] } else { dst_px[3] };
                        write_int_pixel(mem, addr, fb_fmt, out_r, out_g, out_b, out_a);
                    }
                }
                e0 += de0_dx;
                e1 += de1_dx;
                e2 += de2_dx;
            }
        }
    }

    fn tex_unit_desc(&self, unit: usize) -> Option<TexUnitDesc> {
        let (base, fmt_reg) = match unit {
            0 => (0x081, 0x08E),
            1 => (0x091, 0x096),
            _ => (0x099, 0x09E),
        };
        let dim = self.regs[base + 1];
        let h = dim & 0x7FF;
        let w = (dim >> 16) & 0x7FF;
        let paddr = (self.regs[base + 4] & 0x0FFF_FFFF) << 3;
        if w == 0 || h == 0 || paddr == 0 {
            return None;
        }
        let param = self.regs[base + 2];
        let border = self.regs[base];
        Some(TexUnitDesc {
            vaddr: Memory3ds::phys_to_virt(paddr),
            w,
            h,
            wrap_t: (param >> 8) & 7,
            wrap_s: (param >> 12) & 7,
            fmt: self.regs[fmt_reg] & 0xF,
            is_proj: unit == 0 && ((param >> 28) & 7) == 3,
            border_color: [
                (border & 0xFF) as u8,
                ((border >> 8) & 0xFF) as u8,
                ((border >> 16) & 0xFF) as u8,
                ((border >> 24) & 0xFF) as u8,
            ],
        })
    }

    pub(crate) fn get_decoded_texture(&mut self, td: &TexUnitDesc, mem: &mut Memory3ds) -> Arc<Vec<u8>> {
        self.get_decoded_texture_with_fp(td, mem).1
    }

    pub(crate) fn get_decoded_texture_with_fp(&mut self, td: &TexUnitDesc, mem: &mut Memory3ds) -> (u64, Arc<Vec<u8>>) {
        let raw_size = tex_raw_byte_size(td.w, td.h, td.fmt);
        let fp = fingerprint_tex_mem(mem, td.vaddr, raw_size);
        let key = (td.vaddr, td.w, td.h, td.fmt);
        if let Some(entry) = self.tex_cache.get(&key) {
            if entry.fingerprint == fp {
                return (fp, Arc::clone(&entry.rgba));
            }
        }
        if self.tex_cache.len() >= 384 {
            self.tex_cache.clear();
        }
        let rgba = Arc::new(decode_texture_rgba8(mem, td.vaddr, td.w, td.h, td.fmt));
        self.tex_cache.insert(
            key,
            CachedTexture {
                fingerprint: fp,
                rgba: Arc::clone(&rgba),
            },
        );
        (fp, rgba)
    }

    fn eval_tev(&self, prim: [u8; 4], tex0: [u8; 4], tex1: [u8; 4], tex2: [u8; 4], active_stages: usize) -> [u8; 4] {
        const STAGE_BASES: [usize; 6] = [0x0C0, 0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8];
        // Evaluate the 6-stage PICA200 TEV combiner pipeline
        let mut prev = [0u8; 4];
        let mut combiner_buffer = [0u8; 4];
        let buf_init = self.regs[0x0FD];
        let mut next_combiner_buffer = [
            (buf_init & 0xFF) as u8,
            ((buf_init >> 8) & 0xFF) as u8,
            ((buf_init >> 16) & 0xFF) as u8,
            ((buf_init >> 24) & 0xFF) as u8,
        ];
        let upd_reg = self.regs[0x0E0];

        for (stage_idx, &base) in STAGE_BASES.iter().take(active_stages).enumerate() {
            let sources = self.regs[base];
            let mods = self.regs[base + 1];
            let ops = self.regs[base + 2];
            let const_c = self.regs[base + 3];
            let scales = self.regs[base + 4];
            let c_rgba = [
                (const_c & 0xFF) as u8,
                ((const_c >> 8) & 0xFF) as u8,
                ((const_c >> 16) & 0xFF) as u8,
                ((const_c >> 24) & 0xFF) as u8,
            ];

            let pick_src = |id: u32| -> [u8; 4] {
                match id & 0xF {
                    0 => prim,
                    1 => [235, 235, 235, 255], // FragmentPrimaryColor (diffuse)
                    2 => [0, 0, 0, 0],         // FragmentSecondaryColor (specular)
                    3 => tex0,
                    4 => tex1,
                    5 => tex2,
                    0xD => combiner_buffer,
                    0xE => c_rgba,
                    _ => prev,
                }
            };

            let c_src0_raw = sources & 0xF;
            let c_src1_raw = (sources >> 4) & 0xF;
            let c_src2_raw = (sources >> 8) & 0xF;
            // PICA200 hardware quirk on TEV stage 0
            let c_src0 = if stage_idx == 0 && c_src0_raw == 0xF { c_src2_raw } else { c_src0_raw };
            let c_src1 = if stage_idx == 0 && c_src1_raw == 0xF { c_src2_raw } else { c_src1_raw };

            let c_in = [
                tev_color_mod((mods) & 0xF, pick_src(c_src0)),
                tev_color_mod((mods >> 4) & 0xF, pick_src(c_src1)),
                tev_color_mod((mods >> 8) & 0xF, pick_src(c_src2_raw)),
            ];
            let a_in = [
                tev_alpha_mod((mods >> 12) & 7, pick_src(sources >> 16)),
                tev_alpha_mod((mods >> 16) & 7, pick_src(sources >> 20)),
                tev_alpha_mod((mods >> 20) & 7, pick_src(sources >> 24)),
            ];

            let c_op = ops & 0xF;
            let a_op = (ops >> 16) & 0xF;
            let mut rgb = tev_combine_rgb(c_op, c_in);
            let mut alpha = if c_op == 7 {
                rgb[0]
            } else {
                tev_combine_a(a_op, a_in)
            };

            let c_scale = match scales & 3 {
                1 => 2u16,
                2 => 4u16,
                _ => 1u16,
            };
            let a_scale = match (scales >> 16) & 3 {
                1 => 2u16,
                2 => 4u16,
                _ => 1u16,
            };
            if c_scale > 1 {
                rgb[0] = ((rgb[0] as u16) * c_scale).min(255) as u8;
                rgb[1] = ((rgb[1] as u16) * c_scale).min(255) as u8;
                rgb[2] = ((rgb[2] as u16) * c_scale).min(255) as u8;
            }
            if a_scale > 1 {
                alpha = ((alpha as u16) * a_scale).min(255) as u8;
            }

            prev = [rgb[0], rgb[1], rgb[2], alpha];
            combiner_buffer = next_combiner_buffer;
            if stage_idx < 4 {
                if ((upd_reg >> (8 + stage_idx)) & 1) != 0 {
                    next_combiner_buffer[0] = prev[0];
                    next_combiner_buffer[1] = prev[1];
                    next_combiner_buffer[2] = prev[2];
                }
                if ((upd_reg >> (12 + stage_idx)) & 1) != 0 {
                    next_combiner_buffer[3] = prev[3];
                }
            }
        }
        prev
    }

    fn execute_memory_fill(&mut self, fill: PendingMemoryFill, mem: &mut Memory3ds) {
        self.mem_fills = self.mem_fills.wrapping_add(1);
        if self.debug_draws && (self.mem_fills <= 5 || (1060..=1075).contains(&self.display_transfers)) {
            eprintln!(
                "MF #{} dt={} s1={:#x}..{:#x} v1={:#x} s2={:#x}..{:#x} v2={:#x} ctrl={:#x}",
                self.mem_fills, self.display_transfers, fill.start1, fill.end1, fill.val1, fill.start2, fill.end2, fill.val2, fill.control
            );
        }
        let fill_region = |mem: &mut Memory3ds, start: u32, end: u32, val: u32, width_bits: u32| {
            if start == 0 || end <= start {
                return;
            }
            let len = end.saturating_sub(start).min(4 * 1024 * 1024) as usize;
            if let Some(dst) = mem.slice_at_mut(start) {
                let n = len.min(dst.len());
                let slice = &mut dst[..n];
                match width_bits {
                    0 => {
                        let b = (val as u16).to_le_bytes();
                        for chunk in slice.chunks_exact_mut(2) {
                            chunk[0] = b[0];
                            chunk[1] = b[1];
                        }
                    }
                    1 => {
                        let b0 = (val & 0xFF) as u8;
                        let b1 = ((val >> 8) & 0xFF) as u8;
                        let b2 = ((val >> 16) & 0xFF) as u8;
                        for chunk in slice.chunks_exact_mut(3) {
                            chunk[0] = b0;
                            chunk[1] = b1;
                            chunk[2] = b2;
                        }
                    }
                    _ => {
                        let b = val.to_le_bytes();
                        for chunk in slice.chunks_exact_mut(4) {
                            chunk.copy_from_slice(&b);
                        }
                    }
                }
            }
        };

        // PICA200 MemoryFill flags: bit 8 = fill_24bit, bit 9 = fill_32bit, else 16-bit
        let mode_from_ctrl = |ctrl: u32| -> u32 {
            if (ctrl & (1 << 9)) != 0 {
                2 // 32-bit
            } else if (ctrl & (1 << 8)) != 0 {
                1 // 24-bit
            } else {
                0 // 16-bit
            }
        };
        let w1 = mode_from_ctrl(fill.control & 0xFFFF);
        let w2 = mode_from_ctrl((fill.control >> 16) & 0xFFFF);
        let mut vk_cleared_1 = false;
        let mut vk_cleared_2 = false;
        if let Some(ref mut vk) = self.vk {
            let decode_clear = |val: u32, wb: u32| -> (f32, f32, f32, f32) {
                match wb {
                    2 => (
                        (((val >> 24) & 0xFF) as f32) / 255.0,
                        (((val >> 16) & 0xFF) as f32) / 255.0,
                        (((val >> 8) & 0xFF) as f32) / 255.0,
                        ((val & 0xFF) as f32) / 255.0,
                    ),
                    1 => (
                        (((val >> 16) & 0xFF) as f32) / 255.0,
                        (((val >> 8) & 0xFF) as f32) / 255.0,
                        ((val & 0xFF) as f32) / 255.0,
                        1.0,
                    ),
                    _ => (0.0, 0.0, 0.0, 1.0),
                }
            };
            let decode_depth = |val: u32, wb: u32| -> f32 {
                match wb {
                    0 => ((val & 0xFFFF) as f32) / 65535.0,
                    _ => ((val & 0x00FF_FFFF) as f32) / 16_777_215.0,
                }
            };
            if fill.start1 != 0 {
                let (r, g, b, a) = decode_clear(fill.val1, w1);
                vk_cleared_1 = vk.clear_target(fill.start1, r, g, b, a, decode_depth(fill.val1, w1));
            }
            if fill.start2 != 0 {
                let (r, g, b, a) = decode_clear(fill.val2, w2);
                vk_cleared_2 = vk.clear_target(fill.start2, r, g, b, a, decode_depth(fill.val2, w2));
            }
        }
        if !vk_cleared_1 {
            fill_region(mem, fill.start1, fill.end1, fill.val1, w1);
        }
        if !vk_cleared_2 {
            fill_region(mem, fill.start2, fill.end2, fill.val2, w2);
        }
    }

    fn execute_display_transfer(&mut self, dt: PendingDisplayTransfer, mem: &mut Memory3ds) {
        self.display_transfers = self.display_transfers.wrapping_add(1);
        let in_w = (dt.in_dim & 0xFFFF).clamp(1, 1024);
        let in_h = ((dt.in_dim >> 16) & 0xFFFF).clamp(1, 1024);
        let raw_out_w = (dt.out_dim & 0xFFFF).clamp(1, 1024);
        let raw_out_h = ((dt.out_dim >> 16) & 0xFFFF).clamp(1, 1024);

        // PICA200 DisplayTransfer flags bit layout
        let flip_v = (dt.flags & (1 << 0)) != 0;
        let input_linear = (dt.flags & (1 << 1)) != 0;
        let crop_input_lines = (dt.flags & (1 << 2)) != 0;
        let dont_swizzle = (dt.flags & (1 << 5)) != 0;
        let in_fmt = (dt.flags >> 8) & 7;
        let out_fmt = (dt.flags >> 12) & 7;
        let scaling = (dt.flags >> 24) & 3;

        let h_shift = if scaling != 0 { 1u32 } else { 0u32 };
        let v_shift = if scaling == 2 { 1u32 } else { 0u32 };
        let out_w = (raw_out_w >> h_shift).max(1);
        let out_h = (raw_out_h >> v_shift).max(1);

        let in_bpp = fmt_bpp(in_fmt);
        let out_bpp = fmt_bpp(out_fmt);

        // Match PICA200 DisplayTransfer vertical flip addressing
        let mut dst_base = dt.out_addr;
        if flip_v && crop_input_lines && in_w >= out_w {
            dst_base = dst_base.wrapping_add((in_w - out_w) * (out_h - 1) * out_bpp);
        }

        let copy_h = out_h.min(in_h >> v_shift);
        let copy_w = out_w.min(in_w >> h_shift);

        // Skip final LCD transfer to dedicated right-eye display framebuffer in 2D mode
        if self.stereo_mode == 0 && self.right_eye_fbs.contains(&dst_base) && !self.left_eye_fbs.contains(&dst_base) {
            return;
        }

        // ZERO-READBACK 3x GPU-to-GPU display path: if transferring a live Vulkan 3x RT straight
        // to the top or bottom LCD framebuffer, blit on GPU at full 3x (`720x1200` / `720x960`)
        // with ZERO CPU readback and ZERO mid-frame stall!
        if !dont_swizzle {
            let lcd_slot = if self.top_lcd_fbs.contains(&dst_base) {
                Some(0usize)
            } else if self.bottom_lcd_fbs.contains(&dst_base) {
                Some(1usize)
            } else {
                None
            };
            if let Some(slot) = lcd_slot {
                if self.vk.as_mut().map(|vk| vk.snapshot_target_for_display(slot, dt.in_addr, flip_v)).unwrap_or(false) {
                    self.gpu_display_used[slot] = true;
                    return;
                } else {
                    // Non-GPU source (CPU/Y2R) wrote to this LCD fb -> fall back to 2D texture upload!
                    self.gpu_display_used[slot] = false;
                }
            }
        }

        // If Vulkan rendered this source framebuffer on GPU for an offscreen/CPU destination, read back 1x!
        if let Some((vk_w, vk_h, vk_rgba)) = self.vk.as_mut().and_then(|vk| vk.readback_target_slice(dt.in_addr)) {
            if self.debug_draws && (1060..=1075).contains(&self.display_transfers) {
                let nz = vk_rgba.chunks_exact(4).filter(|p| p[0] != 0 || p[1] != 0 || p[2] != 0).count();
                eprintln!(
                    "DT_VK #{} in={:#x}({}x{} vk={}x{}) out={:#x}({}x{} fmt={}) nz={}",
                    self.display_transfers, dt.in_addr, in_w, in_h, vk_w, vk_h, dst_base, out_w, out_h, out_fmt, nz
                );
            }
            if let Some(dst_slice) = mem.slice_at_mut(dst_base) {
                let out_int_fmt = ext_to_int_fmt(out_fmt);
                let cw = copy_w.min(vk_w >> h_shift) as usize;
                let ch = copy_h.min(vk_h >> v_shift) as usize;
                let vk_wu = vk_w as usize;
                let out_wu = out_w as usize;
                let out_hu = out_h as usize;
                if !dont_swizzle && h_shift == 0 && v_shift == 0 && out_int_fmt == 1 && ch * out_wu * 3 <= dst_slice.len() && ch * vk_wu * 4 <= vk_rgba.len() {
                    // Ultra-fast linear BGR8 LCD transfer path (no per-pixel match/branch!)
                    for y in 0..ch {
                        let output_y = if flip_v { out_hu - 1 - y } else { y };
                        let srow = y * vk_wu * 4;
                        let drow = output_y * out_wu * 3;
                        for x in 0..cw {
                            let so = srow + x * 4;
                            let do_ = drow + x * 3;
                            dst_slice[do_] = vk_rgba[so + 2];
                            dst_slice[do_ + 1] = vk_rgba[so + 1];
                            dst_slice[do_ + 2] = vk_rgba[so];
                        }
                    }
                } else {
                    for y in 0..(ch as u32) {
                        let input_y = y << v_shift;
                        let output_y = if flip_v { out_h - 1 - y } else { y };
                        for x in 0..(cw as u32) {
                            let input_x = x << h_shift;
                            let so = ((input_y * vk_w + input_x) * 4) as usize;
                            let dst_off = if dont_swizzle {
                                morton_offset(x, output_y, out_w, out_bpp) as usize
                            } else {
                                ((output_y * out_w + x) * out_bpp) as usize
                            };
                            if so + 4 <= vk_rgba.len() && dst_off + (out_bpp as usize) <= dst_slice.len() {
                                write_int_pixel_slice(
                                    &mut dst_slice[dst_off..],
                                    out_int_fmt,
                                    vk_rgba[so],
                                    vk_rgba[so + 1],
                                    vk_rgba[so + 2],
                                    vk_rgba[so + 3],
                                );
                            }
                        }
                    }
                }
            }
            if self.disable_game_post_fx {
                let src_bytes = in_w.saturating_mul(in_h).saturating_mul(in_bpp);
                let dst_bytes = out_w.saturating_mul(out_h).saturating_mul(out_bpp);
                let src_end = dt.in_addr.saturating_add(src_bytes);
                let dst_end = dst_base.saturating_add(dst_bytes);
                let is_post_fx = scaling == 2 || self.post_fx_intersects(dt.in_addr, src_end);
                if is_post_fx {
                    self.post_fx_add(dst_base, dst_end);
                } else {
                    self.post_fx_erase(dst_base, dst_end);
                }
            }
            return;
        }

        // Fast slice-based DisplayTransfer: reuse scratch buffer (zero per-call 512 KB heap alloc!)
        let max_src_bytes = ((in_w.max(8) * in_h.max(8)) as usize) * (in_bpp as usize);
        match mem.slice_at(dt.in_addr) {
            Some(s) => {
                let n = max_src_bytes.min(s.len());
                self.dt_scratch.clear();
                self.dt_scratch.extend_from_slice(&s[..n]);
            }
            None => return,
        };
        let src_copy = &self.dt_scratch;
        if self.debug_draws && self.display_transfers <= 12 {
            let src_nz = src_copy.iter().filter(|&&b| b != 0).count();
            eprintln!(
                "DT #{} in={:#x}({}x{} fmt={}) out={:#x}({}x{} fmt={}) flags={:#x}(flip={} lin={} crop={} nosw={} sc={}) src_nz={}",
                self.display_transfers, dt.in_addr, in_w, in_h, in_fmt,
                dst_base, out_w, out_h, out_fmt, dt.flags,
                flip_v, input_linear, crop_input_lines, dont_swizzle, scaling, src_nz
            );
        }
        let Some(dst_slice) = mem.slice_at_mut(dst_base) else {
            return;
        };
        let in_int_fmt = ext_to_int_fmt(in_fmt);
        let out_int_fmt = ext_to_int_fmt(out_fmt);

        if in_int_fmt == out_int_fmt && in_bpp == 4 {
            for y in 0..copy_h {
                let input_y = y << v_shift;
                let output_y = if flip_v { out_h - 1 - y } else { y };
                for x in 0..copy_w {
                    let input_x = x << h_shift;
                    let (src_off, dst_off) = match (input_linear, dont_swizzle) {
                        (true, false) => (((input_y * in_w + input_x) * 4) as usize, morton_offset(x, output_y, out_w, 4) as usize),
                        (true, true) => (((input_y * in_w + input_x) * 4) as usize, ((output_y * out_w + x) * 4) as usize),
                        (false, false) => (morton_offset(input_x, input_y, in_w, 4) as usize, ((output_y * out_w + x) * 4) as usize),
                        (false, true) => (morton_offset(input_x, input_y, in_w, 4) as usize, morton_offset(x, output_y, out_w, 4) as usize),
                    };
                    if src_off + 4 <= src_copy.len() && dst_off + 4 <= dst_slice.len() {
                        dst_slice[dst_off..dst_off + 4].copy_from_slice(&src_copy[src_off..src_off + 4]);
                    }
                }
            }
        } else {
            for y in 0..copy_h {
                let input_y = y << v_shift;
                let output_y = if flip_v { out_h - 1 - y } else { y };
                for x in 0..copy_w {
                    let input_x = x << h_shift;
                    let (src_off, dst_off) = match (input_linear, dont_swizzle) {
                        (true, false) => (
                            ((input_y * in_w + input_x) * in_bpp) as usize,
                            morton_offset(x, output_y, out_w, out_bpp) as usize,
                        ),
                        (true, true) => (
                            ((input_y * in_w + input_x) * in_bpp) as usize,
                            ((output_y * out_w + x) * out_bpp) as usize,
                        ),
                        (false, false) => (
                            morton_offset(input_x, input_y, in_w, in_bpp) as usize,
                            ((output_y * out_w + x) * out_bpp) as usize,
                        ),
                        (false, true) => (
                            morton_offset(input_x, input_y, in_w, in_bpp) as usize,
                            morton_offset(x, output_y, out_w, out_bpp) as usize,
                        ),
                    };
                    if src_off + (in_bpp as usize) <= src_copy.len()
                        && dst_off + (out_bpp as usize) <= dst_slice.len()
                    {
                        let (r, g, b, a) = read_int_pixel_slice(&src_copy[src_off..], in_int_fmt);
                        write_int_pixel_slice(&mut dst_slice[dst_off..], out_int_fmt, r, g, b, a);
                    }
                }
            }
        }
        if self.disable_game_post_fx {
            let src_bytes = in_w.saturating_mul(in_h).saturating_mul(in_bpp);
            let dst_bytes = out_w.saturating_mul(out_h).saturating_mul(out_bpp);
            let src_end = dt.in_addr.saturating_add(src_bytes);
            let dst_end = dst_base.saturating_add(dst_bytes);
            // scaling == 2 (ScaleXY) downscales a framebuffer into the bloom/blur chain
            let is_post_fx = scaling == 2 || self.post_fx_intersects(dt.in_addr, src_end);
            if is_post_fx {
                self.post_fx_add(dst_base, dst_end);
            } else {
                self.post_fx_erase(dst_base, dst_end);
            }
        }
    }

    fn execute_texture_copy(&mut self, tc: PendingTextureCopy, mem: &mut Memory3ds) {
        let total = (tc.size as usize).min(4 * 1024 * 1024);
        if total == 0 {
            return;
        }
        if self.debug_draws && (1060..=1075).contains(&self.display_transfers) {
            eprintln!("TC_START dt={} in={:#x} out={:#x} sz={:#x}", self.display_transfers, tc.in_addr, tc.out_addr, tc.size);
        }
        // Flush any dirty Vulkan render target at `tc.in_addr` back into guest Morton VRAM
        // so TextureCopy (e.g. Metroid SR388 3D RT -> 256x512 HDR/bloom texture!) copies live GPU pixels!
        if let Some((vk_w, vk_h, fb_fmt, vk_rgba)) = self
            .vk
            .as_mut()
            .and_then(|vk| vk.readback_target_slice_with_fmt(tc.in_addr))
        {
            if self.debug_draws && (1060..=1075).contains(&self.display_transfers) {
                let nz = vk_rgba.chunks_exact(4).filter(|p| p[0] != 0 || p[1] != 0 || p[2] != 0).count();
                eprintln!(
                    "TC_VK dt={} in={:#x} out={:#x} sz={:#x} in_dim={:#x} out_dim={:#x} vk={}x{} fmt={} nz={}",
                    self.display_transfers, tc.in_addr, tc.out_addr, tc.size, tc.in_dim, tc.out_dim, vk_w, vk_h, fb_fmt, nz
                );
            }
            if let Some(dst) = mem.slice_at_mut(tc.in_addr) {
                let bpp = fmt_bpp(fb_fmt) as usize;
                let tiles_x = (vk_w / 8) as usize;
                let tiles_y = (vk_h / 8) as usize;
                let vw = vk_w as usize;
                if fb_fmt == 0 && tiles_x * tiles_y * 256 <= dst.len() && vw * (vk_h as usize) * 4 <= vk_rgba.len() {
                    for ty in 0..tiles_y {
                        let base_y = ty * 8;
                        let tile_row = ty * tiles_x;
                        for tx in 0..tiles_x {
                            let base_x = tx * 8;
                            let tile_off = (tile_row + tx) * 256;
                            for fy in 0..8usize {
                                let srow = ((base_y + fy) * vw + base_x) * 4;
                                let my = MORTON_Y[fy] as usize;
                                for fx in 0..8usize {
                                    let so = srow + fx * 4;
                                    let do_ = tile_off + (my + MORTON_X[fx] as usize) * 4;
                                    dst[do_] = vk_rgba[so + 3];
                                    dst[do_ + 1] = vk_rgba[so + 2];
                                    dst[do_ + 2] = vk_rgba[so + 1];
                                    dst[do_ + 3] = vk_rgba[so];
                                }
                            }
                        }
                    }
                } else {
                    for y in 0..vk_h {
                        let srow = (y as usize) * vw * 4;
                        for x in 0..vk_w {
                            let so = srow + (x as usize) * 4;
                            let do_ = morton_offset(x, y, vk_w, bpp as u32) as usize;
                            if do_ + bpp <= dst.len() && so + 4 <= vk_rgba.len() {
                                write_int_pixel_slice(
                                    &mut dst[do_..],
                                    fb_fmt,
                                    vk_rgba[so],
                                    vk_rgba[so + 1],
                                    vk_rgba[so + 2],
                                    vk_rgba[so + 3],
                                );
                            }
                        }
                    }
                }
            }
        }
        if self.disable_game_post_fx {
            let src_end = tc.in_addr.saturating_add(total as u32);
            let dst_end = tc.out_addr.saturating_add(total as u32);
            if self.post_fx_intersects(tc.in_addr, src_end) {
                self.post_fx_add(tc.out_addr, dst_end);
            } else {
                self.post_fx_erase(tc.out_addr, dst_end);
            }
        }
        // PICA200 TextureCopy block transfer
        let mut remaining_size = tc.size & !15;
        if remaining_size == 0 {
            return;
        }
        let in_gap = ((tc.in_dim >> 16) & 0xFFFF) * 16;
        let out_gap = ((tc.out_dim >> 16) & 0xFFFF) * 16;
        let in_width = if in_gap == 0 {
            remaining_size
        } else {
            (tc.in_dim & 0xFFFF) * 16
        };
        let out_width = if out_gap == 0 {
            remaining_size
        } else {
            (tc.out_dim & 0xFFFF) * 16
        };
        if in_width == 0 || out_width == 0 {
            return;
        }
        if in_gap == 0 && out_gap == 0 {
            mem.copy_bytes(tc.out_addr, tc.in_addr, remaining_size as usize);
            return;
        }
        let mut src = tc.in_addr;
        let mut dst = tc.out_addr;
        let mut rem_in = in_width;
        let mut rem_out = out_width;
        while remaining_size > 0 {
            let copy_sz = rem_in.min(rem_out).min(remaining_size);
            mem.copy_bytes(dst, src, copy_sz as usize);
            src = src.wrapping_add(copy_sz);
            dst = dst.wrapping_add(copy_sz);
            rem_in -= copy_sz;
            rem_out -= copy_sz;
            remaining_size -= copy_sz;
            if rem_in == 0 {
                rem_in = in_width;
                src = src.wrapping_add(in_gap);
            }
            if rem_out == 0 {
                rem_out = out_width;
                dst = dst.wrapping_add(out_gap);
            }
        }
    }
}

impl Default for Pica200 {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TexUnitDesc {
    pub vaddr: u32,
    pub w: u32,
    pub h: u32,
    pub wrap_s: u32,
    pub wrap_t: u32,
    pub fmt: u32,
    pub is_proj: bool,
    pub border_color: [u8; 4],
}

#[inline]
fn tex_raw_byte_size(w: u32, h: u32, fmt: u32) -> usize {
    let px = (w as usize).saturating_mul(h as usize);
    match fmt {
        0 => px * 4,
        1 => px * 3,
        2..=6 => px * 2,
        7..=9 | 13 => px,
        10..=12 => (px + 1) / 2,
        _ => px * 4,
    }
}

#[inline]
fn fingerprint_tex_mem(mem: &Memory3ds, vaddr: u32, raw_size: usize) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ (raw_size as u64);
    let Some(s) = mem.slice_at(vaddr) else {
        return h;
    };
    let n = raw_size.min(s.len());
    if n < 4 {
        return h;
    }
    let step = (n / 16).max(4) & !3;
    let mut off = 0usize;
    let mut samples = 0u32;
    while off + 4 <= n && samples < 16 {
        let w = u32::from_le_bytes([s[off], s[off + 1], s[off + 2], s[off + 3]]);
        h ^= w as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
        off += step;
        samples += 1;
    }
    // Always sample the tail word as well
    let tail = (n - 4) & !3;
    let w = u32::from_le_bytes([s[tail], s[tail + 1], s[tail + 2], s[tail + 3]]);
    h ^= w as u64;
    h.wrapping_mul(0x0100_0000_01b3)
}

fn decode_texture_rgba8(mem: &mut Memory3ds, base: u32, w: u32, h: u32, fmt: u32) -> Vec<u8> {
    let total_px = (w as usize).saturating_mul(h as usize);
    let mut out = vec![0u8; total_px * 4];
    let Some(src) = mem.slice_at(base) else {
        return out;
    };
    if fmt == 0 && (w & 7) == 0 && (h & 7) == 0 {
        let tiles_x = (w / 8) as usize;
        let tiles_y = (h / 8) as usize;
        let wu = w as usize;
        if tiles_x * tiles_y * 256 <= src.len() {
            for ty in 0..tiles_y {
                let base_y = ty * 8;
                let tile_row = ty * tiles_x;
                for tx in 0..tiles_x {
                    let base_x = tx * 8;
                    let tile_off = (tile_row + tx) * 256;
                    for fy in 0..8usize {
                        let drow = ((base_y + fy) * wu + base_x) * 4;
                        let my = MORTON_Y[fy] as usize;
                        for fx in 0..8usize {
                            let so = tile_off + (my + MORTON_X[fx] as usize) * 4;
                            let do_ = drow + fx * 4;
                            out[do_] = src[so + 3];
                            out[do_ + 1] = src[so + 2];
                            out[do_ + 2] = src[so + 1];
                            out[do_ + 3] = src[so];
                        }
                    }
                }
            }
            return out;
        }
    }
    let tiles_per_row = (w / 8).max(1);
    for y in 0..h {
        let cy = y / 8;
        let fy = y & 7;
        let row_base = (y * w) as usize;
        for x in 0..w {
            let cx = x / 8;
            let fx = x & 7;
            let tile_idx = cy * tiles_per_row + cx;
            let m = morton_interleave(fx, fy);
            let px = lookup_texel_slice(src, tile_idx, fx, fy, m, fmt);
            let o = (row_base + x as usize) * 4;
            out[o..o + 4].copy_from_slice(&px);
        }
    }
    out
}

#[inline(always)]
fn sample_cached_tex(td: &TexUnitDesc, rgba: &[u8], u: f32, v: f32) -> [u8; 4] {
    // PICA200 texture addressing: wrap first, then invert t!
    let s = (u * (td.w as f32)) as i32;
    let t = (v * (td.h as f32)) as i32;
    let use_border_s = match td.wrap_s {
        1 => s < 0 || s >= td.w as i32,
        4 | 5 => s >= td.w as i32,
        _ => false,
    };
    let use_border_t = match td.wrap_t {
        1 => t < 0 || t >= td.h as i32,
        4 | 5 => t >= td.h as i32,
        _ => false,
    };
    if use_border_s || use_border_t {
        return td.border_color;
    }
    let iu = wrap_coord(s, td.w, td.wrap_s);
    let iv = td.h.saturating_sub(1).saturating_sub(wrap_coord(t, td.h, td.wrap_t));
    let o = ((iv * td.w + iu) * 4) as usize;
    if o + 4 <= rgba.len() {
        [rgba[o], rgba[o + 1], rgba[o + 2], rgba[o + 3]]
    } else {
        [255, 255, 255, 255]
    }
}

#[inline(always)]
fn lookup_texel_slice(src: &[u8], tile_idx: u32, fx: u32, fy: u32, m: u32, fmt: u32) -> [u8; 4] {
    let rb = |off: usize| -> u8 { src.get(off).copied().unwrap_or(0) };
    let r32 = |off: usize| -> u32 {
        if off + 4 <= src.len() {
            u32::from_le_bytes([src[off], src[off + 1], src[off + 2], src[off + 3]])
        } else {
            0
        }
    };
    match fmt {
        0 => {
            let a = (tile_idx * 256 + m * 4) as usize;
            if a + 4 <= src.len() {
                [src[a + 3], src[a + 2], src[a + 1], src[a]]
            } else {
                [0, 0, 0, 255]
            }
        }
        1 => {
            let a = (tile_idx * 192 + m * 3) as usize;
            if a + 3 <= src.len() {
                [src[a + 2], src[a + 1], src[a], 255]
            } else {
                [0, 0, 0, 255]
            }
        }
        2..=4 => {
            let a = (tile_idx * 128 + m * 2) as usize;
            if a + 2 <= src.len() {
                let (r, g, b, al) = read_int_pixel_slice(&src[a..], fmt);
                [r, g, b, al]
            } else {
                [0, 0, 0, 255]
            }
        }
        5 => {
            let a = (tile_idx * 128 + m * 2) as usize;
            let alpha = rb(a);
            let lum = rb(a + 1);
            [lum, lum, lum, alpha]
        }
        6 => {
            let a = (tile_idx * 128 + m * 2) as usize;
            let g = rb(a);
            let r = rb(a + 1);
            [r, g, 0, 255]
        }
        7 => {
            let l = rb((tile_idx * 64 + m) as usize);
            [l, l, l, 255]
        }
        8 => {
            let al = rb((tile_idx * 64 + m) as usize);
            [0, 0, 0, al]
        }
        9 => {
            let b = rb((tile_idx * 64 + m) as usize);
            let l = ((b >> 4) & 0xF) * 17;
            let al = (b & 0xF) * 17;
            [l, l, l, al]
        }
        10 => {
            let b = rb((tile_idx * 32 + m / 2) as usize);
            let l = (if (m & 1) != 0 { b >> 4 } else { b & 0xF }) * 17;
            [l, l, l, 255]
        }
        11 => {
            let b = rb((tile_idx * 32 + m / 2) as usize);
            let al = (if (m & 1) != 0 { b >> 4 } else { b & 0xF }) * 17;
            [0, 0, 0, al]
        }
        12 | 13 => {
            let has_alpha = fmt == 13;
            let sub_sz = if has_alpha { 16u32 } else { 8u32 };
            let sub_idx = ((fy / 4) * 2) + (fx / 4);
            let sub_addr = (tile_idx * (sub_sz * 4) + sub_idx * sub_sz) as usize;
            let sx = fx & 3;
            let sy = fy & 3;
            let alpha = if has_alpha {
                let a64 = (r32(sub_addr) as u64) | ((r32(sub_addr + 4) as u64) << 32);
                let shift = (sx * 4 + sy) * 4;
                (((a64 >> shift) & 0xF) as u8) * 17
            } else {
                255
            };
            let color_off = if has_alpha { sub_addr + 8 } else { sub_addr };
            let c64 = (r32(color_off) as u64) | ((r32(color_off + 4) as u64) << 32);
            let [r, g, b] = decode_etc1_texel(c64, sx, sy);
            [r, g, b, alpha]
        }
        _ => [255, 255, 255, 255],
    }
}

#[inline(always)]
fn ext_to_int_fmt(fmt: u32) -> u32 {
    match fmt {
        2 => 3,
        3 => 2,
        other => other,
    }
}

#[inline(always)]
fn read_int_pixel_slice(s: &[u8], fmt: u32) -> (u8, u8, u8, u8) {
    match fmt {
        0 => (s[3], s[2], s[1], s[0]),
        1 => (s[2], s[1], s[0], 0xFF),
        2 => {
            let px = u16::from_le_bytes([s[0], s[1]]);
            (
                (((px >> 11) & 0x1F) as u32 * 255 / 31) as u8,
                (((px >> 6) & 0x1F) as u32 * 255 / 31) as u8,
                (((px >> 1) & 0x1F) as u32 * 255 / 31) as u8,
                if (px & 1) != 0 { 0xFF } else { 0 },
            )
        }
        3 => {
            let px = u16::from_le_bytes([s[0], s[1]]);
            (
                (((px >> 11) & 0x1F) as u32 * 255 / 31) as u8,
                (((px >> 5) & 0x3F) as u32 * 255 / 63) as u8,
                ((px & 0x1F) as u32 * 255 / 31) as u8,
                0xFF,
            )
        }
        _ => {
            let px = u16::from_le_bytes([s[0], s[1]]);
            (
                (((px >> 12) & 0xF) * 17) as u8,
                (((px >> 8) & 0xF) * 17) as u8,
                (((px >> 4) & 0xF) * 17) as u8,
                ((px & 0xF) * 17) as u8,
            )
        }
    }
}

#[inline(always)]
fn write_int_pixel_slice(s: &mut [u8], fmt: u32, r: u8, g: u8, b: u8, a: u8) {
    match fmt {
        0 => {
            s[0] = a;
            s[1] = b;
            s[2] = g;
            s[3] = r;
        }
        1 => {
            s[0] = b;
            s[1] = g;
            s[2] = r;
        }
        2 => {
            let px = (((r as u16) >> 3) << 11)
                | (((g as u16) >> 3) << 6)
                | (((b as u16) >> 3) << 1)
                | u16::from(a >= 128);
            let bytes = px.to_le_bytes();
            s[0] = bytes[0];
            s[1] = bytes[1];
        }
        3 => {
            let px = (((r as u16) >> 3) << 11) | (((g as u16) >> 2) << 5) | ((b as u16) >> 3);
            let bytes = px.to_le_bytes();
            s[0] = bytes[0];
            s[1] = bytes[1];
        }
        _ => {
            let px = (((r as u16) >> 4) << 12)
                | (((g as u16) >> 4) << 8)
                | (((b as u16) >> 4) << 4)
                | ((a as u16) >> 4);
            let bytes = px.to_le_bytes();
            s[0] = bytes[0];
            s[1] = bytes[1];
        }
    }
}

#[inline]
fn wrap_coord(val: i32, size: u32, mode: u32) -> u32 {
    let s = size.max(1) as i32;
    match mode {
        0 | 1 => val.clamp(0, s - 1) as u32,
        3 => {
            let c = val.rem_euclid(2 * s) as u32;
            if c >= size { 2 * size - 1 - c } else { c }
        }
        _ => val.rem_euclid(s) as u32,
    }
}

fn decode_etc1_texel(raw: u64, mut x: u32, mut y: u32) -> [u8; 3] {
    let texel = (4 * x + y) as usize;
    let flip = ((raw >> 32) & 1) != 0;
    let diff = ((raw >> 33) & 1) != 0;
    if flip {
        std::mem::swap(&mut x, &mut y);
    }
    let (mut r, mut g, mut b) = if diff {
        let mut r5 = ((raw >> 59) & 0x1F) as i32;
        let mut g5 = ((raw >> 51) & 0x1F) as i32;
        let mut b5 = ((raw >> 43) & 0x1F) as i32;
        if x >= 2 {
            let dr = ((((raw >> 56) & 7) as i8) << 5) >> 5;
            let dg = ((((raw >> 48) & 7) as i8) << 5) >> 5;
            let db = ((((raw >> 40) & 7) as i8) << 5) >> 5;
            r5 = (r5 + dr as i32).clamp(0, 31);
            g5 = (g5 + dg as i32).clamp(0, 31);
            b5 = (b5 + db as i32).clamp(0, 31);
        }
        ((r5 << 3) | (r5 >> 2), (g5 << 3) | (g5 >> 2), (b5 << 3) | (b5 >> 2))
    } else if x < 2 {
        let r4 = ((raw >> 60) & 0xF) as i32;
        let g4 = ((raw >> 52) & 0xF) as i32;
        let b4 = ((raw >> 44) & 0xF) as i32;
        (r4 * 17, g4 * 17, b4 * 17)
    } else {
        let r4 = ((raw >> 56) & 0xF) as i32;
        let g4 = ((raw >> 48) & 0xF) as i32;
        let b4 = ((raw >> 40) & 0xF) as i32;
        (r4 * 17, g4 * 17, b4 * 17)
    };

    let tbl = if x < 2 {
        ((raw >> 37) & 7) as usize
    } else {
        ((raw >> 34) & 7) as usize
    };
    let sub = ((raw >> texel) & 1) as usize;
    let neg = ((raw >> (texel + 16)) & 1) != 0;
    let mut delta = ETC1_MODIFIER_TABLE[tbl][sub];
    if neg {
        delta = -delta;
    }
    r = (r + delta).clamp(0, 255);
    g = (g + delta).clamp(0, 255);
    b = (b + delta).clamp(0, 255);
    [r as u8, g as u8, b as u8]
}

fn tev_color_mod(mode: u32, v: [u8; 4]) -> [u8; 3] {
    match mode {
        0 => [v[0], v[1], v[2]],
        1 => [255 - v[0], 255 - v[1], 255 - v[2]],
        2 => [v[3], v[3], v[3]],
        3 => [255 - v[3], 255 - v[3], 255 - v[3]],
        4 => [v[0], v[0], v[0]],
        5 => [255 - v[0], 255 - v[0], 255 - v[0]],
        8 => [v[1], v[1], v[1]],
        9 => [255 - v[1], 255 - v[1], 255 - v[1]],
        12 => [v[2], v[2], v[2]],
        13 => [255 - v[2], 255 - v[2], 255 - v[2]],
        _ => [v[0], v[1], v[2]],
    }
}

fn tev_alpha_mod(mode: u32, v: [u8; 4]) -> u8 {
    match mode {
        0 => v[3],
        1 => 255 - v[3],
        2 => v[0],
        3 => 255 - v[0],
        4 => v[1],
        5 => 255 - v[1],
        6 => v[2],
        7 => 255 - v[2],
        _ => v[3],
    }
}

fn tev_combine_rgb(op: u32, c: [[u8; 3]; 3]) -> [u8; 3] {
    match op {
        0 => c[0],
        1 => [
            ((c[0][0] as u16 * c[1][0] as u16) / 255) as u8,
            ((c[0][1] as u16 * c[1][1] as u16) / 255) as u8,
            ((c[0][2] as u16 * c[1][2] as u16) / 255) as u8,
        ],
        2 => [
            c[0][0].saturating_add(c[1][0]),
            c[0][1].saturating_add(c[1][1]),
            c[0][2].saturating_add(c[1][2]),
        ],
        3 => [
            (c[0][0] as i32 + c[1][0] as i32 - 128).clamp(0, 255) as u8,
            (c[0][1] as i32 + c[1][1] as i32 - 128).clamp(0, 255) as u8,
            (c[0][2] as i32 + c[1][2] as i32 - 128).clamp(0, 255) as u8,
        ],
        4 => [
            ((c[0][0] as u16 * c[2][0] as u16 + c[1][0] as u16 * (255 - c[2][0]) as u16) / 255) as u8,
            ((c[0][1] as u16 * c[2][1] as u16 + c[1][1] as u16 * (255 - c[2][1]) as u16) / 255) as u8,
            ((c[0][2] as u16 * c[2][2] as u16 + c[1][2] as u16 * (255 - c[2][2]) as u16) / 255) as u8,
        ],
        5 => [
            c[0][0].saturating_sub(c[1][0]),
            c[0][1].saturating_sub(c[1][1]),
            c[0][2].saturating_sub(c[1][2]),
        ],
        6 | 7 => {
            // Dot3_RGB / Dot3_RGBA combiner op
            let dot = ((c[0][0] as i32 * 2 - 255) * (c[1][0] as i32 * 2 - 255) + 128) / 256
                + ((c[0][1] as i32 * 2 - 255) * (c[1][1] as i32 * 2 - 255) + 128) / 256
                + ((c[0][2] as i32 * 2 - 255) * (c[1][2] as i32 * 2 - 255) + 128) / 256;
            let d = dot.clamp(0, 255) as u8;
            [d, d, d]
        }
        8 => [
            (((c[0][0] as u32 * c[1][0] as u32) / 255) + c[2][0] as u32).min(255) as u8,
            (((c[0][1] as u32 * c[1][1] as u32) / 255) + c[2][1] as u32).min(255) as u8,
            (((c[0][2] as u32 * c[1][2] as u32) / 255) + c[2][2] as u32).min(255) as u8,
        ],
        9 => [
            ((c[0][0].saturating_add(c[1][0]) as u16 * c[2][0] as u16) / 255) as u8,
            ((c[0][1].saturating_add(c[1][1]) as u16 * c[2][1] as u16) / 255) as u8,
            ((c[0][2].saturating_add(c[1][2]) as u16 * c[2][2] as u16) / 255) as u8,
        ],
        _ => c[0],
    }
}

fn tev_combine_a(op: u32, a: [u8; 3]) -> u8 {
    match op {
        0 => a[0],
        1 => ((a[0] as u16 * a[1] as u16) / 255) as u8,
        2 => a[0].saturating_add(a[1]),
        3 => (a[0] as i32 + a[1] as i32 - 128).clamp(0, 255) as u8,
        4 => ((a[0] as u16 * a[2] as u16 + a[1] as u16 * (255 - a[2]) as u16) / 255) as u8,
        5 => a[0].saturating_sub(a[1]),
        8 => (((a[0] as u32 * a[1] as u32) / 255) + a[2] as u32).min(255) as u8,
        9 => ((a[0].saturating_add(a[1]) as u16 * a[2] as u16) / 255) as u8,
        _ => a[0],
    }
}

fn blend_frag(src: [u8; 4], dst: [u8; 4], reg: u32, const_c: u32) -> [u8; 4] {
    let c = [
        (const_c & 0xFF) as u8,
        ((const_c >> 8) & 0xFF) as u8,
        ((const_c >> 16) & 0xFF) as u8,
        ((const_c >> 24) & 0xFF) as u8,
    ];
    let factor_rgb = |f: u32| -> [u8; 3] {
        match f & 0xF {
            0 => [0, 0, 0],
            1 => [255, 255, 255],
            2 => [src[0], src[1], src[2]],
            3 => [255 - src[0], 255 - src[1], 255 - src[2]],
            4 => [dst[0], dst[1], dst[2]],
            5 => [255 - dst[0], 255 - dst[1], 255 - dst[2]],
            6 => [src[3], src[3], src[3]],
            7 => [255 - src[3], 255 - src[3], 255 - src[3]],
            8 => [dst[3], dst[3], dst[3]],
            9 => [255 - dst[3], 255 - dst[3], 255 - dst[3]],
            10 => [c[0], c[1], c[2]],
            11 => [255 - c[0], 255 - c[1], 255 - c[2]],
            12 => [c[3], c[3], c[3]],
            13 => [255 - c[3], 255 - c[3], 255 - c[3]],
            _ => [255, 255, 255],
        }
    };
    let sf = factor_rgb(reg >> 16);
    let df = factor_rgb(reg >> 20);
    let eq = reg & 7;
    let mut out = [0u8; 4];
    for i in 0..3 {
        let sv = (src[i] as i32 * sf[i] as i32) / 255;
        let dv = (dst[i] as i32 * df[i] as i32) / 255;
        out[i] = match eq {
            1 => (sv - dv).clamp(0, 255) as u8,
            2 => (dv - sv).clamp(0, 255) as u8,
            3 => src[i].min(dst[i]),
            4 => src[i].max(dst[i]),
            _ => (sv + dv).clamp(0, 255) as u8,
        };
    }
    let factor_a = |f: u32| -> u8 {
        match f & 0xF {
            0 => 0,
            1 => 255,
            2 | 6 => src[3],
            3 | 7 => 255 - src[3],
            4 | 8 => dst[3],
            5 | 9 => 255 - dst[3],
            10 | 12 => c[3],
            11 | 13 => 255 - c[3],
            14 => src[3].min(255 - dst[3]),
            _ => 255,
        }
    };
    let sfa = factor_a(reg >> 24);
    let dfa = factor_a(reg >> 28);
    let eq_a = (reg >> 8) & 7;
    let sva = (src[3] as i32 * sfa as i32) / 255;
    let dva = (dst[3] as i32 * dfa as i32) / 255;
    out[3] = match eq_a {
        1 => (sva - dva).clamp(0, 255) as u8,
        2 => (dva - sva).clamp(0, 255) as u8,
        3 => src[3].min(dst[3]),
        4 => src[3].max(dst[3]),
        _ => (sva + dva).clamp(0, 255) as u8,
    };
    out
}

#[inline(always)]
fn read_depth(mem: &mut Memory3ds, base: u32, x: u32, y: u32, width: u32, fmt: u32) -> u32 {
    match fmt {
        0 => mem.read16(base.wrapping_add(morton_offset(x, y, width, 2))) as u32,
        2 => {
            let a = base.wrapping_add(morton_offset(x, y, width, 3));
            let b0 = mem.read8(a) as u32;
            let b1 = mem.read8(a + 1) as u32;
            let b2 = mem.read8(a + 2) as u32;
            b0 | (b1 << 8) | (b2 << 16)
        }
        _ => mem.read32(base.wrapping_add(morton_offset(x, y, width, 4))) & 0x00FF_FFFF,
    }
}

#[inline(always)]
fn write_depth(mem: &mut Memory3ds, base: u32, x: u32, y: u32, width: u32, fmt: u32, d: u32) {
    match fmt {
        0 => mem.write16(base.wrapping_add(morton_offset(x, y, width, 2)), d as u16),
        2 => {
            let a = base.wrapping_add(morton_offset(x, y, width, 3));
            mem.write8(a, (d & 0xFF) as u8);
            mem.write8(a + 1, ((d >> 8) & 0xFF) as u8);
            mem.write8(a + 2, ((d >> 16) & 0xFF) as u8);
        }
        _ => {
            let a = base.wrapping_add(morton_offset(x, y, width, 4));
            let old = mem.read32(a);
            mem.write32(a, (old & 0xFF00_0000) | (d & 0x00FF_FFFF));
        }
    }
}

#[inline]
fn fmt_bpp(fmt: u32) -> u32 {
    match fmt {
        0 => 4,
        1 => 3,
        _ => 2,
    }
}

/// Internal PICA200 ColorFormat / TextureFormat (`regs_framebuffer.h`):
/// 0=RGBA8, 1=RGB8, 2=RGB5A1, 3=RGB565, 4=RGBA4
#[inline(always)]
fn read_int_pixel(mem: &mut Memory3ds, addr: u32, fmt: u32) -> (u8, u8, u8, u8) {
    match fmt {
        0 => (mem.read8(addr + 3), mem.read8(addr + 2), mem.read8(addr + 1), mem.read8(addr)),
        1 => (mem.read8(addr + 2), mem.read8(addr + 1), mem.read8(addr), 0xFF),
        2 => {
            let px = mem.read16(addr);
            (
                (((px >> 11) & 0x1F) as u32 * 255 / 31) as u8,
                (((px >> 6) & 0x1F) as u32 * 255 / 31) as u8,
                (((px >> 1) & 0x1F) as u32 * 255 / 31) as u8,
                if (px & 1) != 0 { 0xFF } else { 0 },
            )
        }
        3 => {
            let px = mem.read16(addr);
            (
                (((px >> 11) & 0x1F) as u32 * 255 / 31) as u8,
                (((px >> 5) & 0x3F) as u32 * 255 / 63) as u8,
                ((px & 0x1F) as u32 * 255 / 31) as u8,
                0xFF,
            )
        }
        _ => {
            let px = mem.read16(addr);
            (
                (((px >> 12) & 0xF) * 17) as u8,
                (((px >> 8) & 0xF) * 17) as u8,
                (((px >> 4) & 0xF) * 17) as u8,
                ((px & 0xF) * 17) as u8,
            )
        }
    }
}

#[inline(always)]
fn write_int_pixel(mem: &mut Memory3ds, addr: u32, fmt: u32, r: u8, g: u8, b: u8, a: u8) {
    match fmt {
        0 => {
            mem.write8(addr, a);
            mem.write8(addr + 1, b);
            mem.write8(addr + 2, g);
            mem.write8(addr + 3, r);
        }
        1 => {
            mem.write8(addr, b);
            mem.write8(addr + 1, g);
            mem.write8(addr + 2, r);
        }
        2 => {
            let px = (((r as u16) >> 3) << 11)
                | (((g as u16) >> 3) << 6)
                | (((b as u16) >> 3) << 1)
                | u16::from(a >= 128);
            mem.write16(addr, px);
        }
        3 => {
            let px = (((r as u16) >> 3) << 11) | (((g as u16) >> 2) << 5) | ((b as u16) >> 3);
            mem.write16(addr, px);
        }
        _ => {
            let px = (((r as u16) >> 4) << 12)
                | (((g as u16) >> 4) << 8)
                | (((b as u16) >> 4) << 4)
                | ((a as u16) >> 4);
            mem.write16(addr, px);
        }
    }
}

/// Pre-resolved vertex attribute stream (slice resolved ONCE per draw for lock-free parallel loading).
#[derive(Clone, Copy)]
struct ResolvedAttrLoader<'a> {
    dst_reg: u8,
    fmt: u8,
    elems: u8,
    elem_bytes: u8,
    stride: u32,
    slice: &'a [u8],
}

impl<'a> ResolvedAttrLoader<'a> {
    const fn empty() -> Self {
        Self {
            dst_reg: 0,
            fmt: 0,
            elems: 0,
            elem_bytes: 0,
            stride: 0,
            slice: &[],
        }
    }
}

/// Sync-safe zero-lookup vertex attribute loader directly from pre-resolved guest RAM slices.
#[inline]
fn load_vertex_attributes_slice(
    default_vs_in: &[[f32; 4]; 16],
    loaders: &[ResolvedAttrLoader<'_>],
    v_idx: u32,
) -> [[f32; 4]; 16] {
    let mut attrs = *default_vs_in;
    for l in loaders {
        let off = (v_idx as usize).wrapping_mul(l.stride as usize);
        let elems = l.elems as usize;
        let need = elems * (l.elem_bytes as usize);
        let s = l.slice;
        let mut v = [0.0f32, 0.0, 0.0, 1.0];
        if off + need <= s.len() {
            match l.fmt {
                0 => {
                    for e in 0..elems {
                        v[e] = (s[off + e] as i8) as f32;
                    }
                }
                1 => {
                    for e in 0..elems {
                        v[e] = s[off + e] as f32;
                    }
                }
                2 => {
                    for e in 0..elems {
                        let o = off + e * 2;
                        v[e] = i16::from_le_bytes([s[o], s[o + 1]]) as f32;
                    }
                }
                _ => {
                    for e in 0..elems {
                        let o = off + e * 4;
                        v[e] = f32::from_le_bytes([s[o], s[o + 1], s[o + 2], s[o + 3]]);
                    }
                }
            }
        }
        attrs[l.dst_reg as usize] = v;
    }
    attrs
}

/// Dedicated 4-thread rayon pool for vertex shading (keeps work on big cores on Android big.LITTLE SoCs).
fn vs_thread_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .thread_name(|i| format!("calamansi-vs-{i}"))
            .build()
            .expect("calamansi-vs rayon pool")
    })
}

/// Pre-computed per-draw PICA200 vertex output register -> `OutputVertex` semantic map.
#[derive(Clone, Copy)]
struct OutputPackMap {
    /// `(reg_idx, comp_idx)` for each semantic:
    /// [0..4]=pos, [4..8]=color, [8..10]=tc0, [10]=tc0_w, [11..13]=tc1, [13..15]=tc2.
    /// `0xFF` = leave default; `0xFE` = write `0.0` (mapped to unpopulated compacted slot).
    slots: [(u8, u8); 15],
}

impl OutputPackMap {
    fn from_regs(regs: &[u32; 0x400]) -> Self {
        let output_mask = regs[0x2BD] & 0xFFFF;
        let mut compacted_reg = [0xFFu8; 16];
        if output_mask != 0 {
            let mut dst = 0usize;
            for reg in 0..16u8 {
                if ((output_mask >> reg) & 1) != 0 {
                    compacted_reg[dst] = reg;
                    dst += 1;
                    if dst >= 16 {
                        break;
                    }
                }
            }
        } else {
            for (i, slot) in compacted_reg.iter_mut().enumerate() {
                *slot = i as u8;
            }
        }
        let mut slots = [(0xFFu8, 0u8); 15];
        let total = (regs[0x04F] & 7).min(7) as usize;
        for (out_idx, &src_reg) in compacted_reg.iter().enumerate().take(total) {
            let map = regs[0x050 + out_idx];
            let encoded_reg = if src_reg < 16 { src_reg } else { 0xFE };
            for comp in 0..4u8 {
                let sem = (map >> ((comp as u32) * 8)) & 0x1F;
                let dst_slot = match sem {
                    0 => 0,
                    1 => 1,
                    2 => 2,
                    3 => 3,
                    8 => 4,
                    9 => 5,
                    10 => 6,
                    11 => 7,
                    12 => 8,
                    13 => 9,
                    16 => 10,
                    14 => 11,
                    15 => 12,
                    22 => 13,
                    23 => 14,
                    _ => continue,
                };
                slots[dst_slot] = (encoded_reg, comp);
            }
        }
        Self { slots }
    }

    #[inline(always)]
    fn read(&self, output: &[[f32; 4]], slot: usize, default: f32) -> f32 {
        let (r, c) = self.slots[slot];
        if r < 16 {
            output[r as usize][c as usize]
        } else if r == 0xFE {
            0.0
        } else {
            default
        }
    }

    #[inline(always)]
    fn pack(&self, output: &[[f32; 4]]) -> OutputVertex {
        OutputVertex {
            pos: [
                self.read(output, 0, 0.0),
                self.read(output, 1, 0.0),
                self.read(output, 2, 0.0),
                self.read(output, 3, 1.0),
            ],
            color: [
                self.read(output, 4, 1.0).clamp(0.0, 1.0),
                self.read(output, 5, 1.0).clamp(0.0, 1.0),
                self.read(output, 6, 1.0).clamp(0.0, 1.0),
                self.read(output, 7, 1.0).clamp(0.0, 1.0),
            ],
            tc0: [self.read(output, 8, 0.0), self.read(output, 9, 0.0)],
            tc0_w: self.read(output, 10, 1.0),
            tc1: [self.read(output, 11, 0.0), self.read(output, 12, 0.0)],
            tc2: [self.read(output, 13, 0.0), self.read(output, 14, 0.0)],
        }
    }
}

/// Sync-safe pre-decoded PICA200 vertex shader runner for parallel rayon vertex shading across CPU cores.
fn run_vs_decoded_pure(
    regs: &[u32; 0x400],
    prog: &[DecodedVsInsn],
    uniforms: &[[f32; 4]; 96],
    out_pack: &OutputPackMap,
    input: &[[f32; 4]; 16],
) -> OutputVertex {
    // Unified register file: [0..16]=input, [16..32]=temp, [32..48]=output
    let mut rfile = [[0.0f32; 4]; 48];
    rfile[..16].copy_from_slice(input);
    let mut addr_reg = [0i32; 3];
    let mut cond_code = [false; 2];

    let bool_uniforms = regs[0x2B0];
    let int_uniforms = [regs[0x2B1], regs[0x2B2], regs[0x2B3], regs[0x2B4]];

    let mut if_stack = [(0u32, 0u32); 16];
    let mut if_sp = 0usize;
    let mut call_stack = [(0u32, 0u32); 16];
    let mut call_sp = 0usize;
    let mut loop_stack = [(0u32, 0u32, 0u8, 0u8, 0i32); 8];
    let mut loop_sp = 0usize;

    let mut pc = regs[0x2BA] & 0xFFF;
    let mut steps = 0usize;
    let prog_len = prog.len();

    #[inline(always)]
    fn read_src_static(src: u8, rfile: &[[f32; 4]; 48], uniforms: &[[f32; 4]; 96]) -> [f32; 4] {
        if src < 0x20 {
            rfile[src as usize]
        } else {
            let u = (src - 0x20) as usize;
            if u < 96 {
                uniforms[u]
            } else {
                [1.0, 1.0, 1.0, 1.0]
            }
        }
    }

    #[inline(always)]
    fn read_src(
        src: u8,
        idx_mode: u8,
        rfile: &[[f32; 4]; 48],
        uniforms: &[[f32; 4]; 96],
        addr_reg: &[i32; 3],
    ) -> [f32; 4] {
        if src < 0x20 {
            rfile[src as usize]
        } else {
            let mut u_idx = (src - 0x20) as i32;
            if idx_mode != 0 && idx_mode <= 3 {
                let off = addr_reg[(idx_mode - 1) as usize].clamp(-128, 127);
                u_idx = (u_idx + off) & 0x7F;
            }
            if (0..96).contains(&u_idx) {
                uniforms[u_idx as usize]
            } else {
                [1.0, 1.0, 1.0, 1.0]
            }
        }
    }

    #[inline(always)]
    fn swizzle_fast(v: [f32; 4], sel: u8, neg: bool) -> [f32; 4] {
        let mut out = if sel == 0x1B {
            v
        } else {
            [
                v[((sel >> 6) & 3) as usize],
                v[((sel >> 4) & 3) as usize],
                v[((sel >> 2) & 3) as usize],
                v[(sel & 3) as usize],
            ]
        };
        if neg {
            out = [-out[0], -out[1], -out[2], -out[3]];
        }
        out
    }

    #[inline(always)]
    fn write_dest(dest: u8, mask: u8, val: [f32; 4], rfile: &mut [[f32; 4]; 48]) {
        if dest >= 48 {
            return;
        }
        let slot = &mut rfile[dest as usize];
        if mask == 0xF {
            *slot = val;
        } else {
            if (mask & 8) != 0 { slot[0] = val[0]; }
            if (mask & 4) != 0 { slot[1] = val[1]; }
            if (mask & 2) != 0 { slot[2] = val[2]; }
            if (mask & 1) != 0 { slot[3] = val[3]; }
        }
    }

    #[inline(always)]
    fn eval_cond(instr: u32, cc: [bool; 2]) -> bool {
        let op = (instr >> 22) & 3;
        let refx = ((instr >> 25) & 1) != 0;
        let refy = ((instr >> 24) & 1) != 0;
        let rx = cc[0] == refx;
        let ry = cc[1] == refy;
        match op {
            0 => rx || ry,
            1 => rx && ry,
            2 => rx,
            _ => ry,
        }
    }

    while steps < 512 && (pc as usize) < prog_len {
        steps += 1;
        let ins = prog[pc as usize];
        if ins.op == 0x31 {
            // Static MAD/MADI (idx_mode == 0): zero address-register overhead + NEON pica_mad4!
            let r1 = read_src_static(ins.s1, &rfile, uniforms);
            let v1 = if (ins.flags & 32) != 0 { r1 } else { swizzle_fast(r1, ins.sw1, (ins.flags & 1) != 0) };
            let r2 = read_src_static(ins.s2, &rfile, uniforms);
            let v2 = if (ins.flags & 64) != 0 { r2 } else { swizzle_fast(r2, ins.sw2, (ins.flags & 2) != 0) };
            let r3 = read_src_static(ins.s3, &rfile, uniforms);
            let v3 = if (ins.flags & 128) != 0 { r3 } else { swizzle_fast(r3, ins.sw3, (ins.flags & 4) != 0) };
            write_dest(ins.dest, ins.dmask, pica_mad4(v1, v2, v3), &mut rfile);
        } else if ins.op == 0x30 {
            let is_madi = (ins.flags & 8) != 0;
            let r1 = read_src_static(ins.s1, &rfile, uniforms);
            let v1 = if (ins.flags & 32) != 0 { r1 } else { swizzle_fast(r1, ins.sw1, (ins.flags & 1) != 0) };
            let r2 = read_src(ins.s2, if is_madi { 0 } else { ins.idx_mode }, &rfile, uniforms, &addr_reg);
            let v2 = if (ins.flags & 64) != 0 { r2 } else { swizzle_fast(r2, ins.sw2, (ins.flags & 2) != 0) };
            let r3 = read_src(ins.s3, if is_madi { ins.idx_mode } else { 0 }, &rfile, uniforms, &addr_reg);
            let v3 = if (ins.flags & 128) != 0 { r3 } else { swizzle_fast(r3, ins.sw3, (ins.flags & 4) != 0) };
            write_dest(ins.dest, ins.dmask, pica_mad4(v1, v2, v3), &mut rfile);
        } else {
            match ins.op {
                0x13 | 0x12 | 0x05 | 0x06 | 0x0B | 0x0E | 0x0F => {
                    let r1 = if ins.idx_mode == 0 {
                        read_src_static(ins.s1, &rfile, uniforms)
                    } else {
                        read_src(ins.s1, ins.idx_mode, &rfile, uniforms, &addr_reg)
                    };
                    let v1 = if (ins.flags & 32) != 0 { r1 } else { swizzle_fast(r1, ins.sw1, (ins.flags & 1) != 0) };
                    match ins.op {
                        0x13 => write_dest(ins.dest, ins.dmask, v1, &mut rfile),
                        0x12 => {
                            if (ins.dmask & 8) != 0 { addr_reg[0] = v1[0] as i32; }
                            if (ins.dmask & 4) != 0 { addr_reg[1] = v1[1] as i32; }
                        }
                        0x05 => write_dest(ins.dest, ins.dmask, [v1[0].exp2(); 4], &mut rfile),
                        0x06 => write_dest(ins.dest, ins.dmask, [v1[0].log2(); 4], &mut rfile),
                        0x0B => write_dest(ins.dest, ins.dmask, [v1[0].floor(), v1[1].floor(), v1[2].floor(), v1[3].floor()], &mut rfile),
                        0x0E => {
                            let r = if v1[0] != 0.0 { 1.0 / v1[0] } else { 0.0 };
                            write_dest(ins.dest, ins.dmask, [r; 4], &mut rfile);
                        }
                        _ => {
                            let r = if v1[0] > 0.0 { 1.0 / v1[0].sqrt() } else { 0.0 };
                            write_dest(ins.dest, ins.dmask, [r; 4], &mut rfile);
                        }
                    }
                }
                0x00..=0x1B | 0x2E | 0x2F => {
                    let is_inv = (ins.flags & 16) != 0;
                    let r1 = if ins.idx_mode == 0 || is_inv {
                        read_src_static(ins.s1, &rfile, uniforms)
                    } else {
                        read_src(ins.s1, ins.idx_mode, &rfile, uniforms, &addr_reg)
                    };
                    let v1 = if (ins.flags & 32) != 0 { r1 } else { swizzle_fast(r1, ins.sw1, (ins.flags & 1) != 0) };
                    let r2 = if ins.idx_mode == 0 || !is_inv {
                        read_src_static(ins.s2, &rfile, uniforms)
                    } else {
                        read_src(ins.s2, ins.idx_mode, &rfile, uniforms, &addr_reg)
                    };
                    let v2 = if (ins.flags & 64) != 0 { r2 } else { swizzle_fast(r2, ins.sw2, (ins.flags & 2) != 0) };
                    match ins.op {
                        0x00 => write_dest(ins.dest, ins.dmask, [v1[0] + v2[0], v1[1] + v2[1], v1[2] + v2[2], v1[3] + v2[3]], &mut rfile),
                        0x01 => {
                            let p = pica_mul4(v1, v2);
                            write_dest(ins.dest, ins.dmask, [p[0] + p[1] + p[2]; 4], &mut rfile);
                        }
                        0x02 => {
                            let p = pica_mul4(v1, v2);
                            write_dest(ins.dest, ins.dmask, [p[0] + p[1] + p[2] + p[3]; 4], &mut rfile);
                        }
                        0x03 | 0x18 => {
                            let p = pica_mul4(v1, v2);
                            write_dest(ins.dest, ins.dmask, [p[0] + p[1] + p[2] + v2[3]; 4], &mut rfile);
                        }
                        0x04 | 0x19 => write_dest(ins.dest, ins.dmask, [1.0, pica_mul(v1[1], v2[1]), v1[2], v2[3]], &mut rfile),
                        0x08 => write_dest(ins.dest, ins.dmask, pica_mul4(v1, v2), &mut rfile),
                        0x09 | 0x1A => write_dest(ins.dest, ins.dmask, [
                            if v1[0] >= v2[0] { 1.0 } else { 0.0 },
                            if v1[1] >= v2[1] { 1.0 } else { 0.0 },
                            if v1[2] >= v2[2] { 1.0 } else { 0.0 },
                            if v1[3] >= v2[3] { 1.0 } else { 0.0 },
                        ], &mut rfile),
                        0x0A | 0x1B => write_dest(ins.dest, ins.dmask, [
                            if v1[0] < v2[0] { 1.0 } else { 0.0 },
                            if v1[1] < v2[1] { 1.0 } else { 0.0 },
                            if v1[2] < v2[2] { 1.0 } else { 0.0 },
                            if v1[3] < v2[3] { 1.0 } else { 0.0 },
                        ], &mut rfile),
                        0x0C => write_dest(ins.dest, ins.dmask, [
                            if v1[0] > v2[0] { v1[0] } else { v2[0] },
                            if v1[1] > v2[1] { v1[1] } else { v2[1] },
                            if v1[2] > v2[2] { v1[2] } else { v2[2] },
                            if v1[3] > v2[3] { v1[3] } else { v2[3] },
                        ], &mut rfile),
                        0x0D => write_dest(ins.dest, ins.dmask, [
                            if v1[0] < v2[0] { v1[0] } else { v2[0] },
                            if v1[1] < v2[1] { v1[1] } else { v2[1] },
                            if v1[2] < v2[2] { v1[2] } else { v2[2] },
                            if v1[3] < v2[3] { v1[3] } else { v2[3] },
                        ], &mut rfile),
                        0x2E | 0x2F => {
                            let cmp_x = (ins.raw >> 24) & 7;
                            let cmp_y = (ins.raw >> 21) & 7;
                            let do_cmp = |a: f32, b: f32, mode: u32| match mode {
                                0 => a == b,
                                1 => a != b,
                                2 => a < b,
                                3 => a <= b,
                                4 => a > b,
                                5 => a >= b,
                                _ => true,
                            };
                            cond_code[0] = do_cmp(v1[0], v2[0], cmp_x);
                            cond_code[1] = do_cmp(v1[1], v2[1], cmp_y);
                        }
                        _ => {}
                    }
                }
                0x21 => {}
                0x22 => break,
                0x24 => {
                    let dst_off = (ins.raw >> 10) & 0xFFF;
                    let num = ins.raw & 0xFF;
                    if call_sp < call_stack.len() {
                        call_stack[call_sp] = (dst_off + num, pc + 1);
                        call_sp += 1;
                    }
                    pc = dst_off.wrapping_sub(1);
                }
                0x25 => {
                    if eval_cond(ins.raw, cond_code) {
                        let dst_off = (ins.raw >> 10) & 0xFFF;
                        let num = ins.raw & 0xFF;
                        if call_sp < call_stack.len() {
                            call_stack[call_sp] = (dst_off + num, pc + 1);
                            call_sp += 1;
                        }
                        pc = dst_off.wrapping_sub(1);
                    }
                }
                0x26 => {
                    let bid = (ins.raw >> 22) & 0xF;
                    if ((bool_uniforms >> bid) & 1) != 0 {
                        let dst_off = (ins.raw >> 10) & 0xFFF;
                        let num = ins.raw & 0xFF;
                        if call_sp < call_stack.len() {
                            call_stack[call_sp] = (dst_off + num, pc + 1);
                            call_sp += 1;
                        }
                        pc = dst_off.wrapping_sub(1);
                    }
                }
                0x27 => {
                    let bid = (ins.raw >> 22) & 0xF;
                    let dst_off = (ins.raw >> 10) & 0xFFF;
                    let num = ins.raw & 0xFF;
                    if ((bool_uniforms >> bid) & 1) != 0 {
                        if if_sp < if_stack.len() {
                            if_stack[if_sp] = (dst_off, dst_off + num);
                            if_sp += 1;
                        }
                    } else {
                        pc = dst_off.wrapping_sub(1);
                    }
                }
                0x28 => {
                    let dst_off = (ins.raw >> 10) & 0xFFF;
                    let num = ins.raw & 0xFF;
                    if eval_cond(ins.raw, cond_code) {
                        if if_sp < if_stack.len() {
                            if_stack[if_sp] = (dst_off, dst_off + num);
                            if_sp += 1;
                        }
                    } else {
                        pc = dst_off.wrapping_sub(1);
                    }
                }
                0x29 => {
                    let iid = ((ins.raw >> 22) & 3) as usize;
                    let iv = int_uniforms[iid];
                    let count = (iv & 0xFF) as u8;
                    let start = ((iv >> 8) & 0xFF) as i32;
                    let inc = ((iv >> 16) & 0xFF) as u8;
                    let dst_off = (ins.raw >> 10) & 0xFFF;
                    if loop_sp < loop_stack.len() {
                        loop_stack[loop_sp] = (pc + 1, dst_off + 1, count, inc, addr_reg[2]);
                        loop_sp += 1;
                    }
                    addr_reg[2] = start;
                }
                0x2C => {
                    if eval_cond(ins.raw, cond_code) {
                        pc = ((ins.raw >> 10) & 0xFFF).wrapping_sub(1);
                    }
                }
                0x2D => {
                    let bid = (ins.raw >> 22) & 0xF;
                    let inv = (ins.raw & 1) != 0;
                    let val = ((bool_uniforms >> bid) & 1) != 0;
                    if val == !inv {
                        pc = ((ins.raw >> 10) & 0xFFF).wrapping_sub(1);
                    }
                }
                _ => {}
            }
        }

        pc = pc.wrapping_add(1);
        if (if_sp | loop_sp | call_sp) != 0 {
            while if_sp > 0 {
                let (else_pc, end_pc) = if_stack[if_sp - 1];
                if pc == else_pc {
                    pc = end_pc;
                    if_sp -= 1;
                } else {
                    break;
                }
            }
            while loop_sp > 0 {
                let (entry_pc, end_pc, rem, inc, prev_al) = &mut loop_stack[loop_sp - 1];
                if pc == *end_pc {
                    if *rem > 0 {
                        *rem -= 1;
                        addr_reg[2] = addr_reg[2].wrapping_add(*inc as i32);
                        pc = *entry_pc;
                        break;
                    } else {
                        addr_reg[2] = *prev_al;
                        loop_sp -= 1;
                    }
                } else {
                    break;
                }
            }
            while call_sp > 0 {
                let (end_pc, ret_pc) = call_stack[call_sp - 1];
                if pc == end_pc {
                    pc = ret_pc;
                    call_sp -= 1;
                } else {
                    break;
                }
            }
        }
    }

    out_pack.pack(&rfile[32..48])
}
