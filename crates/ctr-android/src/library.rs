//! JNI for the list of games (`org.calamansi.native3ds.home.LibraryBridge`): what a game file is, in every format the
//! emulation reads, and the titles installed for it. `user` is the emulation's user folder everywhere here.

use super::{android_log, jstr, ret_jstr};
use cal3ds_android::game_info::{self, GameInfo, MetadataCache};
use cal3ds_android::session::calls;
use cal3ds_common::container::{open_z3ds, TarArchive};
use cal3ds_common::files::{self, RandomRead, UserDirs};
use cal3ds_core::bundled_mods::{self, BundledMod};
use cal3ds_core::loader;
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::smdh::Smdh;
use cal3ds_fs::title::Cia;
use cal3ds_fs::title_paths;
use cal3ds_hle::am_install::{self, InstallStatus};
use cal3ds_hle::fs::installed_on;
use cal3ds_hle::loader_api::FileType;
use cal3ds_vulkan::shader_pack;
use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jint, jlong, jshortArray, jstring};
use jni::JNIEnv;
use serde_json::{json, Value};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

const ENGLISH: u8 = 1;

/// Games, demos and what comes with the console. Updates and DLC are none, and neither is a module of the system.
fn is_game(title_id: u64) -> bool {
    title_id == 0 || matches!(title_id >> 32, 0x0004_0000 | 0x0004_0002 | 0x0004_0010)
}

/// A .cia, which the emulation starts only once it is installed.
struct Package {
    title_id: u64,
    encrypted: bool,
    smdh: Option<Smdh>,
}

/// Of a bundle, the game in it. None for one that is damaged or no .cia.
fn package(path: &Path) -> Option<Package> {
    fn read(file: Arc<dyn RandomRead>) -> Option<Package> {
        let file = open_z3ds(file.clone()).ok()?.unwrap_or(file);
        let cia = Cia::open(file).ok()?;
        Some(Package { title_id: cia.tmd.title_id, encrypted: cia.tmd.has_encrypted_content(Some(&cia.layout)), smdh: cia.smdh })
    }
    let file = files::open_random(path).ok()?;
    if let Ok(Some(bundle)) = TarArchive::open(file.clone()) {
        let parts = bundle.files().iter().filter_map(|part| read(bundle.open_file(&part.name).ok()?));
        return parts.into_iter().find(|part| is_game(part.title_id));
    }
    let mut found = read(file)?;
    // its contents can be encrypted a second time, as on a game card
    found.encrypted |= am_install::check_cia(path).0 == InstallStatus::Encrypted;
    Some(found)
}

fn is_package(path: &Path) -> bool {
    path.extension().is_some_and(|ending| loader::guess_from_extension(&ending.to_string_lossy()) == FileType::Cia)
}

/// The names in an icon file can have a line break where the HOME menu breaks them.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn row(path: &Path, title_id: u64, name: &str, encrypted: bool, package: bool, installed: bool) -> Value {
    json!({
        "path": path, "title_id": format!("{title_id:016X}"), "name": one_line(name), "encrypted": encrypted,
        "package": package, "installed": installed,
    })
}

fn game(dirs: &UserDirs, game: &GameInfo) -> Option<Value> {
    // nobody can tell whether an encrypted file is a program
    let shown = is_game(game.title_id) && (game.executable || game.encrypted);
    shown.then(|| row(&game.path, game.title_id, &game.title, game.encrypted, false, installed_on(dirs, &game.path).is_some()))
}

/// The files of the titles installed for the emulation.
fn installed(dirs: &UserDirs) -> Vec<PathBuf> {
    let places = [(MediaType::Sdmc, 0x0004_0000u64), (MediaType::Sdmc, 0x0004_0002), (MediaType::Nand, 0x0004_0010)];
    let mut found = Vec::new();
    for (media, high) in places {
        let mut names = files::list(&title_paths::media_title_path(dirs, media).join(format!("{high:08x}"))).unwrap_or_default();
        names.sort_unstable();
        let titles = names.iter().filter_map(|name| u32::from_str_radix(name, 16).ok());
        found.extend(titles.map(|low| program(dirs, media, high << 32 | u64::from(low))).filter(|path| files::exists(path)));
    }
    found
}

fn program(dirs: &UserDirs, media: MediaType, title_id: u64) -> PathBuf {
    title_paths::content_path(dirs, media, title_id, 0, false)
}

