//! Standalone CLI to build a native AArch64 package from a user's decrypted `.cci`/`.3ds` dump.

use anyhow::{Context, Result, anyhow};
use ctr_recomp::builder::build_title_package;
use std::path::PathBuf;
use std::time::Instant;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        return Err(anyhow!(
            "Usage: ctr_build <path/to/game.cci> <output_build_dir>"
        ));
    }
    let dump = PathBuf::from(&args[1]);
    let out = PathBuf::from(&args[2]);
    let t0 = Instant::now();
    let manifest = build_title_package(&dump, &out, |p| {
        println!("[{:>3}%] {}: {}", p.pct, p.stage, p.detail);
    })
    .with_context(|| format!("failed to build {}", dump.display()))?;
    let elapsed = t0.elapsed().as_secs_f64();
    println!(
        "\nBuilt {} ({}) in {:.2}s:\n  .text: {:.2} MiB ({} ARM32 insns)\n  AOT lifted: {} ({:.2}%, incl. {} VFPv2 FP ops)\n  Fallback: {} insns\n  Direct branches linked: {}\n  Indirect dispatches: {}\n  recomp.a64 size: {:.2} MiB",
        manifest.info.product_code,
        manifest.info.title_id_hex,
        elapsed,
        manifest.aot.text_bytes as f64 / (1024.0 * 1024.0),
        manifest.aot.total_arm_insns,
        manifest.aot.lifted_arm_insns,
        manifest.aot.coverage_pct,
        manifest.aot.lifted_vfp_insns,
        manifest.aot.fallback_insns,
        manifest.aot.direct_branches_linked,
        manifest.aot.indirect_dispatches,
        manifest.aot.a64_bytes as f64 / (1024.0 * 1024.0),
    );
    Ok(())
}
