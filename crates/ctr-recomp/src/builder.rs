//! Peanuts-Native-style on-device "Build" pipeline for Nintendo 3DS titles.
//!
//! Takes the user's own decrypted `.cci` / `.3ds` dump and produces a self-contained native
//! package directory containing:
//! - `recomp.a64`       — flat native AArch64 executable image for `mmap(PROT_READ|PROT_EXEC)`
//! - `jump_table.bin`   — O(1) `(pc - text_vaddr) >> 2 -> byte_offset` native dispatch table
//! - `code.bin`         — decompressed `.text` + `.rodata` + `.data` for guest data/literal reads
//! - `exheader.bin`     — parsed ExHeader (2048 bytes)
//! - `manifest.json`    — build metadata, AOT stats, source dump path, and resolved title profile

use crate::arm_lift::{AOT_SCHEMA_VERSION, AotStats, compile_text_aot};
use crate::ncch::{CtrDumpInfo, extract_ctr_dump};
use crate::profiles::{TitleProfile, profile_for_title};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildManifest {
    pub schema_version: u32,
    pub dump_path: String,
    pub info: CtrDumpInfo,
    pub profile: Option<TitleProfile>,
    pub aot: AotStats,
    pub vk_prewarmed_pipelines: u32,
}

#[derive(Debug, Clone)]
pub struct BuildProgress {
    pub stage: &'static str,
    pub pct: u32,
    pub detail: String,
}

/// Build a native AArch64 title package from `dump_path` into `out_dir`.
pub fn build_title_package<F>(
    dump_path: &Path,
    out_dir: &Path,
    mut on_progress: F,
) -> Result<BuildManifest>
where
    F: FnMut(BuildProgress),
{
    on_progress(BuildProgress {
        stage: "extract",
        pct: 10,
        detail: "Reading NCCH / ExHeader & decompressing ExeFS .code...".to_owned(),
    });

    let extracted = extract_ctr_dump(dump_path)
        .with_context(|| format!("extract 3DS dump {}", dump_path.display()))?;
    let info = extracted.info.clone();
    let profile = profile_for_title(info.title_id);

    // Determine exact `.text` byte range within `.code`
    let text_page_bytes = (info.text.num_pages as usize) * 0x1000;
    let text_size = if info.text.size > 0 {
        (info.text.size as usize).min(extracted.code_bytes.len())
    } else if text_page_bytes > 0 {
        text_page_bytes.min(extracted.code_bytes.len())
    } else {
        extracted.code_bytes.len()
    };
    let text_vaddr = if info.text.vaddr >= 0x0010_0000 {
        info.text.vaddr
    } else {
        0x0010_0000
    };

    on_progress(BuildProgress {
        stage: "aot_compile",
        pct: 35,
        detail: format!(
            "AOT-recompiling {:.2} MiB ARMv6K + VFPv2 .text -> native AArch64...",
            text_size as f64 / (1024.0 * 1024.0)
        ),
    });

    let artifact = compile_text_aot(&extracted.code_bytes[..text_size], text_vaddr);

    on_progress(BuildProgress {
        stage: "write_package",
        pct: 80,
        detail: format!(
            "Writing recomp.a64 ({:.2} MiB, {:.1}% AOT coverage, {} VFPv2 ops)...",
            artifact.code_a64.len() as f64 / (1024.0 * 1024.0),
            artifact.stats.coverage_pct,
            artifact.stats.lifted_vfp_insns
        ),
    });

    fs::create_dir_all(out_dir)
        .with_context(|| format!("create build output dir {}", out_dir.display()))?;

    fs::write(out_dir.join("recomp.a64"), &artifact.code_a64).context("write recomp.a64")?;

    let mut jt_bytes = Vec::with_capacity(artifact.jump_table.len() * 4);
    for &off in &artifact.jump_table {
        jt_bytes.extend_from_slice(&off.to_le_bytes());
    }
    fs::write(out_dir.join("jump_table.bin"), &jt_bytes).context("write jump_table.bin")?;
    fs::write(out_dir.join("code.bin"), &extracted.code_bytes).context("write code.bin")?;
    fs::write(out_dir.join("exheader.bin"), &extracted.exheader_bytes)
        .context("write exheader.bin")?;

    let manifest = BuildManifest {
        schema_version: AOT_SCHEMA_VERSION,
        dump_path: dump_path.to_string_lossy().into_owned(),
        info,
        profile,
        aot: artifact.stats,
        vk_prewarmed_pipelines: 0,
    };

    let manifest_json =
        serde_json::to_string_pretty(&manifest).context("serialize manifest.json")?;
    fs::write(out_dir.join("manifest.json"), manifest_json).context("write manifest.json")?;

    on_progress(BuildProgress {
        stage: "aot_done",
        pct: 90,
        detail: "Native AArch64 binary package built.".to_owned(),
    });

    Ok(manifest)
}

pub fn load_build_manifest(build_dir: &Path) -> Result<BuildManifest> {
    let raw = fs::read_to_string(build_dir.join("manifest.json"))
        .with_context(|| format!("read manifest.json in {}", build_dir.display()))?;
    let manifest: BuildManifest =
        serde_json::from_str(&raw).context("parse build manifest.json")?;
    Ok(manifest)
}

pub fn save_build_manifest(build_dir: &Path, manifest: &BuildManifest) -> Result<()> {
    let manifest_json =
        serde_json::to_string_pretty(manifest).context("serialize manifest.json")?;
    fs::write(build_dir.join("manifest.json"), manifest_json).context("write manifest.json")?;
    Ok(())
}

pub fn build_dir_for_title(base_dir: &Path, title_id_hex: &str) -> PathBuf {
    base_dir.join(title_id_hex.to_ascii_uppercase())
}