/// What `path` is: its row, `"game": false` for one that is no game, and none for one that can't be read. `read` is for
/// all but a .cia.
fn look(dirs: &UserDirs, path: &Path, read: impl FnOnce() -> std::io::Result<GameInfo>) -> Option<Value> {
    // a damaged file must cost its own row and not the list
    let found = catch_unwind(AssertUnwindSafe(|| {
        if !is_package(path) {
            return Some(game(dirs, &read().ok()?));
        }
        let found = package(path)?;
        let name = found.smdh.map(|smdh| smdh.long_title(ENGLISH)).unwrap_or_default();
        Some(is_game(found.title_id).then(|| row(path, found.title_id, &name, found.encrypted, true, false)))
    }));
    match found {
        Ok(found) => Some(found?.unwrap_or_else(|| json!({ "path": path, "game": false }))),
        Err(_) => {
            log::error!("reading {} failed unexpectedly", path.display());
            None
        }
    }
}

/// A [`look`] at each of `paths` and at what is installed. What a file said is kept in `cache` until it changes.
fn scan(dirs: &UserDirs, cache: &Path, paths: Vec<PathBuf>) -> Vec<Value> {
    let mut cache = MetadataCache::open(cache);
    let all = paths.into_iter().chain(installed(dirs));
    let rows = all.filter_map(|path| look(dirs, &path, || cache.get(&path, dirs))).collect();
    if let Err(e) = cache.store() {
        log::warn!("the list of games was not kept: {e}");
    }
    rows
}

/// What the last [`scan`] found and is still there, without a look into any file. No .cia is among them.
fn known(dirs: &UserDirs, cache: &Path) -> Vec<Value> {
    MetadataCache::open(cache).games(dirs).iter().filter(|known| known.path.is_file()).filter_map(|known| game(dirs, known)).collect()
}

/// 48x48 pixels, RGB565.
fn icon(dirs: &UserDirs, path: &Path) -> Option<Vec<u16>> {
    let icon = catch_unwind(AssertUnwindSafe(|| {
        if is_package(path) { package(path)?.smdh.map(|smdh| smdh.icon(true)) } else { game_info::read(path, dirs).ok().map(|game| game.icon) }
    }));
    icon.ok().flatten().filter(|icon| !icon.is_empty())
}

// ---- installing ----

/// In thousandths of the file being installed.
static DONE: AtomicU64 = AtomicU64::new(0);
static STOP: AtomicBool = AtomicBool::new(false);

/// Why it was not installed, for the player; "" when it was, "stopped" when the player stopped it.
fn install(dirs: &UserDirs, path: &Path, compress: bool) -> &'static str {
    DONE.store(0, Relaxed);
    STOP.store(false, Relaxed);
    let status = catch_unwind(AssertUnwindSafe(|| {
        am_install::install_cia_with(dirs, path, compress, &mut |done, total| {
            DONE.store(done.saturating_mul(1000) / total.max(1), Relaxed);
            !STOP.load(Relaxed)
        })
    }));
    match status.unwrap_or(InstallStatus::Invalid) {
        InstallStatus::Success => "",
        InstallStatus::Aborted if STOP.load(Relaxed) => "stopped",
        InstallStatus::Aborted => "It could not be written. Is there enough free space?",
        InstallStatus::Encrypted => "The file is encrypted.",
        InstallStatus::NotFound | InstallStatus::FailedToOpen => "The file is not there or can't be read.",
        InstallStatus::Invalid | InstallStatus::CannotCheckBundle => "The file is damaged.",
    }
}

// ---- what comes with the app, or is downloaded for all games ----

/// The pack of screen effects. All games share it, ROM hacks with a user folder of their own too.
pub(crate) fn effects(files: &Path) -> PathBuf {
    files.join("effects").join("slang")
}

/// The mods that come with the app for a title, and which can't be on together. Not those for a wide top screen, which come
/// and go with that setting.
fn included_mods(files: &Path, title_id: u64) -> Value {
    let mods = bundled_mods::list(&bundled_mods::install(files), title_id);
    let mods: Vec<_> = mods.iter().filter(|one| !one.wide).collect();
    let clash = |a: &BundledMod, b: &BundledMod| !bundled_mods::conflicts(&[a.clone(), b.clone()]).is_empty();
    let row = |one: &BundledMod| {
        let clashes: Vec<_> = mods.iter().filter(|other| clash(one, other)).map(|other| &other.id).collect();
        json!({
            "id": one.id, "name": one.name, "about": one.description, "credit": one.credit, "version": one.version,
            "rate": !one.addon, "refresh": one.refresh_multiplier, "clashes": clashes,
        })
    };
    mods.iter().map(|one| row(one)).collect::<Vec<_>>().into()
}

