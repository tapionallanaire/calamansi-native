//! Standalone on-device AOT Build + 3x Vulkan Native Benchmark & Pipeline Key Harvester.
//!
//! Usage: `run_native <game.cci> <build_dir> [frames] [res_scale]`

use anyhow::{Result, anyhow};
use ctr_recomp::builder::build_title_package;
use ctr_runtime::input::CtrInputState;
use ctr_runtime::{NativeTitleSession, prewarm_vulkan_for_build};
use std::path::{Path, PathBuf};
use std::time::Instant;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        return Err(anyhow!(
            "Usage: run_native <game.cci> <build_dir> [frames=600] [res_scale=3]"
        ));
    }
    let dump = PathBuf::from(&args[1]);
    let build_dir = PathBuf::from(&args[2]);
    let frames: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(600);
    let scale: u32 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(3);

    let t0 = Instant::now();
    let manifest = build_title_package(&dump, &build_dir, |p| {
        println!("[BUILD {:>3}%] {}: {}", p.pct, p.stage, p.detail);
    })?;
    println!(
        "AOT Build finished in {:.2}s: {:.1}% coverage ({} ARM32 + {} VFPv2 ops), {} direct branches linked, recomp.a64 = {:.2} MiB",
        t0.elapsed().as_secs_f64(),
        manifest.aot.coverage_pct,
        manifest.aot.lifted_arm_insns,
        manifest.aot.lifted_vfp_insns,
        manifest.aot.direct_branches_linked,
        manifest.aot.a64_bytes as f64 / (1024.0 * 1024.0)
    );

    let prewarmed = prewarm_vulkan_for_build(&build_dir, None, None).unwrap_or(0);
    println!("Pre-warmed {prewarmed} Vulkan pipelines.");

    let save_root = build_dir.join("saves");
    let mut sess = NativeTitleSession::launch(&build_dir, &save_root, None, scale, false, None)?;
    println!("Launched {} at {}x ({})", manifest.info.product_code, scale, sess.stats().backend_label);

    let run_t0 = Instant::now();
    for f in 0..frames {
        let mut inp = CtrInputState::default();
        // Periodically press A/Start after intro frames to advance past title screens
        if f > 240 && (f % 90) < 6 {
            inp.buttons_mask = 1 << 0; // A
        }
        sess.step_frame(inp);
        if (f + 1) % 120 == 0 {
            let st = sess.stats();
            println!(
                "frame {:>4}: fps={:.1} aot={:.2}% (aot={} fb={}) draws={} readbacks={} pipes={}",
                f + 1,
                st.fps,
                st.aot_ratio_pct,
                st.aot_insns,
                st.fallback_insns,
                st.gpu_draws,
                st.gpu_readbacks,
                st.pipelines_cached
            );
        }
    }
    let dt = run_t0.elapsed().as_secs_f64();
    let st = sess.stats();
    if let Ok(dump_dir) = std::env::var("CALAMANSI_DUMP_PPM") {
        if let Some(vk) = sess.kernel.pica.vk_mut() {
            for slot in 0..2 {
                if let Some((w, h, from_rt, flip_v, data)) = vk.readback_display_slot_full_res(slot) {
                    let nz = data
                        .chunks_exact(4)
                        .filter(|p| p[0] > 2 || p[1] > 2 || p[2] > 2)
                        .count();
                    println!(
                        "PPM slot[{slot}] {w}x{h} from_rt={from_rt} flip_v={flip_v} non_black_px={nz}/{}",
                        w * h
                    );
                    let ppm_path = Path::new(&dump_dir).join(format!("ds{slot}.ppm"));
                    let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
                    ppm.reserve((w * h * 3) as usize);
                    for px in data.chunks_exact(4) {
                        ppm.push(px[0]);
                        ppm.push(px[1]);
                        ppm.push(px[2]);
                    }
                    let _ = std::fs::write(&ppm_path, &ppm);
                }
            }
        }
    }
    sess.save_caches();
    println!(
        "DONE {} frames in {:.2}s ({:.1} avg FPS) | AOT={:.2}% | draws={} | readbacks={} | cached_pipes={}",
        frames,
        dt,
        frames as f64 / dt.max(0.001),
        st.aot_ratio_pct,
        st.gpu_draws,
        st.gpu_readbacks,
        st.pipelines_cached
    );
    Ok(())
}
