//! `ctr-runtime`: Standalone native AArch64 + 3x direct-swapchain Vulkan runtime for built 3DS titles.
//!
//! Does NOT operate on top of an emulator: executes pre-built native `recomp.a64` machine code
//! directly via `mmap(PROT_READ | PROT_EXEC)` alongside a thin Horizon OS service layer and
//! zero-readback 3x Vulkan swapchain presentation.

pub mod a64_exec;
pub mod cpu_ctx;
pub mod cro;
pub mod fs_hle;
pub mod hos;
pub mod input;
pub mod mem;
pub mod pica_cmd;
pub mod vk3x;
pub mod y2r;

use crate::a64_exec::AotImage;
use crate::hos::{GspFramebufferConfig, HorizonKernel};
use crate::input::CtrInputState;
use crate::mem::Memory3ds;
use crate::vk3x::{VkPipelineKey, VulkanPicaBackend};
use anyhow::{Context, Result};
use ctr_recomp::builder::{BuildManifest, load_build_manifest, save_build_manifest};
use serde::Serialize;
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

const INSNS_PER_FRAME: usize = 262_144;

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeStats {
    pub title_id_hex: String,
    pub title_name: String,
    pub res_scale: u32,
    pub swap_screens: bool,
    pub fps: f32,
    pub frame_count: u64,
    pub aot_ratio_pct: f64,
    pub aot_insns: u64,
    pub fallback_insns: u64,
    pub gpu_draws: u64,
    pub gpu_readbacks: u64,
    pub gpu_direct_presents: u64,
    pub pipelines_cached: usize,
    pub backend_label: String,
}

/// Parse newline-separated `vk_pipelines.keys` text into `VkPipelineKey` entries.
pub fn parse_pipeline_keys_text(text: &str) -> Vec<VkPipelineKey> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(VkPipelineKey::from_hex)
        .collect()
}

/// Pre-warm Vulkan graphics pipelines into `<build_dir>/vk_pipeline_cache.bin` during **Build**
/// so gameplay launches with zero pipeline/shader compile stutter.
pub fn prewarm_vulkan_for_build(
    build_dir: &Path,
    custom_driver: Option<&Path>,
    bundled_keys_text: Option<&str>,
) -> Result<u32> {
    let mut keys = Vec::new();
    if let Some(txt) = bundled_keys_text {
        keys.extend(parse_pipeline_keys_text(txt));
    }
    if let Ok(local_txt) = fs::read_to_string(build_dir.join("vk_pipelines.keys")) {
        keys.extend(parse_pipeline_keys_text(&local_txt));
    }
    if keys.is_empty() {
        // Seed the most common PICA200 ROP states so the driver shader compiler warms up immediately
        for &w_buf in &[false, true] {
            for &blend_en in &[false, true] {
                for &cull in &[0u32, 1, 2] {
                    keys.push(VkPipelineKey {
                        blend_en,
                        blend_reg: if blend_en { 0x6767_0000 } else { 0 },
                        blend_const: 0,
                        depth_test_en: true,
                        depth_write_en: !blend_en,
                        depth_func: 6, // GEQUAL
                        cull_mode: cull,
                        color_mask: 0xF,
                        w_buffering: w_buf,
                    });
                }
            }
        }
    }

    let mut vk = VulkanPicaBackend::try_init(custom_driver, build_dir)
        .map_err(|e| anyhow::anyhow!("Vulkan prewarm init failed: {e}"))?;
    let built = vk.prewarm_pipeline_keys(&keys);
    vk.save_pipeline_cache_and_keys(build_dir);
    let total = vk.pipeline_count() as u32;
    drop(vk);

    if let Ok(mut manifest) = load_build_manifest(build_dir) {
        manifest.vk_prewarmed_pipelines = total.max(built);
        let _ = save_build_manifest(build_dir, &manifest);
    }
    Ok(total.max(built))
}