// ---- JNI ----

/// See [`included_mods`]. `files` is the app's folder of files.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_home_LibraryBridge_nativeIncludedMods(
    mut env: JNIEnv,
    _cls: JClass,
    files: JString,
    title_id: jlong,
) -> jstring {
    let files = PathBuf::from(jstr(&mut env, &files));
    ret_jstr(&env, &included_mods(&files, title_id as u64).to_string())
}

/// The screen effects of the downloaded pack, as a JSON list of paths in it. Null when this build of the app has none.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_home_LibraryBridge_nativeEffects(mut env: JNIEnv, _cls: JClass, files: JString) -> jstring {
    let folder = effects(Path::new(&jstr(&mut env, &files)));
    if !calls::runs_shader_presets() {
        return std::ptr::null_mut();
    }
    let found = if shader_pack::is_downloaded(&folder) { shader_pack::presets(&folder) } else { Vec::new() };
    ret_jstr(&env, &Value::from(found).to_string())
}

/// Downloads the pack; as `nativeInstall` in its answer, its progress and how it is stopped.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_home_LibraryBridge_nativeDownloadEffects(
    mut env: JNIEnv,
    _cls: JClass,
    files: JString,
    cache: JString,
) -> jstring {
    android_log::init();
    let (folder, cache) = (effects(Path::new(&jstr(&mut env, &files))), PathBuf::from(jstr(&mut env, &cache)));
    DONE.store(0, Relaxed);
    STOP.store(false, Relaxed);
    let progress = &mut |done: u64, total: u64| {
        DONE.store(done.saturating_mul(1000) / total.max(1), Relaxed);
        !STOP.load(Relaxed)
    };
    let said = match calls::download_shader_pack(shader_pack::URL, &folder, &cache, progress) {
        Ok(_) => String::new(),
        Err(_) if STOP.load(Relaxed) => "stopped".to_owned(),
        Err(error) => error.to_string(),
    };
    ret_jstr(&env, &said)
}

fn dirs(env: &mut JNIEnv, user: &JString) -> UserDirs {
    UserDirs::new(PathBuf::from(jstr(env, user)))
}

/// `paths`: a JSON list. Reads files, so not for the main thread. See [`scan`].
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_home_LibraryBridge_nativeScan(
    mut env: JNIEnv,
    _cls: JClass,
    user: JString,
    cache: JString,
    paths: JString,
) -> jstring {
    android_log::init();
    let (dirs, cache) = (dirs(&mut env, &user), PathBuf::from(jstr(&mut env, &cache)));
    let paths = serde_json::from_str(&jstr(&mut env, &paths)).unwrap_or_default();
    ret_jstr(&env, &Value::from(scan(&dirs, &cache, paths)).to_string())
}

/// One file's row of [`scan`]; null when it can't be read.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_home_LibraryBridge_nativeRead(
    mut env: JNIEnv,
    _cls: JClass,
    user: JString,
    path: JString,
) -> jstring {
    android_log::init();
    let (dirs, path) = (dirs(&mut env, &user), PathBuf::from(jstr(&mut env, &path)));
    match look(&dirs, &path, || game_info::read(&path, &dirs)) {
        Some(row) => ret_jstr(&env, &row.to_string()),
        None => std::ptr::null_mut(),
    }
}

/// The file of an installed title's program, "" when it is not installed.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_home_LibraryBridge_nativeProgram(
    mut env: JNIEnv,
    _cls: JClass,
    user: JString,
    title_id: jlong,
) -> jstring {
    let (dirs, title_id) = (dirs(&mut env, &user), title_id as u64);
    let path = program(&dirs, title_paths::media_type(title_id), title_id);
    ret_jstr(&env, if files::exists(&path) { path.to_str().unwrap_or_default() } else { "" })
}

/// See [`known`].
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_home_LibraryBridge_nativeKnown(
    mut env: JNIEnv,
    _cls: JClass,
    user: JString,
    cache: JString,
) -> jstring {
    android_log::init();
    let (dirs, cache) = (dirs(&mut env, &user), PathBuf::from(jstr(&mut env, &cache)));
    ret_jstr(&env, &Value::from(known(&dirs, &cache)).to_string())
}

