//! On-device and PC AOT static recompilation pipeline for Calamansi Native.
//!
//! Powered by `recomp3ds` (3dsrecomp v9 + CRO modules + native division overrides + bundled hints)
//! plus GARC/mini/LZ11/DVLB vertex shader extraction so Vulkan pre-warms shaders before frame 1.

use crate::profiles::{profile_for_title, TitleProfile};
use anyhow::{anyhow, Context, Result};
use recomp3ds::build::{Event, Options};
use recomp3ds::rom::Title;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Raised whenever builds made before stop running: 3 is recompiler interface 9 (`recomp_abi::ABI`),
/// whose code reaches memory through views.
pub const BUILD_SCHEMA_VERSION: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DumpInfo {
    pub title_id: u64,
    pub title_id_hex: String,
    pub app_title: String,
    pub product_code: String,
    pub is_new3ds: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildManifest {
    pub schema_version: u32,
    pub dump_path: String,
    pub library_path: String,
    pub vertex_dir: String,
    pub info: DumpInfo,
    pub profile: Option<TitleProfile>,
    pub generated_files: usize,
    pub generated_bytes: usize,
    pub override_count: usize,
    pub vertex_shaders_extracted: usize,
    pub build_secs: f32,
    /// The update and code mods compiled in (`content::Laid::identity`), empty for the game alone.
    #[serde(default)]
    pub content_identity: String,
}

#[derive(Debug, Clone)]
pub struct BuildProgress {
    pub pct: u32,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceJudge {
    pub tier: String,
    pub jobs: usize,
    pub why: String,
}

/// Judge whether this Android device has enough CPU/RAM to recompile on-device and optimal job count.
pub fn judge_android_device() -> DeviceJudge {
    let cpuinfo = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let meminfo = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let v = recomp3ds::phone::judge(&cpuinfo, &meminfo);
    let tier = match v.tier {
        recomp3ds::phone::Tier::Blocked => "blocked",
        recomp3ds::phone::Tier::Warned => "warned",
        recomp3ds::phone::Tier::Fine => "fine",
    };
    DeviceJudge {
        tier: tier.to_owned(),
        jobs: v.jobs,
        why: v.why,
    }
}

/// Inspect a `.3ds` / `.cci` / `.cxi` dump header without building.
pub fn inspect_ctr_dump(dump_path: &Path) -> Result<DumpInfo> {
    let title = Title::load(dump_path)
        .map_err(|e| anyhow!("load 3DS dump {}: {e}", dump_path.display()))?;
    let tid = title.program_id();
    let tid_hex = format!("{tid:016X}");
    let profile = profile_for_title(tid);
    let app_title = profile
        .as_ref()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| {
            dump_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| tid_hex.clone())
        });
    let product_code = profile
        .as_ref()
        .map(|p| p.product_code.clone())
        .unwrap_or_else(|| "CTR-P-XXXX".to_owned());
    Ok(DumpInfo {
        title_id: tid,
        title_id_hex: tid_hex,
        app_title,
        product_code,
        is_new3ds: false,
    })
}

