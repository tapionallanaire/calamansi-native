//! mods, in the data dir's mods folder under the title id, laid out the way Luma3DS and Citra take them

use std::path::{Path, PathBuf};

use zakuro_common::memory_map::PAGE_SIZE;
use zakuro_fs::layered::Patches;
use zakuro_fs::ncch::ExHeader;
use zakuro_fs::{lz77, patch, FsError, Title};

use crate::loader::CodeLayout;

/// the folder a title's mods go in.
pub fn dir(data_dir: &Path, program_id: u64) -> PathBuf {
    let mods = data_dir.join("mods");
    let upper = mods.join(format!("{program_id:016X}"));
    let lower = mods.join(format!("{program_id:016x}"));
    if !upper.exists() && lower.exists() { lower } else { upper }
}

/// a title's texture pack folder inside its mods folder, laid out like Citra's load/textures/<title id>
pub fn textures(data_dir: &Path, program_id: u64) -> PathBuf {
    dir(data_dir, program_id).join("textures")
}

/// resolves the active texture pack folder for a title:
/// 1. `<data_dir>/mods/<TID>/textures` when present and non-empty
/// 2. respects `<data_dir>/mods/<TID>/textures.disabled` or `.external_textures_disabled` (returns None)
/// 3. optional `ZAKURO_TEXTURE_PACK_DIR` override
/// 4. on Android, shared Citra/Azahar folders (`/sdcard/citra-emu/load/textures/<TID>`, etc.)
pub fn textures_resolved(data_dir: &Path, program_id: u64) -> Option<PathBuf> {
    let mod_dir = dir(data_dir, program_id);
    let local = mod_dir.join("textures");
    if std::fs::read_dir(&local).is_ok_and(|mut entries| entries.next().is_some()) {
        return Some(local);
    }
    if mod_dir.join("textures.disabled").is_dir() || mod_dir.join(".external_textures_disabled").is_file() {
        return None;
    }
    if let Some(explicit) = std::env::var_os("ZAKURO_TEXTURE_PACK_DIR").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(explicit);
        if path.is_dir() {
            return Some(path);
        }
    }
    #[cfg(target_os = "android")]
    {
        let upper = format!("{program_id:016X}");
        let lower = format!("{program_id:016x}");
        for root in [
            "/sdcard/citra-emu/load/textures",
            "/sdcard/azahar-emu/load/textures",
            "/sdcard/azahar/load/textures",
        ] {
            for name in [&upper, &lower] {
                let candidate = Path::new(root).join(name);
                if std::fs::read_dir(&candidate).is_ok_and(|mut entries| entries.next().is_some()) {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// files changing a title's code, each in the mod's folder or its exefs folder
const CODE: [&str; 3] = ["code.bin", "code.ips", "code.bps"];

/// the folder, in a title's mods folder, of IPS patches that each change the
/// code, applied in the order of their names after code.ips. the 3DSFE mod
/// loader keeps a mod's patches there, and ExaltDS stages its mod layers'
/// patches there as `<layer number>-<layer>-<patch>.ips`.
const IPS_DIR: &str = "ips";

/// the extended header a mod gives in place of the title's, in its folder,
/// which a mod that makes the code longer needs.
const EXHEADER: &str = "exheader.bin";

/// does the title's mods folder hold a mod
pub fn present(data_dir: &Path, program_id: u64) -> bool {
    let dir = dir(data_dir, program_id);
    let files = ["romfs", "romfs_ext"].iter().any(|part| std::fs::read_dir(dir.join(part)).is_ok_and(|mut entries| entries.next().is_some()));
    files || CODE.iter().any(|name| find(&dir, name).is_some()) || ips_patches(&dir).is_ok_and(|patches| !patches.is_empty()) || dir.join(EXHEADER).is_file()
}

/// the files of the title's mods that change what gets recompiled: its code, its
/// exheader and the modules in its RomFS, each once, in the order of their paths.
pub fn code_files(data_dir: &Path, program_id: u64) -> std::io::Result<Vec<PathBuf>> {
    let dir = dir(data_dir, program_id);
    let mut files: Vec<PathBuf> = CODE.iter().filter_map(|name| find(&dir, name)).collect();
    files.extend(ips_patches(&dir).map_err(|error| std::io::Error::other(error.to_string()))?);
    files.extend(Some(dir.join(EXHEADER)).filter(|path| path.is_file()));
    for part in ["romfs", "romfs_ext"] {
        let root = dir.join(part);
        let mut pending = Vec::from_iter(root.is_dir().then(|| root.clone()));
        while let Some(folder) = pending.pop() {
            for entry in std::fs::read_dir(&folder)? {
                let path = entry?.path();
                if path.is_dir() {
                    pending.push(path);
                    continue;
                }
                let Ok(inside) = path.strip_prefix(&root) else { continue };
                let inside = inside.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
                // a patch, or a .stub that takes a file out, is named after the file it changes
                let changes = [".ips", ".bps", ".stub"].iter().find_map(|end| inside.strip_suffix(end)).unwrap_or(&inside);
                if crate::recompile_changes::is_module(changes) {
                    files.push(path);
                }
            }
        }
    }
    files.sort();
    Ok(files)
}

/// the .ips files in the title's ips folder, in the order they apply. an
/// error when the folder is there but can't be read.
fn ips_patches(dir: &Path) -> Result<Vec<PathBuf>, FsError> {
    let folder = dir.join(IPS_DIR);
    if !folder.is_dir() {
        return Ok(Vec::new());
    }
    let in_mod = |error: std::io::Error| FsError::from(error).in_mod(&folder);
    let mut patches = Vec::new();
    for entry in std::fs::read_dir(&folder).map_err(in_mod)? {
        let path = entry.map_err(in_mod)?.path();
        if path.is_file() && path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("ips")) {
            patches.push(path);
        }
    }
    patches.sort_by_key(|path| path.file_name().map(|name| name.to_ascii_lowercase()));
    Ok(patches)
}

/// the exheader.bin of the title's mods, the 0x400 bytes that describe the
/// program and what they say, none when the mods have none. the code in the
/// ExeFS is the game's own, so whether it is compressed stays as the game's
/// exheader says. an error, which refuses the launch as Luma3DS does, when
/// it can't be read or isn't this game's: its code starting elsewhere (another
/// game's, or still encrypted) or its segments not fitting.
pub fn exheader(title: &Title, data_dir: &Path) -> Result<Option<(Vec<u8>, ExHeader)>, FsError> {
    let path = dir(data_dir, title.program_id()).join(EXHEADER);
    if !path.is_file() {
        return Ok(None);
    }
    let mut bytes = std::fs::read(&path).map_err(|error| FsError::from(error).in_mod(&path))?;
    let Some(described) = bytes.get(..ExHeader::HASHED_SIZE) else {
        return Err(FsError::bad_mod(&path, format!("it is {} bytes, an exheader has {}", bytes.len(), ExHeader::HASHED_SIZE)));
    };
    let mut exheader = ExHeader::parse(described).map_err(|error| error.in_mod(&path))?;
    if exheader.text.address != title.exheader.text.address {
        return Err(FsError::bad_mod(&path, "it is another game's exheader, or still encrypted"));
    }
    if CodeLayout::of(&exheader).is_none() {
        return Err(FsError::bad_mod(&path, "its code segments don't fit in memory"));
    }
    exheader.compress_code = title.exheader.compress_code;
    bytes.truncate(ExHeader::HASHED_SIZE);
    bytes[0x0D] = bytes[0x0D] & !1 | title.exheader.compress_code as u8;
    Ok(Some((bytes, exheader)))
}

fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    [dir.join("exefs").join(name), dir.join(name)].into_iter().find(|path| path.is_file())
}

/// a patch format, applying a patch to data, growing it to at most limit bytes.
type Patch = fn(&[u8], &[u8], usize) -> Result<Vec<u8>, FsError>;

/// the title's code with its mods' changes to it, a code.bin in its place,
/// then a code.ips or code.bps patch over it, then the patches in the ips
/// folder, and whether there were any. the code may grow only as far as the
/// title's segments and BSS reach. a mod file that can't be read or applied
/// is an error naming it, which refuses the launch as Luma3DS does, rather
/// than running the game with part of the mod.
pub fn code(title: &Title, data_dir: Option<&Path>) -> Result<(Vec<u8>, bool), FsError> {
    let original = title.code()?;
    let Some(data_dir) = data_dir else {
        return Ok((original, false));
    };
    let mut code = original.clone();
    let dir = dir(data_dir, title.program_id());
    // a layout that overflows can hold no mod's code; map_code refuses it
    let limit = CodeLayout::of(&title.exheader).map_or(0, |layout| layout.limit());
    if let Some(path) = find(&dir, "code.bin") {
        let bytes = std::fs::read(&path).map_err(|error| FsError::from(error).in_mod(&path))?;
        code = decompressed(bytes, title);
        if code.len() > limit {
            return Err(FsError::bad_mod(&path, format!("it is 0x{:X} bytes, the game has room for 0x{limit:X}", code.len())));
        }
        log::info!("mods: the game's code is {}", path.display());
    }
    let patches: [(&str, Patch); 2] = [("code.ips", patch::ips), ("code.bps", patch::bps)];
    for (name, apply) in patches {
        let Some(path) = find(&dir, name) else { continue };
        code = patched(&path, &code, apply, limit)?;
    }
    for path in ips_patches(&dir)? {
        code = patched(&path, &code, patch::ips, limit)?;
    }
    let modded = code != original;
    Ok((code, modded))
}

/// code with the patch at path applied, or an error naming the patch.
fn patched(path: &Path, code: &[u8], apply: Patch, limit: usize) -> Result<Vec<u8>, FsError> {
    let patch = std::fs::read(path).map_err(|error| FsError::from(error).in_mod(path))?;
    let patched = apply(&patch, code, limit).map_err(|error| error.in_mod(path))?;
    log::info!("mods: {} patched the game's code", path.display());
    Ok(patched)
}

/// a code.bin as the game runs it. most are kept decompressed, one that is
/// too short for the segments the exheader describes is still compressed.
fn decompressed(bytes: Vec<u8>, title: &Title) -> Vec<u8> {
    let exheader = &title.exheader;
    let needed = (exheader.text.num_pages + exheader.rodata.num_pages) * PAGE_SIZE + exheader.data.size;
    if bytes.len() >= needed as usize {
        return bytes;
    }
    lz77::decompress(&bytes).unwrap_or(bytes)
}

/// lays the title's mods over it, its exheader and its files, over the
/// update's files too, saying in the log what they changed. an error, which
/// refuses the launch as Luma3DS does, when any of it can't be laid: a file
/// that can't be read, or a file patch that applies to none of the game's
/// and update's files it is for.
pub fn lay(title: &mut Title, data_dir: Option<&Path>) -> Result<(), FsError> {
    let Some(data_dir) = data_dir else {
        return Ok(());
    };
    let dir = dir(data_dir, title.program_id());
    if !dir.is_dir() {
        return Ok(());
    }
    if let Some((_, exheader)) = exheader(title, data_dir)? {
        log::info!("mods: the game's exheader is {}", dir.join(EXHEADER).display());
        title.exheader = exheader;
    }
    let mut patches = Patches::default();
    match title.lay_mods(&dir, &mut patches).map_err(|error| error.in_mod(&dir))? {
        Some(changes) => log::info!(
            "mods from {}: {} files replaced, {} added, {} patched, {} removed",
            dir.display(),
            changes.replaced,
            changes.added,
            changes.patched,
            changes.removed
        ),
        None => log::info!("mods: {} changes nothing in the game's files", dir.display()),
    }
    // and over the update's files, a game reads those besides its own
    if let Some(update) = title.update_mut() {
        if let Some(changes) = update.title.lay_mods(&dir, &mut patches).map_err(|error| error.in_mod(&dir))? {
            log::info!(
                "mods over the update's files: {} replaced, {} added, {} patched, {} removed",
                changes.replaced,
                changes.added,
                changes.patched,
                changes.removed
            );
        }
    }
    match patches.unapplied() {
        Some((path, why)) => Err(why.in_mod(&path)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zakuro_fs::testing::{ncch, write};

    const GAME: u64 = 0x0004_0000_00AB_CD01;

    /// an IPS patch that writes bytes at offset.
    fn ips(offset: u32, bytes: &[u8]) -> Vec<u8> {
        let mut out = b"PATCH".to_vec();
        out.extend_from_slice(&offset.to_be_bytes()[1..]);
        out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        out.extend_from_slice(bytes);
        out.extend_from_slice(b"EOF");
        out
    }

    /// a game whose code is 16 bytes of text in one page, with files.
    fn game(test: &str, files: &[(&str, &[u8])]) -> Title {
        let path = write(test, "game.cxi", &ncch(GAME, Some(&[0u8; 16]), files));
        Title::load(&path).unwrap()
    }

    fn title(test: &str) -> Title {
        game(test, &[])
    }

    fn mods(test: &str) -> (PathBuf, PathBuf) {
        let data = std::env::temp_dir().join(format!("zakuro-mods-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let dir = dir(&data, GAME);
        std::fs::create_dir_all(dir.join(IPS_DIR)).unwrap();
        (data, dir)
    }

    /// the mod file a refusal names.
    fn refused(error: FsError) -> PathBuf {
        match error {
            FsError::ModFile { file, .. } => file,
            other => panic!("not a refused mod: {other}"),
        }
    }

    #[test]
    fn ips_folder_patches_apply_in_name_order_after_code_ips() {
        let (data, dir) = mods("order");
        let title = title("order");
        // the later name wins where two patches write the same byte; code.ips goes before them all
        std::fs::write(dir.join("code.ips"), ips(0, &[9, 9, 9])).unwrap();
        std::fs::write(dir.join(IPS_DIR).join("10-b.IPS"), ips(1, &[2])).unwrap();
        std::fs::write(dir.join(IPS_DIR).join("02-a.ips"), ips(1, &[1, 1])).unwrap();
        std::fs::write(dir.join(IPS_DIR).join("notes.txt"), b"not a patch").unwrap();
        let (code, modded) = code(&title, Some(&data)).unwrap();
        assert!(modded);
        assert_eq!(&code[..4], &[9, 2, 1, 0]);
        assert!(present(&data, GAME));
        let _ = std::fs::remove_dir_all(data);
    }

    /// the owner's choice (2026-12-10): a mod that can't be applied whole
    /// refuses the launch, naming the file, as Luma3DS does, where it used to
    /// be skipped and the rest run.
    #[test]
    fn a_broken_ips_patch_refuses_the_game_naming_it() {
        let (data, dir) = mods("broken");
        let title = title("broken");
        std::fs::write(dir.join(IPS_DIR).join("1-bad.ips"), b"nope").unwrap();
        std::fs::write(dir.join(IPS_DIR).join("2-good.ips"), ips(3, &[7])).unwrap();
        let error = code(&title, Some(&data)).unwrap_err();
        assert!(error.to_string().contains("Turn that mod off"));
        assert_eq!(refused(error), dir.join(IPS_DIR).join("1-bad.ips"));
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn code_grown_past_the_games_memory_is_refused() {
        let (data, dir) = mods("grown");
        let title = title("grown");
        // one page of text, no BSS: the code may reach 0x1000 bytes
        std::fs::write(dir.join("code.ips"), ips(0xFFF, &[1])).unwrap();
        assert_eq!(code(&title, Some(&data)).unwrap().0.len(), 0x1000);
        std::fs::write(dir.join("code.ips"), ips(0x1000, &[1])).unwrap();
        assert_eq!(refused(code(&title, Some(&data)).unwrap_err()), dir.join("code.ips"));
        std::fs::remove_file(dir.join("code.ips")).unwrap();
        std::fs::write(dir.join("code.bin"), vec![0xAA; 0x1001]).unwrap();
        assert_eq!(refused(code(&title, Some(&data)).unwrap_err()), dir.join("code.bin"));
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn another_games_exheader_is_refused() {
        let (data, dir) = mods("exheader");
        let mut title = title("exheader");
        let mut exheader = vec![0; 0x400];
        exheader[0x10..0x1C].copy_from_slice(&[0x0020_0000u32, 1, 16].map(u32::to_le_bytes).concat());
        std::fs::write(dir.join(EXHEADER), &exheader).unwrap();
        assert_eq!(refused(lay(&mut title, Some(&data)).unwrap_err()), dir.join(EXHEADER));
        // one whose segment says it is bigger than its pages can't be mapped
        exheader[0x10..0x1C].copy_from_slice(&[0x0010_0000u32, 1, 0x2000].map(u32::to_le_bytes).concat());
        std::fs::write(dir.join(EXHEADER), &exheader).unwrap();
        assert_eq!(refused(lay(&mut title, Some(&data)).unwrap_err()), dir.join(EXHEADER));
        std::fs::write(dir.join(EXHEADER), [0; 12]).unwrap();
        assert_eq!(refused(lay(&mut title, Some(&data)).unwrap_err()), dir.join(EXHEADER));
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_file_patch_that_applies_nowhere_refuses_the_game() {
        let (data, dir) = mods("file-patch");
        let mut title = game("file-patch", &[("a.bin", b"aaaa")]);
        std::fs::create_dir_all(dir.join("romfs_ext")).unwrap();
        std::fs::write(dir.join("romfs_ext").join("a.bin.ips"), b"nope").unwrap();
        assert_eq!(refused(lay(&mut title, Some(&data)).unwrap_err()), dir.join("romfs_ext").join("a.bin.ips"));
        std::fs::write(dir.join("romfs_ext").join("a.bin.ips"), ips(0, b"A")).unwrap();
        lay(&mut title, Some(&data)).unwrap();
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn an_empty_ips_folder_is_no_mod() {
        let (data, _) = mods("empty");
        assert!(!present(&data, GAME));
        let _ = std::fs::remove_dir_all(data);
    }
}