/// 48x48 pixels in RGB565, null for a file without a picture.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_home_LibraryBridge_nativeIcon(
    mut env: JNIEnv,
    _cls: JClass,
    user: JString,
    path: JString,
) -> jshortArray {
    let (dirs, path) = (dirs(&mut env, &user), PathBuf::from(jstr(&mut env, &path)));
    let picture = icon(&dirs, &path).and_then(|icon| {
        let pixels: Vec<i16> = icon.into_iter().map(|pixel| pixel as i16).collect();
        let array = env.new_short_array(pixels.len() as i32).ok()?;
        env.set_short_array_region(&array, 0, &pixels).ok()?;
        Some(array.into_raw())
    });
    picture.unwrap_or(std::ptr::null_mut())
}

/// Installs a .cia for the emulation, one at a time. See [`install`].
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_home_LibraryBridge_nativeInstall(
    mut env: JNIEnv,
    _cls: JClass,
    user: JString,
    path: JString,
    compress: jboolean,
) -> jstring {
    android_log::init();
    let (dirs, path) = (dirs(&mut env, &user), PathBuf::from(jstr(&mut env, &path)));
    ret_jstr(&env, install(&dirs, &path, compress != 0))
}

/// How much of the running installation is done, in thousandths. `stop` ends it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_home_LibraryBridge_nativeInstallProgress(
    _env: JNIEnv,
    _cls: JClass,
    stop: jboolean,
) -> jint {
    if stop != 0 {
        STOP.store(true, Relaxed);
    }
    DONE.load(Relaxed) as jint
}

/// Takes an installed title away; its saves stay. False when that failed, and not when it was not there.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_home_LibraryBridge_nativeUninstall(
    mut env: JNIEnv,
    _cls: JClass,
    user: JString,
    title_id: jlong,
) -> jboolean {
    let (dirs, title_id) = (dirs(&mut env, &user), title_id as u64);
    let media = title_paths::media_type(title_id);
    let there = files::exists(&title_paths::content_folder(&dirs, media, title_id));
    (!there || am_install::uninstall(&dirs, media, title_id).is_ok()).into()
}