/// Build a native AOT shared library (`libtitle.so` / `title.dll`) + extracted vertex shaders
/// from `dump_path` into `out_dir`.
///
/// If `android_llvm_dir` is provided (Android on-device build), configures `recomp3ds` to invoke
/// the unpacked freestanding LLVM 18.1.8 toolchain via `/system/bin/linker64`.
///
/// `data_dir` is where the game's update, DLC and mods are; what they change in its code is compiled in.
#[allow(clippy::too_many_arguments)]
pub fn build_title_package<F>(
    dump_path: &Path,
    out_dir: &Path,
    data_dir: &Path,
    overrides_dir: Option<&Path>,
    android_llvm_dir: Option<&Path>,
    jobs: Option<usize>,
    cancel: Option<&AtomicBool>,
    on_progress: F,
) -> Result<BuildManifest>
where
    F: Fn(BuildProgress) + Sync,
{
    let started = Instant::now();
    on_progress(BuildProgress {
        pct: 3,
        detail: "Inspecting 3DS NCCH / ExHeader & CRO modules...".to_owned(),
    });

    let info = inspect_ctr_dump(dump_path)?;
    let profile = profile_for_title(info.title_id);
    let laid = crate::content::laid(data_dir, info.title_id)?;
    let changes = laid.changes(dump_path, info.title_id, data_dir)?;
    fs::create_dir_all(out_dir)
        .with_context(|| format!("create build dir {}", out_dir.display()))?;

    let work_dir = out_dir.join(".work");
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir)
        .with_context(|| format!("create build work dir {}", work_dir.display()))?;

    // Configure freestanding Android LLVM via /system/bin/linker64 when running on Android
    if let Some(tools) = android_llvm_dir {
        let tmp_dir = work_dir.join("tmp");
        let _ = fs::create_dir_all(&tmp_dir);
        let cflags = format!(
            "-ffreestanding -nostdlibinc -mno-outline-atomics -isystem {}",
            tools.join("include").display()
        );
        // SAFETY: build runs sequentially inside the dedicated builder thread/service
        unsafe {
            std::env::set_var("RECOMP_LOADER", "/system/bin/linker64");
            std::env::set_var("CC", tools.join("bin/clang"));
            std::env::set_var("RECOMP_LD", tools.join("bin/ld.lld"));
            std::env::set_var("RECOMP_TARGET", "aarch64-linux-gnu");
            std::env::set_var("RECOMP_CFLAGS", cflags);
            std::env::set_var("TMPDIR", &tmp_dir);
            if let Some(j) = jobs {
                std::env::set_var("RECOMP_JOBS", j.max(1).to_string());
            }
        }
    } else if let Some(j) = jobs {
        unsafe {
            std::env::set_var("RECOMP_JOBS", j.max(1).to_string());
        }
    }

    // Resolve per-title overrides (e.g. Pokemon Omega Ruby's LZ10/LZ11 decompressor override)
    let resolved_overrides = overrides_dir
        .map(|d| d.join(&info.title_id_hex).join(laid.overrides_folder()))
        .filter(|p| p.is_dir());
    let resolved_overrides = match (&resolved_overrides, &changes) {
        (Some(folder), Some(changes)) => laid.overrides_that_fit(folder, dump_path, changes, &work_dir.join("overrides"))?,
        _ => resolved_overrides,
    };

    on_progress(BuildProgress {
        pct: 8,
        detail: format!(
            "Discovering functions & CRO modules in {}...",
            info.app_title
        ),
    });

    let gen_files = std::sync::atomic::AtomicUsize::new(0);
    let gen_bytes = std::sync::atomic::AtomicUsize::new(0);
    let gen_overrides = std::sync::atomic::AtomicUsize::new(0);

    let module = |path: &str| changes.as_ref().and_then(|c| c.module(path));
    let mods = changes.as_ref().map_or_else(recomp3ds::Mods::default, |changes| {
        log::info!("compiling in the update's and mods' {}", changes.describe());
        recomp3ds::Mods {
            code: changes.code.as_deref(),
            exheader: changes.exheader.as_deref(),
            romfs: Some(&module),
        }
    });
    let options = Options {
        dir: Some(&work_dir),
        overrides: resolved_overrides.as_deref(),
        cancel,
        mods,
        compiler: None,
        // built on the device that runs it, so whatever it can give (views, or page tables on 16 KiB pages)
        memory: None,
        background: false,
    };

    let built_lib = recomp3ds::build::build(dump_path, &options, &|event| match event {
        Event::Generated {
            files,
            bytes,
            overrides,
        } => {
            gen_files.store(files, Ordering::Relaxed);
            gen_bytes.store(bytes, Ordering::Relaxed);
            gen_overrides.store(overrides, Ordering::Relaxed);
            on_progress(BuildProgress {
                pct: 18,
                detail: format!(
                    "Generated {files} C units ({:.1} MiB, {overrides} overrides); compiling native arm64...",
                    bytes as f64 / (1024.0 * 1024.0)
                ),
            });
        }
        Event::Note(note) => {
            log::info!("recomp: {note}");
        }
        Event::Compiled { done, total } => {
            let pct = if total > 0 {
                18 + ((done * 68) / total) as u32
            } else {
                50
            };
            on_progress(BuildProgress {
                pct: pct.min(86),
                detail: format!("Compiling native AOT code ({done}/{total} units)..."),
            });
        }
        Event::Built { took, .. } => {
            on_progress(BuildProgress {
                pct: 88,
                detail: format!("Linked native library in {:.1}s.", took.as_secs_f32()),
            });
        }
        Event::Installed(_) => {}
    })
    .map_err(|e| anyhow!("AOT build failed: {e}"))?;

    let final_lib_name = if cfg!(windows) {
        format!("{}.dll", info.title_id_hex)
    } else {
        format!("lib{}.so", info.title_id_hex)
    };
    let final_lib = out_dir.join(&final_lib_name);
    let _ = fs::remove_file(&final_lib);
    fs::copy(&built_lib, &final_lib).with_context(|| {
        format!(
            "copy compiled library {} -> {}",
            built_lib.display(),
            final_lib.display()
        )
    })?;

    // Set read-only on Android for Android 14+ W^X dynamic-load compliance
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&final_lib, fs::Permissions::from_mode(0o555));
    }

    // Reclaim temporary C/.o files immediately
    let _ = fs::remove_dir_all(&work_dir);

    // Extract all DVLB vertex shaders from ExeFS + RomFS (GARC / mini / LZ11 / SARC / darc / NARC)
    on_progress(BuildProgress {
        pct: 91,
        detail: "Extracting vertex shaders (GARC/BCH/DVLB) for zero-stutter pre-warm...".to_owned(),
    });
    let vertex_dir = out_dir.join("vertex");
    let _ = fs::remove_dir_all(&vertex_dir);
    let vertex_shaders_extracted = match Title::load(dump_path) {
        Ok(title) => {
            let found = recomp3ds::shaders::find(&title);
            recomp3ds::shaders::write_vertex_list(&found, &vertex_dir).unwrap_or(0)
        }
        Err(_) => 0,
    };

    let manifest = BuildManifest {
        schema_version: BUILD_SCHEMA_VERSION,
        dump_path: dump_path.to_string_lossy().into_owned(),
        library_path: final_lib.to_string_lossy().into_owned(),
        vertex_dir: vertex_dir.to_string_lossy().into_owned(),
        info,
        profile,
        generated_files: gen_files.load(Ordering::Relaxed),
        generated_bytes: gen_bytes.load(Ordering::Relaxed),
        override_count: gen_overrides.load(Ordering::Relaxed),
        vertex_shaders_extracted,
        build_secs: started.elapsed().as_secs_f32(),
        content_identity: laid.identity,
    };
    save_build_manifest(out_dir, &manifest)?;

    on_progress(BuildProgress {
        pct: 100,
        detail: format!(
            "Build complete in {:.1}s ({vertex_shaders_extracted} vertex shaders extracted)!",
            manifest.build_secs
        ),
    });

    Ok(manifest)
}

