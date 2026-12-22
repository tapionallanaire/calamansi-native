//! Builds a 3DS game into an Android arm64 build package (`code-*/lib<TID>.so`, `code-*/vertex/`,
//! `manifest.json`) on a PC with an installed NDK, the way the app builds it on the device.
//!
//! Push what is in <out_dir>, except `code-cache`, to the device's build folder of the title. Building
//! into the same <out_dir> again compiles only what changed.

use anyhow::{anyhow, bail, Context, Result};
use ctr_runtime::builder::{build_title_package, inspect_ctr_dump, BuildRequest, InstalledAt};
use ctr_runtime::toolchain::Toolchain;
use recomp3ds::abi::Memory;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

const USAGE: &str = "usage: cross_build_android <rom> <out_dir> <rom path on the device> <ndk_dir> [options]
  --update <update.cia> <its path on the device>   build the game's decrypted update's code; add it on the game's page too
  --mods <data_dir> <its path on the device>       build in the code of data_dir/mods/<title id>
  --page-tables                                    for a device with 16 KiB pages
  --jobs <n>                                       compilers at once, 12 when not given";

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mut next = |what: &str| args.next().with_context(|| format!("{what} is missing\n{USAGE}"));
    let rom = PathBuf::from(next("the rom")?);
    let out_dir = std::path::absolute(next("the output folder")?)?;
    let device_rom = next("the rom's path on the device")?;
    let toolchain = Toolchain::ndk(&PathBuf::from(next("the NDK folder")?))?;
    let (mut update, mut mods, mut memory, mut jobs) = (None, None, Memory::Views, 12);
    while let Ok(option) = next("") {
        match option.as_str() {
            "--update" => update = Some((PathBuf::from(next("the update")?), next("the update's path on the device")?)),
            "--mods" => mods = Some((PathBuf::from(next("the mods' data folder")?), next("its path on the device")?)),
            "--page-tables" => memory = Memory::PageTables,
            "--jobs" => jobs = next("the number of jobs")?.parse().context("--jobs takes a number")?,
            other => bail!("{other} is not an option\n{USAGE}"),
        }
    }

    let info = inspect_ctr_dump(&rom)?;
    let title = info.title_id_hex;
    std::fs::create_dir_all(&out_dir)?;
    let shown = AtomicU32::new(0);
    let manifest = build_title_package(
        &BuildRequest {
            update: update.as_ref().map(|(path, _)| path.as_path()),
            mods_dir: mods.as_ref().map(|(path, _)| path.as_path()),
            memory: Some(memory),
            toolchain: Some(&toolchain),
            jobs: Some(jobs),
            installed_at: Some(InstalledAt {
                dump: device_rom,
                update: update.as_ref().map(|(_, at)| at.clone()).unwrap_or_default(),
                mods_dir: mods.as_ref().map(|(_, at)| at.clone()).unwrap_or_default(),
                out_dir: format!("/data/user/0/org.calamansi.native3ds/files/builds/{title}"),
            }),
            ..BuildRequest::new(&rom, &out_dir)
        },
        |progress| {
            if shown.swap(progress.pct, Ordering::Relaxed) != progress.pct {
                println!("[{title}] {}% {}", progress.pct, progress.detail);
            }
        },
    )?;
    if mods.is_some() && manifest.sources.mods_hash.is_empty() {
        return Err(anyhow!("built, but no mod in the --mods folder changes this game's code"));
    }
    println!(
        "[{title}] DONE in {:.1}s ({} overrides, remaster version {}, {memory:?})",
        manifest.build_secs, manifest.override_count, manifest.info.remaster_version
    );
    Ok(())
}