/// The bytes of the shaders kept for a title, after they were deleted if `delete` says so.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_home_LibraryBridge_nativeShaderCache(
    mut env: JNIEnv,
    _cls: JClass,
    user: JString,
    title_id: jlong,
    delete: jboolean,
) -> jlong {
    let (dirs, title_id) = (dirs(&mut env, &user), title_id as u64);
    if delete != 0 {
        calls::delete_shader_cache(&dirs, title_id);
    }
    calls::shader_cache(&dirs, title_id).iter().filter_map(|file| Some(file.metadata().ok()?.len())).sum::<u64>() as jlong
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_fs::title::{signature_type, Content, TitleMetadata};
    use sha2::{Digest, Sha256};
    use std::fs;
    use zakuro_fs::testing::ncch;

    const GAME: u64 = 0x0004_0000_0012_3400;

    /// A game's program; an `encrypted` one says so in its header.
    fn program_file(title_id: u64, encrypted: bool) -> Vec<u8> {
        let mut out = ncch(title_id, Some(&[7; 32]), &[]);
        out[0x18D] = 3; // a program with a RomFS
        out[0x18F] = if encrypted { 0 } else { 4 };
        // the size of the whole and of the exheader, and the title again in it: a console's file has them
        let units = (out.len().div_ceil(0x200) as u32).to_le_bytes();
        out[0x104..0x108].copy_from_slice(&units);
        out[0x180..0x184].copy_from_slice(&0x400u32.to_le_bytes());
        out[0x3C8..0x3D0].copy_from_slice(&title_id.to_le_bytes());
        out[0x400..0x408].copy_from_slice(&title_id.to_le_bytes());
        out.resize(out.len().next_multiple_of(0x200), 0);
        out
    }

    /// With one content, and nothing in it encrypted or signed.
    fn cia(title_id: u64, content: &[u8]) -> Vec<u8> {
        let mut signature = signature_type::RSA_2048_SHA256.to_be_bytes().to_vec();
        signature.resize(0x140, 0);
        let mut ticket = [signature.clone(), vec![0; 0x164 + 0x28]].concat();
        ticket[0x1DC..0x1E4].copy_from_slice(&title_id.to_be_bytes());
        ticket[0x2A8..0x2AC].copy_from_slice(&0x28u32.to_be_bytes());
        let mut tmd = TitleMetadata::parse(&[signature, vec![0; 0x9C4]].concat()).unwrap();
        (tmd.title_id, tmd.title_version, tmd.title_type) = (title_id, 1, 0x40);
        tmd.contents = vec![Content { id: 0, index: 0, kind: 0, size: content.len() as u64, hash: Sha256::digest(content).into() }];
        let tmd = tmd.to_bytes();
        let mut header = vec![0; 0x2020];
        for (at, size) in [(0, 0x2020), (0xC, ticket.len()), (0x10, tmd.len()), (0x18, content.len())] {
            header[at..at + 4].copy_from_slice(&(size as u32).to_le_bytes());
        }
        header[0x20] = 0x80; // it has the first content
        let mut out = Vec::new();
        for section in [&header, &ticket, &tmd, content] {
            out.resize(out.len().next_multiple_of(0x40), 0);
            out.extend_from_slice(section);
        }
        out
    }

    #[test]
    fn included_mods_say_what_they_do_and_what_they_clash_with() {
        let files = std::env::temp_dir().join(format!("ctr-included-mods-{}", std::process::id()));
        let folders = bundled_mods::install(&files);
        let titles = fs::read_dir(folders).unwrap().flatten().filter_map(|entry| u64::from_str_radix(entry.file_name().to_str()?, 16).ok());
        let (mut rates, mut wide) = (0, 0);
        for title in titles {
            let all = bundled_mods::list(&files.join("bundled_mods"), title);
            let shown = included_mods(&files, title);
            let shown = shown.as_array().unwrap();
            wide += all.len() - shown.len();
            for one in shown {
                assert!(!one["name"].as_str().unwrap().is_empty() && !one["about"].as_str().unwrap().is_empty(), "{one}");
                // one frame rate at a time
                let others = shown.iter().filter(|other| one["rate"] == true && other["rate"] == true && other["id"] != one["id"]);
                for other in others {
                    rates += 1;
                    assert!(one["clashes"].as_array().unwrap().contains(&other["id"]), "{one}");
                }
            }
        }
        assert!(rates > 0 && wide > 0);
        assert_eq!(included_mods(&files, 1), json!([]));
        fs::remove_dir_all(files).unwrap();
    }

    #[test]
    fn every_format_is_found_and_a_cia_once_it_is_installed() {
        let folder = std::env::temp_dir().join(format!("ctr-library-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let (dirs, cache) = (UserDirs::new(folder.join("user")), folder.join("games.bin"));
        let put = |name: &str, data: &[u8]| {
            let path = folder.join(name);
            fs::write(&path, data).unwrap();
            path
        };
        let plain = program_file(GAME, false);
        let files = vec![
            put("a.cxi", &plain),
            put("b.cxi", &program_file(GAME + 0x100, true)),
            put("c.cia", &cia(GAME + 0x200, &program_file(GAME + 0x200, false))),
            put("d.cia", &cia(GAME + 0x300, &program_file(GAME + 0x300, true))),
            put("update.cia", &cia(GAME | 0xE_0000_0000, &plain)),
            put("damaged.cci", b"no"),
            put("damaged.cia", b"no"),
        ];
        let says = |rows: &[Value]| -> Vec<String> {
            let of = |row: &Value| {
                let name = Path::new(row["path"].as_str().unwrap()).file_name().unwrap().to_string_lossy().into_owned();
                let marks = ["encrypted", "package", "installed"].iter().filter(|mark| row[**mark] == true).copied().collect::<Vec<_>>();
                if row["game"] == false { format!("{name} no game") } else { format!("{name} {} {}", row["title_id"].as_str().unwrap(), marks.join(" ")) }
            };
            rows.iter().map(of).collect()
        };
        let found = [
            "a.cxi 0004000000123400 ",
            "b.cxi 0004000000123500 encrypted",
            "c.cia 0004000000123600 package",
            "d.cia 0004000000123700 encrypted package",
            "update.cia no game",
        ];
        assert_eq!(says(&scan(&dirs, &cache, files.clone())), found);

        assert_eq!(install(&dirs, &files[2], false), "");
        assert_eq!(install(&dirs, &files[3], false), "The file is encrypted.");
        assert_eq!(install(&dirs, &files[6], false), "The file is damaged.");
        let now = says(&scan(&dirs, &cache, files.clone()));
        assert_eq!(now[..5], found);
        assert_eq!(now[5..], ["00000000.app 0004000000123600 installed"], "what could not be installed must not show");

        // the next start shows them before a look at the folders, but not what went away since
        fs::remove_file(&files[1]).unwrap();
        assert_eq!(says(&known(&dirs, &cache)), [found[0], "00000000.app 0004000000123600 installed"]);
        let _ = fs::remove_dir_all(&folder);
    }
}