pub fn load_build_manifest(build_dir: &Path) -> Result<BuildManifest> {
    let raw = fs::read_to_string(build_dir.join("manifest.json"))
        .with_context(|| format!("read manifest.json in {}", build_dir.display()))?;
    let manifest: BuildManifest =
        serde_json::from_str(&raw).context("parse build manifest.json")?;
    if manifest.schema_version != BUILD_SCHEMA_VERSION {
        return Err(anyhow!(
            "this game was prepared by another version of Calamansi Native (build format {}, this one runs {BUILD_SCHEMA_VERSION}); prepare it again",
            manifest.schema_version
        ));
    }
    Ok(manifest)
}

pub fn save_build_manifest(build_dir: &Path, manifest: &BuildManifest) -> Result<()> {
    let json = serde_json::to_string_pretty(manifest).context("serialize manifest.json")?;
    fs::write(build_dir.join("manifest.json"), json).context("write manifest.json")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_of_another_format_is_refused_with_why() {
        let dir = std::env::temp_dir().join(format!("ctr-builder-schema-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut manifest = BuildManifest {
            schema_version: BUILD_SCHEMA_VERSION,
            dump_path: String::new(),
            library_path: String::new(),
            vertex_dir: String::new(),
            info: DumpInfo {
                title_id: 0,
                title_id_hex: String::new(),
                app_title: String::new(),
                product_code: String::new(),
                is_new3ds: false,
            },
            profile: None,
            generated_files: 0,
            generated_bytes: 0,
            override_count: 0,
            vertex_shaders_extracted: 0,
            build_secs: 0.0,
            content_identity: String::new(),
        };
        save_build_manifest(&dir, &manifest).unwrap();
        assert!(load_build_manifest(&dir).is_ok());
        manifest.schema_version = 2;
        save_build_manifest(&dir, &manifest).unwrap();
        let error = load_build_manifest(&dir).unwrap_err().to_string();
        let _ = fs::remove_dir_all(&dir);
        assert!(error.contains("prepare it again"), "{error}");
    }
}
