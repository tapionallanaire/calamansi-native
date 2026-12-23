// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use cal3ds_api::{StateMode, StateReader, StateWriter};
use std::io::{Read, Seek, SeekFrom};

/// A folder of a test, gone at its end.
struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("cal3ds-files-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn names(&self) -> Vec<String> {
        let mut names = list(&self.0).unwrap();
        names.sort();
        names
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `fake://<path>` is a path of the host with the manners of Android's storage: no file is replaced, nothing gets another
/// name and another folder at once. Tests that run beside this one do not notice it.
struct Fake;
fn real(path: &str) -> &Path {
    Path::new(path.strip_prefix("fake://").unwrap())
}
fn fake(path: &Path) -> PathBuf {
    format!("fake://{}", path.to_str().unwrap().replace('\\', "/")).into()
}
fn unless_there(path: PathBuf) -> io::Result<PathBuf> {
    if path.exists() { Err(io::ErrorKind::AlreadyExists.into()) } else { Ok(path) }
}
impl StorageProvider for Fake {
    fn handles(&self, path: &str) -> bool {
        path.starts_with("fake://")
    }
    fn open(&self, _: &str, _: bool) -> io::Result<std::fs::File> {
        unreachable!()
    }
    fn open_mode(&self, path: &str, mode: &str) -> io::Result<std::fs::File> {
        let mut options = std::fs::OpenOptions::new();
        options.read(mode.contains('r')).append(mode.contains('a'));
        options.write(mode != "r" && !mode.contains('a')).truncate(mode.contains('t'));
        options.open(real(path))
    }
    fn list(&self, path: &str) -> io::Result<Vec<String>> {
        list(real(path))
    }
    fn exists(&self, path: &str) -> bool {
        real(path).exists()
    }
    fn is_dir(&self, path: &str) -> bool {
        real(path).is_dir()
    }
    fn size(&self, path: &str) -> io::Result<u64> {
        size(real(path))
    }
    fn create_file(&self, folder: &str, name: &str) -> io::Result<()> {
        std::fs::File::create_new(real(folder).join(name)).map(drop)
    }
    fn create_dir(&self, folder: &str, name: &str) -> io::Result<()> {
        std::fs::create_dir(real(folder).join(name))
    }
    fn delete(&self, path: &str) -> io::Result<()> {
        if real(path).is_dir() { std::fs::remove_dir_all(real(path)) } else { std::fs::remove_file(real(path)) }
    }
    fn rename(&self, path: &str, name: &str) -> io::Result<()> {
        if name == "refused" {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let to = real(path).with_file_name(name);
        // Android's storage finds a name in any case, and so does Windows.
        let same = real(path).file_name().is_some_and(|old| old.eq_ignore_ascii_case(name));
        std::fs::rename(real(path), if same { to } else { unless_there(to)? })
    }
    fn move_to(&self, name: &str, from: &str, to: &str) -> io::Result<()> {
        std::fs::rename(real(from).join(name), unless_there(real(to).join(name))?)
    }
}

// The two C++ tests.

#[test]
fn split_filename_83_sanity() {
    assert_eq!(split_filename_83("long_ass_file_name.cci"), (*b"LONG_A~1\0", *b"CCI\0"));
}
#[test]
fn errors_of_a_file_and_sync() {
    let folder = Folder::new("sync");
    let path = folder.join("sample.bin");
    let mut out = HostFile::open(&path, OpenMode::Write).unwrap();
    out.write_all(&[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
    out.sync().unwrap();
    drop(out);
    sync_directory(&folder.0).unwrap();

    let mut file = HostFile::open(&path, OpenMode::Read).unwrap();
    // A short read at the end is no error.
    assert_eq!(file.read(&mut [0; 16]).unwrap(), 8);
    assert_eq!(file.read(&mut [0; 16]).unwrap(), 0);
    assert!(file.write(&[0xAA]).is_err());
    assert_eq!(read(&path).unwrap(), [1, 2, 3, 4, 5, 6, 7, 8]);
}

#[test]
fn short_names() {
    for (name, short, extension) in [
        ("a.b.txt", b"AB      \0", b"TXT\0"),
        ("12345678", b"12345678\0", b"   \0"),
        ("12345678 .", b"12345678\0", b"   \0"),
        ("123456789.x", b"123456~1\0", b"X  \0"),
        (".cfg", b"        \0", b"CFG\0"),
        ("", b"        \0", b"   \0"),
        ("a=b;c.longer", b"ABC     \0", b"LON\0"),
    ] {
        assert_eq!(split_filename_83(name), (*short, *extension), "{name}");
    }
    assert_eq!(&split_filename_83("\u{e9}.t").0[..3], b"\xC3\xA9 ");
}

#[test]
fn paths_as_text() {
    assert_eq!(split_components("C:\\Users\\Yuzu/save.bin"), ["C:", "Users", "Yuzu", "save.bin"]);
    assert_eq!(split_components("/a//b/"), ["", "a", "", "b"]);
    assert!(split_components("").is_empty());
    for (path, parent, name, below) in [
        ("/a/b\\c", "/a/b", "c", "b\\c"),
        ("/a/", "/a", "", ""),
        ("//a/b", "//a", "b", "b"),
        ("/a", "", "a", "a"),
        ("a", "a", "a", "a"),
        ("//", "/", "", ""),
        ("", "", "", ""),
    ] {
        assert_eq!((parent_path(path), file_name(path), path_without_top(path)), (parent, name, below), "{path}");
    }
    assert_eq!((extension("a.b.cia"), extension("a"), extension("a.")), ("cia", "", ""));
    assert_eq!(
        (remove_trailing_slash("a//"), remove_trailing_slash("a\\"), remove_trailing_slash("")),
        ("a/", "a", "")
    );
}
#[test]
fn clean_paths() {
    if cfg!(target_os = "android") {
        assert_eq!(sanitize_path("content://a//b\\c/", '/'), "content://a//b\\c");
        return;
    }
    assert_eq!(sanitize_path("a\\b//c\\/d//", '/'), "a/b/c/d");
    assert_eq!(sanitize_path("a/b\\\\c/", '\\'), "a\\b\\c");
    assert_eq!(sanitize_path("///a", '/'), if cfg!(windows) { "//a" } else { "/a" });
    assert_eq!(sanitize_path("/", '/'), "");
}

#[test]
fn user_folders() {
    let folder = Folder::new("user");
    let mut dirs = UserDirs::new(folder.0.clone());
    assert_eq!(dirs.path(UserPath::Shader), folder.join("shaders"));
    assert!(folder.names().is_empty(), "path() creates nothing");
    for (which, name) in [
        (UserPath::Config, "config"),
        (UserPath::Cache, "cache"),
        (UserPath::Shader, "shaders"),
        (UserPath::Saves, "user"),
        (UserPath::Nand, "user/nand"),
        (UserPath::Sdmc, "user/sdmc"),
        (UserPath::SysData, "sysdata"),
        (UserPath::DumpDir, "dump"),
        (UserPath::Cheats, "cheats"),
        (UserPath::LoadDir, "load"),
        (UserPath::States, "states"),
        (UserPath::Log, "log"),
        (UserPath::Icons, "icons"),
        (UserPath::Dlls, "external_dlls"),
    ] {
        assert_eq!(dirs.get(which), folder.join(name));
        assert!(folder.join(name).is_dir());
    }
    assert_eq!(dirs.get(UserPath::User), folder.0);

    assert!(dirs.set(UserPath::Sdmc, folder.join("nowhere")).is_err());
    assert_eq!(dirs.path(UserPath::Sdmc), folder.join("user/sdmc"));
    assert!(dirs.set(UserPath::Sdmc, PathBuf::new()).is_err());
    dirs.set(UserPath::Sdmc, folder.join("dump")).unwrap();
    assert_eq!(dirs.get(UserPath::Sdmc), folder.join("dump"));
}

#[test]
fn the_folder_of_the_app_has_the_saves_of_native_play() {
    for data in ["/files/data", "/files/hacks/000400000011C400-X"].map(PathBuf::from) {
        let dirs = UserDirs::new(data.join("emulation"));
        for (which, path) in [
            (UserPath::Saves, "user"),
            (UserPath::Nand, "user/nand"),
            (UserPath::Sdmc, "user/sdmc"),
            (UserPath::LoadDir, "emulation/load"),
            (UserPath::States, "emulation/states"),
        ] {
            assert_eq!(dirs.path(which), data.join(path));
        }
    }
}

#[test]
fn default_folders() {
    let dirs = UserDirs::platform_default().unwrap();
    assert!(dirs.path(UserPath::User).is_absolute() && dirs.path(UserPath::Config).is_absolute());
}

#[test]
fn a_path_of_a_state_moves_with_the_folders() {
    let other = Folder::new("other-sd");
    let mut here = UserDirs::new("/home/a/azahar".into());
    here.set(UserPath::Sdmc, other.0.clone()).unwrap();
    let there = UserDirs::new("/storage/b".into());

    let nand = here.path(UserPath::Nand).join("data").join("x");
    let saved = here.portable_path(nand.to_str().unwrap(), "/roms/game.cci");
    assert_eq!(saved, "%CITRA_USER_DIR%user/nand/data/x");
    assert_eq!(there.local_path(&saved, "fd://7"), "/storage/b/user/nand/data/x");

    let saved = here.portable_path(other.join("save").to_str().unwrap(), "/roms/game.cci");
    assert_eq!(saved, "%CITRA_USER_SDMC%save");
    assert_eq!(there.local_path(&saved, "").replace('\\', "/"), "/storage/b/user/sdmc/save");

    assert_eq!(here.portable_path("/roms/game.cci", "/roms/game.cci"), "%CITRA_ROM_FILE%");
    assert_eq!(there.local_path("%CITRA_ROM_FILE%", "fd://7"), "fd://7");
    assert_eq!(here.portable_path("/elsewhere", ""), "/elsewhere");
}

#[test]
fn open_modes() {
    set_storage_provider(Arc::new(Fake));
    let folder = Folder::new("modes");
    for prefix in ["", "fake://"] {
        let path = folder.join("file");
        let named = |path: &Path| if prefix.is_empty() { path.to_owned() } else { fake(path) };
        for (mode, creates, keeps, reads, writes) in [
            (OpenMode::Read, false, true, true, false),
            (OpenMode::ReadWrite, false, true, true, true),
            (OpenMode::Write, true, false, false, true),
            (OpenMode::WriteRead, true, false, true, true),
            (OpenMode::Append, true, true, false, true),
            (OpenMode::AppendRead, true, true, true, true),
        ] {
            let _ = std::fs::remove_file(&path);
            assert_eq!(HostFile::open(&named(&path), mode).is_ok(), creates, "{mode:?}");
            assert_eq!(path.exists(), creates, "{mode:?}");

            std::fs::write(&path, b"old").unwrap();
            let mut file = HostFile::open(&named(&path), mode).unwrap();
            assert_eq!(file.len(), if keeps { 3 } else { 0 }, "{mode:?}");
            assert_eq!(file.stream_position().unwrap(), 0);
            let mut data = Vec::new();
            assert_eq!(file.read_to_end(&mut data).is_ok(), reads, "{mode:?}");
            assert_eq!(data, if keeps && reads { &b"old"[..] } else { b"" });

            file.rewind().unwrap();
            assert_eq!(file.write_all(b"NE").is_ok(), writes, "{mode:?}");
            let expected: &[u8] = match mode {
                OpenMode::Read => b"old",
                OpenMode::ReadWrite => b"NEd",
                OpenMode::Write | OpenMode::WriteRead => b"NE",
                OpenMode::Append | OpenMode::AppendRead => b"oldNE",
            };
            assert_eq!(std::fs::read(&path).unwrap(), expected, "{mode:?}");
            // Opening it again empties nothing.
            assert_eq!(file.reopen().unwrap().len(), expected.len() as u64, "{mode:?}");
        }
    }
    assert!(HostFile::open(&folder.0, OpenMode::Read).is_err(), "a folder");
}

#[test]
fn position_and_length() {
    let folder = Folder::new("position");
    let path = folder.join("file");
    let mut file = HostFile::open(&path, OpenMode::WriteRead).unwrap();
    file.write_all(b"0123456789").unwrap();
    let mut byte = [0];
    assert_eq!(file.read_at(3, &mut byte).unwrap(), 1);
    assert_eq!((byte, file.stream_position().unwrap()), (*b"3", 10));
    assert_eq!(file.seek(SeekFrom::End(-2)).unwrap(), 8);
    assert_eq!(file.seek(SeekFrom::Current(-3)).unwrap(), 5);
    assert!(file.seek(SeekFrom::Current(-6)).is_err());
    assert_eq!(file.read(&mut byte).unwrap(), 1);
    assert_eq!(byte, *b"5");

    // Growing gives zeros, writing behind the end too.
    file.set_len(4).unwrap();
    file.set_len(6).unwrap();
    file.seek(SeekFrom::Start(8)).unwrap();
    file.write_all(b"x").unwrap();
    assert_eq!(read(&path).unwrap(), b"0123\0\0\0\0x");

    let mut out = [9; 4];
    assert_eq!(file.read_at(7, &mut out).unwrap(), 2);
    assert_eq!(file.read_at(100, &mut out).unwrap(), 0);
    assert!(file.read_exact_at(7, &mut out).is_err());
    assert_eq!(file.read_at(7, &mut []).unwrap(), 0);
    assert_eq!(vec![1u8, 2, 3].read_at(1, &mut out).unwrap(), 2);
    assert_eq!(vec![1u8, 2, 3].read_at(u64::MAX, &mut out).unwrap(), 0);
}

#[test]
fn many_threads_read_one_file() {
    let folder = Folder::new("threads");
    let path = folder.join("file");
    let data: Vec<u8> = (0..300_000u32).map(|at| (at * 131 + (at >> 8) * 17 + 7) as u8).collect();
    std::fs::write(&path, &data).unwrap();
    let file = open_random(&path).unwrap();
    assert_eq!((file.len(), file.layers()), (300_000, vec![FileLayer::Host]));
    std::thread::scope(|scope| {
        for seed in 1..5u32 {
            let (file, data) = (&file, &data);
            scope.spawn(move || {
                let mut state = seed;
                for _ in 0..500 {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let (at, len) = ((state >> 4) as usize % data.len(), (state >> 7) as usize % 9000);
                    let mut out = vec![0; len];
                    let read = file.read_at(at as u64, &mut out).unwrap();
                    assert_eq!(out[..read], data[at..(at + len).min(data.len())]);
                }
            });
        }
    });
}

#[test]
fn a_descriptor_of_the_app() {
    for bad in ["fd://", "fd://-1", "fd://+3", "fd://1x", "fd://99999999999", "fd://1000000"] {
        assert!(HostFile::open(Path::new(bad), OpenMode::Read).is_err(), "{bad}");
    }
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let folder = Folder::new("descriptor");
        std::fs::write(folder.join("file"), b"0123456789").unwrap();
        let mut app = std::fs::File::open(folder.join("file")).unwrap();
        app.seek(SeekFrom::Start(4)).unwrap();
        let path = PathBuf::from(format!("fd://{}", app.as_raw_fd()));

        let mut one = HostFile::open(&path, OpenMode::Read).unwrap();
        let mut two = one.reopen().unwrap();
        let mut out = [0; 3];
        one.read_exact(&mut out).unwrap();
        assert_eq!(&out, b"012");
        two.seek(SeekFrom::End(-1)).unwrap();
        one.read_exact(&mut out).unwrap();
        assert_eq!(&out, b"345");
        assert_eq!((one.len(), app.stream_position().unwrap()), (10, 4), "the shared position was moved");
        assert!(HostFile::open(&path, OpenMode::ReadWrite).is_err(), "it is read only");

        copy(&path, &folder.join("copy")).unwrap();
        assert_eq!(read(&folder.join("copy")).unwrap(), b"0123456789", "a copy starts at the beginning");

        // Without `O_APPEND` and not emptied.
        let app = std::fs::OpenOptions::new().write(true).open(folder.join("file")).unwrap();
        let path = PathBuf::from(format!("fd://{}", app.as_raw_fd()));
        HostFile::open(&path, OpenMode::Append).unwrap().write_all(b"ab").unwrap();
        HostFile::open(&path, OpenMode::Write).unwrap().write_all(b"X").unwrap();
        assert_eq!(read(&folder.join("file")).unwrap(), b"X123456789ab");
        assert!(HostFile::open(&path, OpenMode::Read).is_err(), "it is write only");
    }
}

#[test]
fn a_file_in_a_state() {
    let (here, there) = (Folder::new("state-here"), Folder::new("state-there"));
    let (from, to) = (UserDirs::new(here.0.clone()), UserDirs::new(there.0.clone()));
    let mut file = HostFile::open(&from.get(UserPath::Nand).join("save"), OpenMode::WriteRead).unwrap();
    file.write_all(b"0123456789").unwrap();
    let mut state = Vec::new();
    file.save(&mut StateWriter::new(&mut state, StateMode::SaveState), &from, "");

    let load = || HostFile::load(&mut StateReader::new(&state, StateMode::SaveState), &to, "").unwrap();
    let path = to.get(UserPath::Nand).join("save");
    std::fs::write(&path, b"0123456789ab").unwrap();
    let mut loaded = load().unwrap();
    assert_eq!((loaded.stream_position().unwrap(), loaded.len()), (10, 12), "a state must not empty the file");
    std::fs::write(&path, b"012").unwrap();
    assert_eq!(load().unwrap().stream_position().unwrap(), 3);
    std::fs::remove_dir_all(to.path(UserPath::Nand)).unwrap();
    assert!(load().is_none());

    let mode = state.len() - 9;
    state[mode] = 6;
    assert!(HostFile::load(&mut StateReader::new(&state, StateMode::SaveState), &to, "").is_err());
}

#[test]
fn a_new_file_replaces_the_old_one_whole() {
    set_storage_provider(Arc::new(Fake));
    let folder = Folder::new("atomic");
    let path = folder.join("sub").join("save");
    write_atomic(&path, b"first, and longer").unwrap();
    write_atomic(&path, b"second").unwrap();
    assert_eq!(read(&path).unwrap(), b"second");

    let failed = replace_file(&path, |file| {
        file.write_all(b"half")?;
        Err(io::ErrorKind::StorageFull.into())
    });
    assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::StorageFull);
    assert_eq!(read(&path).unwrap(), b"second");
    // Even while somebody has the old one open.
    let old = HostFile::open(&path, OpenMode::Read).unwrap();
    write_atomic(&path, b"third").unwrap();
    assert_eq!(read(&path).unwrap(), b"third");
    assert_eq!(old.len(), 6);
    assert_eq!(list(&folder.join("sub")).unwrap(), ["save"], "something is left over");

    assert!(can_atomic_rename(&path) && !can_atomic_rename(&fake(&path)));
    write_atomic(&fake(&path), b"4").unwrap();
    assert_eq!(read(&path).unwrap(), b"4");
}

#[test]
fn delete_files() {
    let folder = Folder::new("delete");
    let path = folder.join("file");
    delete(&path).unwrap();
    assert!(delete(&folder.0).is_err() && size(&folder.0).is_err() && size(&path).is_err());
    assert!(delete_dir(&path).is_err());

    std::fs::write(&path, b"old").unwrap();
    assert_eq!(size(&path).unwrap(), 3);
    assert!(delete_dir(&folder.0).is_err(), "it is not empty");
    // The name is free at once, though the old file is still open.
    let old = HostFile::open(&path, OpenMode::Read).unwrap();
    delete(&path).unwrap();
    create_empty(&path).unwrap();
    let mut data = [0; 3];
    old.read_exact_at(0, &mut data).unwrap();
    assert_eq!((&data, size(&path).unwrap()), (b"old", 0));
    assert!(exists(&folder.join("file/")), "a slash at the end does not count");

    drop(old);
    create_dir_all(&folder.join("a/b")).unwrap();
    delete_dir_all(&folder.join("a")).unwrap();
    assert!(!exists(&folder.join("a")) && delete_dir_all(&folder.join("a")).is_err());
    assert_eq!(folder.names(), ["file"]);
}

#[test]
fn trees() {
    set_storage_provider(Arc::new(Fake));
    let folder = Folder::new("trees");
    let from = folder.join("from");
    for (file, data) in [("a", "1"), ("b/c", "22"), ("b/d/e", "333")] {
        write_atomic(&from.join(file), data.as_bytes()).unwrap();
    }
    for from in [from.clone(), fake(&from)] {
        let mut tree = scan_tree(&from, 8, None).unwrap();
        tree.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(count_entries(&tree), 5);
        assert_eq!((tree[0].size, tree[0].is_dir, tree[1].size, tree[1].is_dir), (1, false, 3, true));
        assert_eq!(tree[1].path, from.join("b"));
        let mut files: Vec<_> = files_in(&tree).iter().map(|file| (file.name.as_str(), file.size)).collect();
        files.sort_unstable();
        assert_eq!(files, [("a", 1), ("c", 2), ("e", 3)]);

        assert_eq!(count_entries(&scan_tree(&from, 0, None).unwrap()), 2);
        assert_eq!(count_entries(&scan_tree(&from, 1, None).unwrap()), 4);
        let stopped = scan_tree(&from, 8, Some(&AtomicBool::new(true)));
        assert_eq!(stopped.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(scan_tree(&from.join("a"), 0, None).is_err());

        // What is there stays.
        let to = folder.join("to");
        write_atomic(&to.join("a"), b"mine").unwrap();
        copy_dir(&from, &fake(&to)).unwrap();
        assert_eq!(read(&to.join("a")).unwrap(), b"mine");
        assert_eq!(read(&to.join("b/d/e")).unwrap(), b"333");
        copy(&from.join("a"), &fake(&to.join("b/d/e"))).unwrap();
        assert_eq!(read(&to.join("b/d/e")).unwrap(), b"1");
        delete_dir_all(&fake(&to)).unwrap();
        assert!(!exists(&to));

        copy_dir(&from, &from).unwrap();
        assert!(copy_dir(&from, &from.join("b")).is_err());
        copy_dir(&folder.join("nowhere"), &to).unwrap();
        assert!(!exists(&to));
    }
}

#[test]
fn rename_through_a_provider() {
    set_storage_provider(Arc::new(Fake));
    let folder = Folder::new("rename");
    let write = |name: &str| write_atomic(&folder.join(name), name.as_bytes()).unwrap();
    // Another name, another folder, and both; with a file that is replaced, and one with the old name in the new folder.
    for to in ["a/2", "b/1", "b/2"] {
        for replaced in [false, true] {
            write("a/1");
            write("b/keep");
            if to == "b/2" {
                write("b/1");
            }
            if replaced {
                write(to);
            }
            rename(&fake(&folder.join("a/1")), &fake(&folder.join(to))).unwrap();
            assert_eq!(read(&folder.join(to)).unwrap(), b"a/1");
            let mut names: Vec<_> = files_in(&scan_tree(&folder.0, 1, None).unwrap())
                .iter()
                .map(|file| {
                    format!("{}/{}", if file.path.starts_with(folder.join("a")) { "a" } else { "b" }, file.name)
                })
                .collect();
            names.sort();
            let expected = if to == "b/2" { vec!["b/1", to, "b/keep"] } else { vec![to, "b/keep"] };
            assert_eq!(names, expected);
            delete_dir_all(&folder.join("a")).unwrap();
            delete_dir_all(&folder.join("b")).unwrap();
        }
    }

    // A failure puts everything back.
    write("b/2");
    assert!(rename(&fake(&folder.join("a/gone")), &fake(&folder.join("b/2"))).is_err());
    assert_eq!(read(&folder.join("b/2")).unwrap(), b"b/2");
    assert_eq!(list(&folder.join("b")).unwrap(), ["2"]);
    write("a/1");
    write("b/refused");
    write("a/refused");
    for to in ["a/refused", "b/refused"] {
        let (from, to) = (folder.join("a/1"), folder.join(to));
        // The fake does not give this name to anything, so it cannot come back either.
        assert!(rename(&fake(&from), &fake(&to)).is_err());
        assert_eq!(read(&from).unwrap(), b"a/1");
        assert!(!exists(&to));
    }
    // A folder is not replaced, and what is in it stays.
    write("c/keep");
    for from in ["a/1", "a"] {
        assert!(rename(&fake(&folder.join(from)), &fake(&folder.join("c"))).is_err());
    }
    assert!(exists(&folder.join("c/keep")) && exists(&folder.join("a/1")));
    // Only in upper case; the storage says that the new name is there.
    write("a/letters");
    rename(&fake(&folder.join("a/letters")), &fake(&folder.join("a/LETTERS"))).unwrap();
    assert!(list(&folder.join("a")).unwrap().contains(&"LETTERS".to_owned()));

    assert!(rename(&fake(&folder.join("a/1")), &folder.join("a/2")).is_err());
    assert!(exists(&folder.join("a/1")));
}

#[test]
fn a_provider_need_not_do_everything() {
    struct Small;
    impl StorageProvider for Small {
        fn open(&self, path: &str, write: bool) -> io::Result<std::fs::File> {
            if path == "content://game" && !write {
                std::fs::File::open(std::env::current_exe()?)
            } else {
                Err(io::ErrorKind::NotFound.into())
            }
        }
        fn list(&self, _: &str) -> io::Result<Vec<String>> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }
    let small = Small;
    assert!(small.handles("content://game") && !small.handles("/game"));
    assert!(small.exists("content://game") && !small.exists("content://other") && !small.is_dir("content://game"));
    assert!(small.size("content://game").unwrap() > 0 && small.open_mode("content://game", "rwt").is_err());
    assert_eq!(small.rename("content://game", "a").unwrap_err().kind(), io::ErrorKind::Unsupported);
}
