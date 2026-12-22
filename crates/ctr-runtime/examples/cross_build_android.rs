//! Cross-compile a 3DS ROM into an Android arm64 Calamansi Native build package
//! (`lib<TID>.so`, `vertex/`, `manifest.json`) on a host PC using NDK Clang + LLD.
//!
//! Usage:
//!   cross_build_android <local_rom> <out_dir> <device_dump_path> <titles_dir> <clang_exe> <lld_exe> <include_dir> [jobs]

use anyhow::{anyhow, Context, Result};
use ctr_runtime::builder::{inspect_ctr_dump, save_build_manifest, BuildManifest, BUILD_SCHEMA_VERSION};
use ctr_runtime::profiles::profile_for_title;
use recomp3ds::build::{Event, Options};
use recomp3ds::rom::Title;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 8 {
        return Err(anyhow!(
            "usage: {} <local_rom> <out_dir> <device_dump_path> <titles_dir> <clang_exe> <lld_exe> <include_dir> [jobs]",
            args[0]
        ));
    }
    let rom_path = PathBuf::from(&args[1]);
    let out_dir = PathBuf::from(&args[2]);
    let device_dump_path = args[3].clone();
    let titles_dir = PathBuf::from(&args[4]);
    let clang_exe = PathBuf::from(&args[5]);
    let lld_exe = PathBuf::from(&args[6]);
    let include_dir = PathBuf::from(&args[7]);
    let jobs: usize = args.get(8).and_then(|s| s.parse().ok()).unwrap_or(12);

    let started = Instant::now();
    let info = inspect_ctr_dump(&rom_path)?;
    let profile = profile_for_title(info.title_id);
    fs::create_dir_all(&out_dir)?;

    let work_dir = out_dir.join(".work");
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir)?;

    let cflags = format!(
        "-fPIC -fvisibility=hidden -ffreestanding -nostdlibinc -mno-outline-atomics -isystem {}",
        include_dir.display()
    );
    unsafe {
        std::env::remove_var("RECOMP_LOADER");
        std::env::set_var("CC", &clang_exe);
        std::env::set_var("RECOMP_LD", &lld_exe);
        std::env::set_var("RECOMP_TARGET", "aarch64-linux-gnu");
        std::env::set_var("RECOMP_CFLAGS", &cflags);
        std::env::set_var("RECOMP_JOBS", jobs.max(1).to_string());
    }

    let overrides_dir = titles_dir.join(&info.title_id_hex).join("overrides");
    let resolved_overrides = overrides_dir.is_dir().then_some(overrides_dir);

    let gen_files = AtomicUsize::new(0);
    let gen_bytes = AtomicUsize::new(0);
    let gen_overrides = AtomicUsize::new(0);

    let options = Options {
        dir: Some(&work_dir),
        overrides: resolved_overrides.as_deref(),
        cancel: None,
        mods: recomp3ds::Mods::default(),
        compiler: None,
        // the handhelds this builds for have 4 KiB pages, which views need
        memory: Some(recomp3ds::abi::Memory::Views),
        background: false,
    };

    let built_lib = recomp3ds::build::build(&rom_path, &options, &|event| match event {
        Event::Generated { files, bytes, overrides } => {
            gen_files.store(files, Ordering::Relaxed);
            gen_bytes.store(bytes, Ordering::Relaxed);
            gen_overrides.store(overrides, Ordering::Relaxed);
            println!(
                "[{}] generated {} files ({:.1} MiB, {} overrides)",
                info.title_id_hex,
                files,
                bytes as f64 / (1024.0 * 1024.0),
                overrides
            );
        }
        Event::Compiled { done, total } => {
            if done == total || done % 50 == 0 {
                println!("[{}] compiled {done}/{total}", info.title_id_hex);
            }
        }
        Event::Built { took, .. } => {
            println!("[{}] linked in {:.1}s", info.title_id_hex, took.as_secs_f32());
        }
        _ => {}
    })
    .map_err(|e| anyhow!("AOT cross-build failed: {e}"))?;

    let final_lib_name = format!("lib{}.so", info.title_id_hex);
    let final_lib = out_dir.join(&final_lib_name);
    let _ = fs::remove_file(&final_lib);
    fs::copy(&built_lib, &final_lib).with_context(|| format!("copy {} -> {}", built_lib.display(), final_lib.display()))?;
    let _ = fs::remove_dir_all(&work_dir);

    let vertex_dir = out_dir.join("vertex");
    let _ = fs::remove_dir_all(&vertex_dir);
    let vertex_shaders_extracted = match Title::load(&rom_path) {
        Ok(title) => {
            let found = recomp3ds::shaders::find(&title);
            recomp3ds::shaders::write_vertex_list(&found, &vertex_dir).unwrap_or(0)
        }
        Err(_) => 0,
    };

    let device_build_root = format!("/data/user/0/org.calamansi.native3ds/files/builds/{}", info.title_id_hex);
    let manifest = BuildManifest {
        schema_version: BUILD_SCHEMA_VERSION,
        dump_path: device_dump_path,
        library_path: format!("{device_build_root}/{final_lib_name}"),
        vertex_dir: format!("{device_build_root}/vertex"),
        info,
        profile,
        generated_files: gen_files.load(Ordering::Relaxed),
        generated_bytes: gen_bytes.load(Ordering::Relaxed),
        override_count: gen_overrides.load(Ordering::Relaxed),
        vertex_shaders_extracted,
        build_secs: started.elapsed().as_secs_f32(),
        content_identity: String::new(),
    };
    save_build_manifest(&out_dir, &manifest)?;
    println!(
        "[{}] DONE in {:.1}s ({} VS, {:.1} MiB .so)",
        manifest.info.title_id_hex,
        manifest.build_secs,
        manifest.vertex_shaders_extracted,
        fs::metadata(&final_lib)?.len() as f64 / (1024.0 * 1024.0)
    );
    Ok(())
}
