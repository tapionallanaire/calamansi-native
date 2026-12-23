// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::bundled_mods;
use cal3ds_common::files::{StorageProvider, set_storage_provider};
use cal3ds_fs::ncch::ModSources;
use std::fs;
use std::sync::Arc;

const TITLE: u64 = 0x0004_0000_0012_5500;
const UPDATE: u64 = 0x0004_000E_0012_5500;
const TITLE_NAME: &str = "0004000000125500";

/// A folder that goes away again: `user` for the emulator, the rest for what is imported.
struct Temp(PathBuf);
impl Temp {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("cal3ds-core-external-{}-{name}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn dirs(&self) -> UserDirs {
        UserDirs::new(self.0.join("user"))
    }
    fn write(&self, path: &str, data: &[u8]) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
    /// A managed mod, put there by hand.
    fn managed(&self, id: &str, files: &[(&str, &[u8])]) -> ExternalMod {
        for (name, data) in files {
            self.write(&format!("user/load/mods/{TITLE_NAME}/external/{id}/{name}"), data);
        }
        list(&self.dirs(), TITLE).into_iter().find(|m| m.id == id).unwrap()
    }
    fn import(&self, from: &str) -> io::Result<ExternalMod> {
        import(&self.dirs(), TITLE, &self.0.join(from))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Records of zeros at these places.
fn ips(ranges: &[(u32, u16)]) -> Vec<u8> {
    let mut patch = b"PATCH".to_vec();
    for &(at, len) in ranges {
        patch.extend(&at.to_be_bytes()[1..]);
        patch.extend(len.to_be_bytes());
        patch.extend(vec![0; usize::from(len)]);
    }
    patch.extend(b"EOF");
    patch
}
fn reasons(conflicts: &[Conflict]) -> Vec<&Reason> {
    conflicts.iter().map(|conflict| &conflict.reason).collect()
}

#[test]
fn every_layout_is_imported() {
    let temp = Temp::new("layouts");
    let patch = ips(&[(0, 4)]);
    for (picked, inside) in [
        ("plain", "plain"),
        ("by title", "by title/0004000000125500"),
        ("card", "card/luma/titles/0004000000125500"),
        ("wrapped", "wrapped/anything"),
    ] {
        temp.write(&format!("{inside}/code.ips"), &patch);
        temp.write(&format!("{inside}/romfs/Deep/er/a.bin"), b"data");
        fs::create_dir_all(temp.0.join(inside).join("romfs/empty")).unwrap();
        let got = temp.import(picked).unwrap();
        assert_eq!((&*got.id, &*got.name), (picked, picked));
        let to = temp.0.join(format!("user/load/mods/{TITLE_NAME}/external/{picked}"));
        assert_eq!(fs::read(to.join("code.ips")).unwrap(), patch);
        assert_eq!(fs::read(to.join("romfs/Deep/er/a.bin")).unwrap(), b"data");
        assert!(to.join("romfs/empty").is_dir());
        assert_eq!(fs::read(to.join(NAME_FILE)).unwrap(), picked.as_bytes());
        assert!(temp.0.join(inside).join("code.ips").exists());
        assert_eq!(got.summary(), "Code patch (IPS) \u{b7} RomFS (1 files)");
    }
    // The folder of a title wins over the one of Luma beside it.
    temp.write(&format!("both/{TITLE_NAME}/code.bps"), b"");
    temp.write(&format!("both/luma/titles/{TITLE_NAME}/code.ips"), &patch);
    assert_eq!(temp.import("both").unwrap().code.unwrap().0, CodeKind::Bps);
    // An update has the mods of its title.
    assert_eq!(list(&temp.dirs(), UPDATE).len(), 5);
}

#[test]
fn what_is_no_mod_is_refused_and_leaves_nothing() {
    let temp = Temp::new("refused");
    temp.write("no mod/readme.txt", b"");
    temp.write("two/a/code.ips", b"");
    temp.write("two/b/code.ips", b"");
    temp.write("with file/a/code.ips", b"");
    temp.write("with file/readme.txt", b"");
    temp.write("other title/0004000000999900/x/code.ips", b"");
    temp.write("deep/a/b/code.ips", b"");
    fs::create_dir_all(temp.0.join("empty/romfs")).unwrap();
    // A folder is no file and a file no folder.
    fs::create_dir_all(temp.0.join("swapped/code.ips")).unwrap();
    temp.write("swapped/romfs", b"");
    for picked in ["no mod", "two", "with file", "other title", "deep", "empty", "swapped"] {
        assert_eq!(temp.import(picked).unwrap_err().kind(), io::ErrorKind::NotFound, "{picked}");
    }
    for picked in ["nothing", "no mod/readme.txt"] {
        assert_eq!(temp.import(picked).unwrap_err().kind(), io::ErrorKind::NotADirectory, "{picked}");
    }
    assert!(!temp.0.join("user").exists());
}

/// Not on Windows, where only an administrator may make one.
#[cfg(unix)]
#[test]
fn links_are_refused() {
    let temp = Temp::new("links");
    temp.write("secret/save.bin", b"");
    for (picked, target) in [("out", "../../secret"), ("loop", "..")] {
        temp.write(&format!("{picked}/code.ips"), b"");
        fs::create_dir_all(temp.0.join(picked).join("romfs")).unwrap();
        std::os::unix::fs::symlink(target, temp.0.join(picked).join("romfs/a")).unwrap();
        assert_eq!(temp.import(picked).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
    // The folder of the mod itself, inside of the picked one.
    temp.write("elsewhere/code.ips", b"");
    fs::create_dir_all(temp.0.join("wrapped")).unwrap();
    std::os::unix::fs::symlink("../elsewhere", temp.0.join("wrapped/mod")).unwrap();
    assert_eq!(temp.import("wrapped").unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert!(!temp.0.join("user").exists());
}

#[test]
fn the_loose_mods_of_the_title_can_be_imported() {
    let temp = Temp::new("loose");
    let loose = format!("user/load/mods/{TITLE_NAME}");
    assert!(!has_loose_mods(&temp.dirs(), TITLE));
    temp.managed("old", &[("code.ips", b"")]);
    temp.write(&format!("{loose}/readme.txt"), b"");
    assert!(!has_loose_mods(&temp.dirs(), TITLE));
    temp.write(&format!("{loose}/CODE.IPS"), b"");
    assert!(has_loose_mods(&temp.dirs(), TITLE) && has_loose_mods(&temp.dirs(), UPDATE));
    let got = temp.import(&loose).unwrap();
    // The folder has the name of the title, so the one around it has to do.
    assert_eq!(got.name, "mods");
    let managed = temp.0.join(loose).join(MANAGED);
    assert!(managed.join("mods/CODE.IPS").exists() && !managed.join("mods").join(MANAGED).exists());
}

#[test]
fn names() {
    let name = |path: &str| display_name(Path::new(path), TITLE_NAME);
    assert_eq!(name("/a/v110/citra"), "v110 (citra)");
    assert_eq!(name("/a/v110/0004000000125500"), "v110");
    assert_eq!(name("/a/v110/ My Mod "), "My Mod");
    assert_eq!(name("/storage/emulated/0/citra"), "citra");
    assert_eq!(name("/storage/emulated/0/Download/MODS"), "MODS");
    let tree = "content://com.android.externalstorage.documents/tree/";
    assert_eq!(name(&format!("{tree}primary%3Amm3d%2Fv110%2Fcitra")), "v110 (citra)");
    assert_eq!(name(&format!("{tree}primary%3ADownload%2F{TITLE_NAME}")), TITLE_NAME);
    assert_eq!(name(&format!("{tree}primary%3AZelda%20%C3%A9%2B%zz")), "Zelda \u{e9}+%zz");
    assert_eq!(name(&format!("{tree}primary%3A")), "External Mod");
}

#[test]
fn ids_fit_the_setting_and_the_loader() {
    let temp = Temp::new("ids");
    let patch = ips(&[(0, 1)]);
    let mut ids = Vec::new();
    for (name, id) in [
        ("60+120 fps", "60_120 fps"),
        ("60_120 fps", "60_120 fps_2"),
        ("60+120_fps", "60_120_fps"),
        ("v1..2", "v1__2"),
        ("\u{30bc}\u{30eb}\u{30c0}", "___"),
        ("...a", "__.a"),
    ] {
        temp.write(&format!("{name}/code.ips"), &patch);
        let got = temp.import(name).unwrap();
        assert_eq!((&*got.name, &*got.id), (name, id));
        ids.push(got.id);
    }
    let nowhere = temp.0.join("nowhere");
    assert_eq!(unused_id(&nowhere, &"a".repeat(100)), "a".repeat(64));
    assert_eq!(unused_id(&nowhere, &format!("{} b", "a".repeat(63))), "a".repeat(63));
    assert_eq!([" ", ".", ""].map(|name| unused_id(&nowhere, name)), ["mod"; 3]);

    // The loader finds each of them, in the order of the setting.
    ids.reverse();
    let setting = join_ids(&ids);
    assert_eq!(enabled_ids(&setting), ids);
    let sources = ModSources::for_title(&temp.dirs(), UPDATE, &setting);
    assert_eq!(sources.code.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(), ids);
    let layers: Vec<_> = sources.romfs[1..].iter().map(|layer| layer.files.clone()).collect();
    let managed = managed_folder(&temp.dirs(), TITLE);
    assert_eq!(layers, ids.iter().map(|id| managed.join(id).join("romfs")).collect::<Vec<_>>());

    assert_eq!(enabled_ids("+b++a+b"), ["b", "a"]);
    assert_eq!(join_ids(&["b", "a+c", "../x", "a", "b"].map(String::from)), "b+a");
    assert_eq!(join_ids(&[]), "");
}

/// Only the check, never [`remove`]: with a mistake in it that would delete what these name.
#[test]
fn a_path_is_no_file_name() {
    for path in ["", ".", "..", "...", " ", ".. ", ". .", "/", "\\", "/a", "a/", "a/b", "a\\b", "../a", "..\\a", "a/.."]
    {
        assert!(!is_file_name(path), "{path}");
    }
    #[cfg(windows)]
    assert!(!is_file_name("C:") && !is_file_name("C:a"));
    for name in ["a", ".a", "a..b", "a b+c"] {
        assert!(is_file_name(name), "{name}");
    }
}

#[test]
fn mods_are_listed_by_name_and_removed() {
    let temp = Temp::new("list");
    temp.managed("1", &[(NAME_FILE, b" Zelda \n")]);
    temp.managed("2", &[(NAME_FILE, b"alpha")]);
    temp.managed("Beta", &[(NAME_FILE, b"  ")]);
    temp.write(&format!("user/load/mods/{TITLE_NAME}/external/file"), b"");
    let names = || list(&temp.dirs(), TITLE).into_iter().map(|m| m.name).collect::<Vec<_>>();
    assert_eq!(names(), ["alpha", "Beta", "Zelda"]);

    // Inside of the test's own folder.
    temp.write(&format!("user/load/mods/{TITLE_NAME}/keep/code.ips"), b"");
    assert_eq!(remove(&temp.dirs(), TITLE, "../keep").unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert!(temp.0.join(format!("user/load/mods/{TITLE_NAME}/keep/code.ips")).exists());
    assert_eq!(remove(&temp.dirs(), TITLE, "3").unwrap_err().kind(), io::ErrorKind::NotFound);
    remove(&temp.dirs(), TITLE, "1").unwrap();
    assert_eq!(names(), ["alpha", "Beta"]);
}

#[test]
fn content() {
    let temp = Temp::new("content");
    let kind = |m: &ExternalMod| m.code.as_ref().map(|(kind, _)| *kind);
    let m = temp.managed("a", &[("code.bps", b""), ("ExeFS/code.bps", b""), ("code.ips", b"")]);
    // What the loader takes: `exefs` first.
    assert_eq!(kind(&m), Some(CodeKind::Bps));
    let m = temp.managed("a", &[("ExeFS/code.ips", b"")]);
    assert_eq!(kind(&m), Some(CodeKind::Ips));
    let m = temp.managed("a", &[("code.bin", b""), ("exheader.bin", &[0; 0x7FF]), ("romfs.bin", b"")]);
    assert_eq!((kind(&m), m.exheader_hash), (Some(CodeKind::Binary), None));
    assert_eq!(m.summary(), "Code binary \u{b7} ExHeader \u{b7} RomFS image");

    let files: [(&str, &[u8]); 4] =
        [("romfs/A/B.bin", b""), ("romfs_ext/a/b.BIN.ips", b""), ("romfs_ext/c.stub", b""), ("x.3GX", b"")];
    let m = temp.managed("b", &files);
    assert_eq!(m.romfs_files, ["a/b.bin", "c"].map(String::from).into());
    assert_eq!(m.content, ModContent { romfs: true, romfs_ext: true, plugin: true, ..ModContent::default() });
    assert_eq!(m.summary(), "RomFS (2 files)");
    assert_eq!(temp.managed("c", &[("icon.bin", b"")]).summary(), "Mod files");

    // The size of .bss does not count, nor what comes after the header.
    let mut header = vec![7; 0x900];
    header[0x3C..0x40].fill(0);
    let hash: Hash = Sha256::digest(&header[..0x800]).into();
    header[0x3C..0x40].fill(9);
    assert_eq!(temp.managed("d", &[("exheader.bin", &header)]).exheader_hash, Some(hash));
}

#[test]
fn conflicts_between_external_mods() {
    let temp = Temp::new("conflicts");
    let add = |id: &str, files: &[(&str, &[u8])]| temp.managed(id, files);
    let code = |id: &str, ranges: &[(u32, u16)]| add(id, &[("code.ips", &ips(ranges))]);
    let of = |a: &ExternalMod, b: &ExternalMod| {
        assert_eq!(between(a, b).len(), between(b, a).len());
        between(a, b)
    };
    let a = code("a", &[(0, 4), (0x100, 4)]);
    assert_eq!(of(&a, &code("after", &[(4, 0xFC), (0x104, 1)])), []);
    assert_eq!(of(&a, &code("last byte", &[(0x103, 1)])), [Reason::CodeOverlap]);
    assert_eq!(of(&a, &code("around", &[(0xF0, 0x100)])), [Reason::CodeOverlap]);
    // A run of 4 bytes, and one of none, which writes nothing.
    let run = |len| [b"PATCH\0\x01\x02\0\0\0".as_slice(), &[len, 0xFF], b"EOF"].concat();
    assert_eq!(of(&a, &add("run", &[("code.ips", &run(4))])), [Reason::CodeOverlap]);
    assert_eq!(of(&a, &add("no run", &[("code.ips", &run(0))])), []);
    assert_eq!(of(&a, &add("damaged", &[("code.ips", b"PATCH\0\0\0\0\x09")])), []);
    let bps = add("bps", &[("code.bps", b"")]);
    let binary = add("binary", &[("code.bin", b"")]);
    for (x, y) in [(&a, &bps), (&a, &binary), (&bps, &binary)] {
        assert_eq!(of(x, y), [Reason::CodeBinary]);
    }

    let image = add("image", &[("romfs.bin", b""), ("exheader.bin", b"")]);
    let image2 = add("image 2", &[("romfs.bin", b""), ("romfs/a", b""), ("exheader.bin", b"")]);
    let layer = add("layer", &[("romfs/A", b""), ("romfs/b", b""), ("romfs/c", b"")]);
    let layer2 = add("layer 2", &[("romfs_ext/a.ips", b""), ("romfs_ext/B.stub", b""), ("romfs/d", b"")]);
    assert_eq!(of(&image, &image2), [Reason::ExHeaders, Reason::RomFsImages]);
    assert_eq!(of(&image, &layer), [Reason::RomFsImageOverLayer]);
    assert_eq!(of(&layer, &layer2), [Reason::RomFsFiles { count: 2, example: "a".into() }]);
    assert_eq!(of(&layer, &a), []);
    let text = of(&layer, &layer2)[0].to_string();
    assert_eq!(text, "Both mods modify 2 of the same RomFS file(s) (e.g. a).");

    let found = conflicts_of(&a, &[a.clone(), layer.clone(), bps.clone()], &[]);
    assert_eq!(found, [Conflict { other: "bps".into(), reason: Reason::CodeBinary }]);
    let ids = ["layer", "a", "gone", "bps", "layer 2"].map(String::from);
    let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
    assert_eq!(conflicts(&temp.dirs(), TITLE, &ids), [pair("layer", "layer 2"), pair("a", "bps")]);
}

#[test]
fn conflicts_with_built_in_mods() {
    let temp = Temp::new("built-in");
    // An extended header of zeros is what the variant is for.
    let known: String = Sha256::digest([0; 0x800]).iter().map(|byte| format!("{byte:02x}")).collect();
    let other = "11".repeat(32);
    let add = |id: &str, ini: &str| {
        temp.write(&format!("root/{TITLE_NAME}/{id}/mod.ini"), ini.as_bytes());
        temp.write(&format!("root/{TITLE_NAME}/{id}/code.ips"), &ips(&[(0x10, 4)]));
        temp.write(&format!("root/{TITLE_NAME}/{id}/other.ips"), &ips(&[(0x20, 4)]));
    };
    add("fps60", &format!("name = 60 FPS\nexheader = {other}\nvariant = {known} other.ips\n"));
    add("freecam", &format!("addon = 1\nexheader = {other}\nvariant = {known} -\n"));
    add("nopatch", &format!("addon = 1\nvariant = {other} -\n"));
    let built_in = bundled_mods::list(&temp.0.join("root"), TITLE);
    let get = |id: &str| built_in.iter().find(|m| m.id == id).unwrap().clone();
    let (fps60, freecam, nopatch) = (get("fps60"), get("freecam"), get("nopatch"));
    let overlap = Some(Reason::CodeOverlap);

    let code = temp.managed("code", &[("code.ips", &ips(&[(0x13, 1)]))]);
    let variant = temp.managed("variant", &[("code.ips", &ips(&[(0x20, 1)]))]);
    let bps = temp.managed("bps", &[("code.bps", b"")]);
    let breaks = Some(Reason::BuiltInCodeBinary("60 FPS".into()));
    assert_eq!([&code, &variant, &bps].map(|m| with_built_in(&fps60, m)), [overlap.clone(), None, breaks]);
    assert_eq!([&code, &variant, &bps].map(|m| with_built_in(&nopatch, m)), [None, None, None]);

    // With an extended header the patch for that one counts, and a BPS patch is what the variant was made for.
    let header = |id: &str, header: &[u8], patch: (&str, &[u8])| temp.managed(id, &[("exheader.bin", header), patch]);
    let code = header("code h", &[0; 0x800], ("code.ips", &ips(&[(0x13, 1)])));
    let variant = header("variant h", &[0; 0x800], ("code.ips", &ips(&[(0x20, 1)])));
    let bps = header("bps h", &[0; 0x800], ("code.bps", b""));
    assert_eq!([&code, &variant, &bps].map(|m| with_built_in(&fps60, m)), [None, overlap, None]);
    assert_eq!([&code, &variant, &bps].map(|m| with_built_in(&freecam, m)), [None, None, None]);
    let skipped = Some(Reason::BuiltInExHeader("60 FPS".into()));
    for unknown in [&[1; 0x800][..], b"short"] {
        assert_eq!(with_built_in(&fps60, &header("unknown", unknown, ("code.bps", b""))), skipped);
    }

    // Seen from the built-in mod the other one gives its name.
    let found = conflicts_of_built_in(&fps60, &[fps60.clone(), freecam.clone()], &[variant.clone(), bps.clone()]);
    assert_eq!(found.iter().map(|c| &*c.other).collect::<Vec<_>>(), ["variant h", "freecam"]);
    assert_eq!(reasons(&found), [&Reason::CodeOverlap; 2]);
    let found = conflicts_of(&variant, &[bps], &[fps60, freecam]);
    assert_eq!(found.iter().map(|c| &*c.other).collect::<Vec<_>>(), ["bps h", "bps h", "60 FPS"]);
    assert_eq!(reasons(&found), [&Reason::ExHeaders, &Reason::CodeBinary, &Reason::CodeOverlap]);
}

/// Android's document tree, on a folder of the PC. No other test of this crate installs a provider.
struct Tree(PathBuf);
const TREE: &str = "content://external-mods-test/tree/primary%3Azelda%2Fcitra";
impl Tree {
    fn host(&self, path: &str) -> PathBuf {
        // Below `same` each folder is that one again, as with an app that looks at the start of the path only.
        let path = path.find("same").map_or(path, |at| &path[..at + 4]);
        self.0.join(path.strip_prefix(TREE).unwrap().trim_start_matches(['/', '\\']))
    }
}
impl StorageProvider for Tree {
    fn open(&self, path: &str, write: bool) -> io::Result<fs::File> {
        assert!(!write);
        fs::File::open(self.host(path))
    }
    fn list(&self, path: &str) -> io::Result<Vec<String>> {
        let mut names: Vec<_> =
            fs::read_dir(self.host(path))?.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        for (mark, name) in [("evil", "../../evil"), ("lost", "not there")] {
            if self.host(path).join(mark).exists() {
                names.push(name.into());
            }
        }
        Ok(names)
    }
    fn handles(&self, path: &str) -> bool {
        path.starts_with(TREE)
    }
    fn is_dir(&self, path: &str) -> bool {
        self.host(path).is_dir()
    }
}
#[test]
fn a_folder_of_androids_picker_is_imported() {
    let temp = Temp::new("tree");
    temp.write("picked/romfs/a/b.bin", b"data");
    set_storage_provider(Arc::new(Tree(temp.0.join("picked"))));
    let got = import(&temp.dirs(), TITLE, Path::new(TREE)).unwrap();
    assert_eq!((&*got.name, &*got.id), ("zelda (citra)", "zelda _citra_"));
    assert_eq!(got.romfs_files, ["a/b.bin".to_owned()].into());

    temp.write("picked/romfs/evil", b"");
    let error = import(&temp.dirs(), TITLE, Path::new(TREE)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    fs::remove_file(temp.0.join("picked/romfs/evil")).unwrap();

    // Half way through the copy. Nothing of it stays.
    temp.write("picked/romfs/lost", b"");
    let error = import(&temp.dirs(), TITLE, Path::new(TREE)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    fs::remove_file(temp.0.join("picked/romfs/lost")).unwrap();

    temp.write("picked/romfs/same/same/x", b"");
    let error = import(&temp.dirs(), TITLE, Path::new(TREE)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(entries(&managed_folder(&temp.dirs(), TITLE)).len(), 1);
}