/// Copy user's existing Citra/Calamansi save data into `dst_save_dir` on first launch (read-only import).
fn maybe_import_existing_save(title_id: u64, dst_save_dir: &Path) {
    let _ = fs::create_dir_all(dst_save_dir);
    let has_any = fs::read_dir(dst_save_dir)
        .ok()
        .and_then(|mut it| it.next())
        .is_some();
    if has_any {
        return;
    }
    let hi = format!("{:08x}", (title_id >> 32) as u32);
    let lo = format!("{:08x}", title_id as u32);
    let candidates = [
        PathBuf::from(format!(
            "/sdcard/citra-emu/sdmc/Nintendo 3DS/00000000000000000000000000000000/00000000000000000000000000000000/title/{hi}/{lo}/data/00000001"
        )),
        PathBuf::from(format!(
            "/storage/emulated/0/citra-emu/sdmc/Nintendo 3DS/00000000000000000000000000000000/00000000000000000000000000000000/title/{hi}/{lo}/data/00000001"
        )),
    ];
    for src in &candidates {
        if src.is_dir() {
            copy_dir_recursive(src, dst_save_dir);
            break;
        }
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    let Ok(entries) = fs::read_dir(src) else {
        return;
    };
    let _ = fs::create_dir_all(dst);
    for entry in entries.flatten() {
        let p = entry.path();
        let out = dst.join(entry.file_name());
        if p.is_dir() {
            copy_dir_recursive(&p, &out);
        } else if p.is_file() {
            let _ = fs::copy(&p, &out);
        }
    }
}

/// Active native Play session for a built Nintendo 3DS title.
pub struct NativeTitleSession {
    pub manifest: BuildManifest,
    pub build_dir: PathBuf,
    pub mem: Memory3ds,
    pub kernel: HorizonKernel,
    pub swap_screens: bool,
    pub res_scale: u32,
    top_2d_buf: Vec<u8>,
    bot_2d_buf: Vec<u8>,
    frame_count: u64,
    fps_window_start: Instant,
    fps_window_frames: u32,
    current_fps: f32,
}

impl NativeTitleSession {
    pub fn launch(
        build_dir: &Path,
        save_root: &Path,
        custom_driver: Option<&Path>,
        res_scale: u32,
        swap_screens: bool,
        bundled_keys_text: Option<&str>,
    ) -> Result<Self> {
        let manifest = load_build_manifest(build_dir)?;
        let code_bytes = fs::read(build_dir.join("code.bin"))
            .with_context(|| format!("read code.bin in {}", build_dir.display()))?;
        let aot = AotImage::load_from_dir(
            build_dir,
            manifest.aot.text_vaddr,
            manifest.aot.text_bytes,
        )?;

        let mut mem = Memory3ds::new();
        mem.map_app(&manifest.info, &code_bytes);

        let save_dir = save_root
            .join(&manifest.info.title_id_hex)
            .join("savedata");
        maybe_import_existing_save(manifest.info.title_id, &save_dir);

        let mut kernel = HorizonKernel::new();
        let scale = res_scale.clamp(1, 4);
        if let Some(ref prof) = manifest.profile {
            kernel.delay_game_render_thread_us = prof.delay_render_us;
            kernel.pica.disable_game_post_fx = prof.disable_game_post_fx;
            kernel.pica.linear_filter = prof.linear_filter;
        }
        kernel.new_3ds_mode = true;
        kernel.pica.configure_graphics_backend("vulkan", custom_driver, build_dir);

        // Configure 3x resolution scale + pre-warm Vulkan pipelines from cache & keys (zero stutter!)
        if let Some(vk) = kernel.pica.vk_mut() {
            vk.set_resolution_scale(scale);
            let mut keys = Vec::new();
            if let Some(txt) = bundled_keys_text {
                keys.extend(parse_pipeline_keys_text(txt));
            }
            if let Ok(local_txt) = fs::read_to_string(build_dir.join("vk_pipelines.keys")) {
                keys.extend(parse_pipeline_keys_text(&local_txt));
            }
            if !keys.is_empty() {
                vk.prewarm_pipeline_keys(&keys);
            }
        }

        let dump_path = PathBuf::from(&manifest.dump_path);
        kernel.attach_app(&dump_path, &manifest.info, save_root);
        kernel.init_main_thread(manifest.info.entry_point, false);
        if std::env::var("CALAMANSI_DISABLE_AOT").is_err() {
            kernel.aot = Some(aot);
        }

        Ok(Self {
            manifest,
            build_dir: build_dir.to_path_buf(),
            mem,
            kernel,
            swap_screens,
            res_scale: scale,
            top_2d_buf: vec![0u8; 400 * 240 * 4],
            bot_2d_buf: vec![0u8; 320 * 240 * 4],
            frame_count: 0,
            fps_window_start: Instant::now(),
            fps_window_frames: 0,
            current_fps: 0.0,
        })
    }

    pub fn set_resolution_scale(&mut self, scale: u32) {
        let clamped = scale.clamp(1, 4);
        self.res_scale = clamped;
        if let Some(vk) = self.kernel.pica.vk_mut() {
            vk.set_resolution_scale(clamped);
        }
    }

    pub fn set_swap_screens(&mut self, swap: bool) {
        self.swap_screens = swap;
    }

    /// Attach or detach an Android `ANativeWindow*` for direct zero-readback Vulkan presentation.
    /// `slot`: `0` = top display, `1` = bottom display.
    pub fn set_android_surface(
        &mut self,
        slot: usize,
        native_window: *mut c_void,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        if let Some(vk) = self.kernel.pica.vk_mut() {
            vk.set_android_surface(slot, native_window, width, height)
        } else {
            Ok(())
        }
    }

    /// Step one 60 Hz frame of native AOT execution and present directly to Android Vulkan swapchains.
    pub fn step_frame(&mut self, input: CtrInputState) {
        self.kernel.update_hid_shared_memory(&mut self.mem, &input);
        self.kernel.pica.tick_frame();
        let _ = self.kernel.step_scheduler(&mut self.mem, INSNS_PER_FRAME);
        self.kernel.on_vblank(&mut self.mem);

        // For any screen NOT already snapshotted GPU-to-GPU at 3x by DisplayTransfer (e.g. 2D logos,
        // Y2R FMVs, bottom-screen CPU menus), upload its landscape RGBA8 from guest VRAM to Vulkan!
        if !self.kernel.pica.gpu_display_used[0] && self.kernel.top_fb.valid {
            decode_lcd_vram(&self.mem, self.kernel.top_fb, 400, 240, &mut self.top_2d_buf);
            if let Some(vk) = self.kernel.pica.vk_mut() {
                vk.upload_2d_display_slot(0, 400, 240, &self.top_2d_buf);
            }
        }
        if !self.kernel.pica.gpu_display_used[1] && self.kernel.bottom_fb.valid {
            decode_lcd_vram(&self.mem, self.kernel.bottom_fb, 320, 240, &mut self.bot_2d_buf);
            if let Some(vk) = self.kernel.pica.vk_mut() {
                vk.upload_2d_display_slot(1, 320, 240, &self.bot_2d_buf);
            }
        }

        // Direct GPU-to-Swapchain present on both Android displays (0.00 ms CPU readback!)
        let swap = self.swap_screens;
        if let Some(vk) = self.kernel.pica.vk_mut() {
            vk.present_displays(swap);
        }

        self.frame_count = self.frame_count.wrapping_add(1);
        self.fps_window_frames += 1;
        let elapsed = self.fps_window_start.elapsed().as_secs_f32();
        if elapsed >= 0.5 {
            self.current_fps = (self.fps_window_frames as f32) / elapsed;
            self.fps_window_frames = 0;
            self.fps_window_start = Instant::now();
        }
    }

    /// Persist updated `vk_pipeline_cache.bin` and `vk_pipelines.keys` before stopping.
    pub fn save_caches(&self) {
        if let Some(vk) = self.kernel.pica.vk_ref() {
            vk.save_pipeline_cache_and_keys(&self.build_dir);
        }
    }

    pub fn stats(&self) -> RuntimeStats {
        let (aot_ratio, aot_insns, fb_insns) = self
            .kernel
            .aot
            .as_ref()
            .map(|a| (a.aot_ratio_pct(), a.aot_insns_executed, a.fallback_insns_executed))
            .unwrap_or((0.0, 0, 0));
        let (gpu_draws, gpu_readbacks, gpu_direct_presents, pipelines_cached) = self
            .kernel
            .pica
            .vk_ref()
            .map(|v| (v.gpu_draws, v.gpu_readbacks, v.gpu_direct_presents, v.pipeline_count()))
            .unwrap_or((0, 0, 0, 0));
        let title_name = self
            .manifest
            .profile
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| self.manifest.info.app_title.clone());
        RuntimeStats {
            title_id_hex: self.manifest.info.title_id_hex.clone(),
            title_name,
            res_scale: self.res_scale,
            swap_screens: self.swap_screens,
            fps: self.current_fps,
            frame_count: self.frame_count,
            aot_ratio_pct: aot_ratio,
            aot_insns,
            fallback_insns: fb_insns,
            gpu_draws,
            gpu_readbacks,
            gpu_direct_presents,
            pipelines_cached,
            backend_label: self.kernel.pica.active_backend_label(),
        }
    }
}

