//! Non-destructive save import from existing Citra / Azahar / Calamansi installations.

use std::fs;
use std::path::{Path, PathBuf};

/// Copies existing Citra / Azahar save data into `<data_dir>/user/savedata/<TITLE_ID>/`
/// if and only if our destination save folder is empty. Originals are never modified.
pub fn maybe_import_existing_save(title_id: u64, data_dir: &Path) -> bool {
    let dst = data_dir
        .join("user")
        .join("savedata")
        .join(format!("{title_id:016X}"));
    let _ = fs::create_dir_all(&dst);
    let already_has_files = fs::read_dir(&dst)
        .ok()
        .and_then(|mut it| it.next())
        .is_some();
    if already_has_files {
        return false;
    }

    let hi = format!("{:08x}", (title_id >> 32) as u32);
    let lo = format!("{:08x}", title_id as u32);
    let rel = format!(
        "sdmc/Nintendo 3DS/00000000000000000000000000000000/00000000000000000000000000000000/title/{hi}/{lo}/data/00000001"
    );
    let candidates = [
        PathBuf::from(format!("/sdcard/citra-emu/{rel}")),
        PathBuf::from(format!("/storage/emulated/0/citra-emu/{rel}")),
        PathBuf::from(format!("/sdcard/Azahar/{rel}")),
        PathBuf::from(format!("/storage/emulated/0/Azahar/{rel}")),
        PathBuf::from(format!("/sdcard/Calamansi/{rel}")),
        PathBuf::from(format!("/storage/emulated/0/Calamansi/{rel}")),
    ];

    for src in &candidates {
        if src.is_dir() && fs::read_dir(src).ok().and_then(|mut it| it.next()).is_some() {
            copy_dir_recursive(src, &dst);
            log::info!("imported existing save from {} -> {}", src.display(), dst.display());
            return true;
        }
    }
    false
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