/// Decode a CPU-written 3DS column-major LCD framebuffer from guest VRAM into landscape RGBA8.
fn decode_lcd_vram(mem: &Memory3ds, cfg: GspFramebufferConfig, width: u32, height: u32, dst: &mut [u8]) {
    let fmt = cfg.format & 7;
    let bpp: u32 = match fmt {
        0 => 4,
        1 => 3,
        _ => 2,
    };
    let stride = if cfg.stride >= height * bpp { cfg.stride } else { height * bpp };
    let Some(src) = mem.slice_at(cfg.left_fb_vaddr) else {
        return;
    };
    let w = width as usize;
    let h = height as usize;
    let st = stride as usize;
    let bpp_u = bpp as usize;
    let needed = w.saturating_sub(1) * st + h * bpp_u;
    if needed > src.len() || dst.len() < w * h * 4 {
        return;
    }
    match fmt {
        0 => {
            for y in 0..h {
                let srow = (h - 1 - y) * 4;
                let drow = y * w * 4;
                for x in 0..w {
                    let off = x * st + srow;
                    let o = drow + x * 4;
                    dst[o] = src[off + 3];
                    dst[o + 1] = src[off + 2];
                    dst[o + 2] = src[off + 1];
                    dst[o + 3] = 0xFF;
                }
            }
        }
        1 => {
            for y in 0..h {
                let srow = (h - 1 - y) * 3;
                let drow = y * w * 4;
                for x in 0..w {
                    let off = x * st + srow;
                    let o = drow + x * 4;
                    dst[o] = src[off + 2];
                    dst[o + 1] = src[off + 1];
                    dst[o + 2] = src[off];
                    dst[o + 3] = 0xFF;
                }
            }
        }
        2 => {
            for y in 0..h {
                let srow = (h - 1 - y) * 2;
                let drow = y * w * 4;
                for x in 0..w {
                    let off = x * st + srow;
                    let px = u16::from_le_bytes([src[off], src[off + 1]]);
                    let o = drow + x * 4;
                    dst[o] = ((((px >> 11) & 0x1F) * 255) / 31) as u8;
                    dst[o + 1] = ((((px >> 5) & 0x3F) * 255) / 63) as u8;
                    dst[o + 2] = (((px & 0x1F) * 255) / 31) as u8;
                    dst[o + 3] = 0xFF;
                }
            }
        }
        _ => {
            for y in 0..h {
                let srow = (h - 1 - y) * 2;
                let drow = y * w * 4;
                for x in 0..w {
                    let off = x * st + srow;
                    let px = u16::from_le_bytes([src[off], src[off + 1]]);
                    let o = drow + x * 4;
                    dst[o] = ((((px >> 11) & 0x1F) * 255) / 31) as u8;
                    dst[o + 1] = ((((px >> 6) & 0x1F) * 255) / 31) as u8;
                    dst[o + 2] = ((((px >> 1) & 0x1F) * 255) / 31) as u8;
                    dst[o + 3] = 0xFF;
                }
            }
        }
    }
}
