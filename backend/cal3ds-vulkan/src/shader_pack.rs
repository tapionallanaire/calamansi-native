// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-shader-presets`: RetroArch shader preset pack: download, unpack, preset listing.
//!
//! libretro's pack of RetroArch shaders (the "slang" ones, which [`crate::shader_preset`] runs), as `ShaderPack.kt` has
//! it. The app opens the connection to [`URL`]; the rest is here. The folder is the one that the app gives to
//! `set_shader_preset_folder`, a path of the host, so plain file calls do.

use std::fs::{self, File};
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use zip::ZipArchive;

pub const URL: &str = "https://buildbot.libretro.com/assets/frontend/shaders_slang.zip";

const PRESET_EXTENSION: &str = ".slangp";
/// Lists the presets of an unpacked pack, as going through its thousands of files takes long on a phone.
const INDEX: &str = "presets.txt";

/// What [`download`] is at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Bytes so far, and of the whole pack if the server said.
    Downloading { done: u64, total: Option<u64> },
    /// Files so far, and all of them.
    Unpacking { done: u64, total: u64 },
}

/// Whether there is a pack in `folder`.
pub fn is_downloaded(folder: &Path) -> bool {
    fs::read_dir(folder).is_ok_and(|mut files| files.next().is_some())
}

/// Puts the pack that `body` brings (the answer to a request for [`URL`]) in place of the one in `folder`, which stays as
/// it was if this fails or is cancelled. `zip` is where the download is kept meanwhile; it is gone afterwards. Not for
/// the thread of the user interface. `progress` returns false to cancel: the error is then [`ErrorKind::Interrupted`],
/// which nothing else gives.
pub fn download(
    body: &mut dyn Read,
    total: Option<u64>,
    zip: &Path,
    folder: &Path,
    progress: &dyn Fn(Step) -> bool,
) -> io::Result<Vec<String>> {
    let result = receive(body, zip, &|done| progress(Step::Downloading { done, total }))
        .and_then(|()| install(zip, folder, &|done, total| progress(Step::Unpacking { done, total })));
    let _ = fs::remove_file(zip);
    result
}

fn receive(body: &mut dyn Read, zip: &Path, progress: &dyn Fn(u64) -> bool) -> io::Result<()> {
    let mut output = File::create(zip)?;
    let mut buffer = vec![0; 64 * 1024];
    let mut done = 0;
    loop {
        go_on(progress(done))?;
        match body.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => {
                output.write_all(&buffer[..read])?;
                done += read as u64;
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn go_on(wanted: bool) -> io::Result<()> {
    if wanted { Ok(()) } else { Err(io::Error::new(ErrorKind::Interrupted, "cancelled")) }
}

/// Unpacks a downloaded pack into `folder`, and returns its presets as [`presets`] does. The pack that was there is
/// replaced as a whole, and stays as it was if the new one cannot be put in its place. `progress` gets the files so far and all of
/// them, and returns false to cancel, as for [`download`]. The zip stays where it is.
pub fn install(zip: &Path, folder: &Path, progress: &dyn Fn(u64, u64) -> bool) -> io::Result<Vec<String>> {
    let name = folder.file_name().ok_or(ErrorKind::InvalidInput)?;
    let beside = |ending: &str| {
        let mut name = name.to_owned();
        name.push(ending);
        folder.with_file_name(name)
    };
    // Unpacked beside the pack there is, then put in its place.
    let (staging, old) = (beside(".new"), beside(".old"));
    remove_folder(&staging)?;
    remove_folder(&old)?;
    let presets = unpack(zip, &staging, progress)
        .and_then(|presets| {
            replace(folder, &staging, &old).map_err(|error| {
                io::Error::new(error.kind(), format!("the pack could not be put in place: {error}"))
            })?;
            Ok(presets)
        })
        .inspect_err(|_| {
            let _ = fs::remove_dir_all(&staging);
        })?;
    // What cannot be deleted now is deleted before the next pack is unpacked.
    let _ = fs::remove_dir_all(&old);
    Ok(presets)
}

/// The pack there is moves aside instead of being deleted first: deleting thousands of files takes long, and an app that
/// is killed meanwhile would be left with half a pack.
fn replace(folder: &Path, staging: &Path, old: &Path) -> io::Result<()> {
    match fs::rename(folder, old) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    fs::rename(staging, folder).inspect_err(|_| {
        let _ = fs::rename(old, folder);
    })
}

fn remove_folder(folder: &Path) -> io::Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn unpack(zip: &Path, staging: &Path, progress: &dyn Fn(u64, u64) -> bool) -> io::Result<Vec<String>> {
    let mut archive = ZipArchive::new(BufReader::new(File::open(zip)?))?;
    fs::create_dir_all(staging)?;
    let mut presets = Vec::new();
    for index in 0..archive.len() {
        go_on(progress(index as u64, archive.len() as u64))?;
        let mut entry = archive.by_index(index)?;
        // Nothing is written outside the folder, whatever the names in the zip.
        let name = path_inside(entry.name()).ok_or_else(|| {
            io::Error::new(ErrorKind::InvalidData, format!("the pack has a file outside its folder: {}", entry.name()))
        })?;
        let path = staging.join(&name);
        if entry.name().ends_with('/') {
            fs::create_dir_all(path)?;
            continue;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        io::copy(&mut entry, &mut File::create(path)?)?;
        if is_preset(&name) {
            presets.push(name);
        }
    }
    sort(&mut presets);
    fs::write(staging.join(INDEX), presets.join("\n"))?;
    Ok(presets)
}

/// An entry's name as a path below the folder, without `.` and `..`. `None` if it leads outside, or to the folder itself.
fn path_inside(name: &str) -> Option<String> {
    let mut parts = Vec::new();
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            // On Windows a part can be more than one name (`a\b`) or a drive (`C:`).
            _ => match Path::new(part).components().collect::<Vec<_>>()[..] {
                [Component::Normal(only)] if only == part => parts.push(part),
                _ => return None,
            },
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn is_preset(name: &str) -> bool {
    let start = name.len().checked_sub(PRESET_EXTENSION.len());
    start.and_then(|start| name.get(start..)).is_some_and(|end| end.eq_ignore_ascii_case(PRESET_EXTENSION))
}

fn sort(presets: &mut [String]) {
    presets.sort_by_cached_key(|name| name.to_lowercase());
}

/// The presets in the pack, as paths in it (`handheld/lcd-grid-v2.slangp`, what `Settings::shader_preset` takes), sorted
/// whatever their case. From the index written when the pack was unpacked; a pack without one is gone through once for it.
pub fn presets(folder: &Path) -> Vec<String> {
    let index = folder.join(INDEX);
    if let Ok(list) = fs::read_to_string(&index) {
        return list.lines().filter(|line| !line.trim().is_empty()).map(str::to_owned).collect();
    }
    let mut found = Vec::new();
    let mut folders: Vec<(PathBuf, String)> = vec![(folder.to_owned(), String::new())];
    while let Some((path, prefix)) = folders.pop() {
        for file in fs::read_dir(path).into_iter().flatten().flatten() {
            let path = file.path();
            let name = format!("{prefix}{}", file.file_name().to_string_lossy());
            if path.is_dir() {
                folders.push((path, name + "/"));
            } else if is_preset(&name) && path.is_file() {
                found.push(name);
            }
        }
    }
    sort(&mut found);
    // Without the index the next call goes through the folder again.
    let _ = fs::write(index, found.join("\n"));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    struct Folder(PathBuf);
    impl Folder {
        fn new(test: &str) -> Self {
            let path = std::env::temp_dir().join(format!("cal3ds-shader-pack-{test}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn pack(&self) -> PathBuf {
            self.0.join("slang")
        }
        fn zip(&self, entries: &[(&str, &str)]) -> PathBuf {
            let path = self.0.join("pack.zip");
            let mut zip = ZipWriter::new(File::create(&path).unwrap());
            for (name, text) in entries {
                // Not `add_directory`: a folder in a zip is a name with a slash at its end.
                zip.start_file(*name, SimpleFileOptions::default()).unwrap();
                zip.write_all(text.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
            path
        }
        fn names(&self) -> Vec<String> {
            let files = fs::read_dir(&self.0).unwrap();
            let mut names: Vec<_> = files.map(|file| file.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const PACK: [(&str, &str); 7] = [
        ("handheld/", ""),
        ("handheld/lcd-grid-v2.slangp", "shaders = 1"),
        ("handheld/shaders/lcd.slang", "#version 450"),
        ("crt/Zfast.SLANGP", "z"),
        ("crt/./x/../crt-geom.slangp", "geom"),
        ("Bezel/a.slangp", "a"),
        ("crt/readme.slangp.txt", ""),
    ];
    const PRESETS: [&str; 4] =
        ["Bezel/a.slangp", "crt/crt-geom.slangp", "crt/Zfast.SLANGP", "handheld/lcd-grid-v2.slangp"];

    #[test]
    fn a_pack_replaces_the_one_before_and_lists_its_presets() {
        let folder = Folder::new("install");
        let zip = folder.zip(&PACK);
        assert!(!is_downloaded(&folder.pack()));
        fs::create_dir_all(folder.pack().join("old")).unwrap();
        assert!(is_downloaded(&folder.pack()));
        // What an app that was killed left behind.
        fs::create_dir_all(folder.0.join("slang.new/left")).unwrap();
        fs::create_dir_all(folder.0.join("slang.old/left")).unwrap();

        let steps = RefCell::new(Vec::new());
        let installed = install(&zip, &folder.pack(), &|done, total| {
            steps.borrow_mut().push((done, total));
            true
        });
        assert_eq!(installed.unwrap(), PRESETS);
        assert_eq!(steps.into_inner(), (0..7).map(|done| (done, 7)).collect::<Vec<_>>());
        assert_eq!(folder.names(), ["pack.zip", "slang"]);
        assert!(!folder.pack().join("old").exists() && !folder.pack().join("left").exists());
        assert_eq!(fs::read_to_string(folder.pack().join("handheld/shaders/lcd.slang")).unwrap(), "#version 450");
        assert_eq!(fs::read_to_string(folder.pack().join("crt/crt-geom.slangp")).unwrap(), "geom");

        // From the index, then from the files, which writes the index again.
        let index = folder.pack().join(INDEX);
        assert_eq!(fs::read_to_string(&index).unwrap(), PRESETS.join("\n"));
        assert_eq!(presets(&folder.pack()), PRESETS);
        fs::remove_file(&index).unwrap();
        assert_eq!(presets(&folder.pack()), PRESETS);
        assert_eq!(fs::read_to_string(&index).unwrap(), PRESETS.join("\n"));
        fs::write(&index, "one.slangp\r\n \n\ntwo.slangp\n").unwrap();
        assert_eq!(presets(&folder.pack()), ["one.slangp", "two.slangp"]);

        assert!(presets(&folder.0.join("none")).is_empty());
        assert!(!folder.0.join("none").exists());
    }

    #[test]
    fn names_that_lead_outside_are_refused() {
        for name in ["../x", "a/../../x", "..", "a/..", ".", "/", "", "/../x"] {
            assert_eq!(path_inside(name), None, "{name}");
        }
        for (name, path) in [("/etc/x", "etc/x"), ("a//b/", "a/b"), ("a/../b", "b"), ("..a/b..", "..a/b..")] {
            assert_eq!(path_inside(name).as_deref(), Some(path), "{name}");
        }
        #[cfg(windows)]
        for name in ["..\\x", "a/..\\..\\x", "C:/x", "C:x", "\\x"] {
            assert_eq!(path_inside(name), None, "{name}");
        }
        #[cfg(not(windows))]
        assert_eq!(path_inside("..\\x").as_deref(), Some("..\\x"));
    }

    #[test]
    fn a_pack_that_fails_leaves_the_one_before() {
        let folder = Folder::new("fails");
        fs::create_dir_all(folder.pack()).unwrap();
        fs::write(folder.pack().join("mine.slangp"), "").unwrap();
        let untouched = |zip: &Path, kind, cancel_at| {
            let error = install(zip, &folder.pack(), &|done, _| done != cancel_at).unwrap_err();
            assert_eq!(error.kind(), kind, "{error}");
            assert_eq!(folder.names(), ["pack.zip", "slang"]);
            assert!(folder.pack().join("mine.slangp").exists());
            error.to_string()
        };

        let zip = folder.zip(&[("a.slangp", ""), ("../escaped.slangp", "")]);
        let message = untouched(&zip, ErrorKind::InvalidData, u64::MAX);
        assert_eq!(message, "the pack has a file outside its folder: ../escaped.slangp");

        let zip = folder.zip(&PACK);
        assert_eq!(untouched(&zip, ErrorKind::Interrupted, 3), "cancelled");

        // A damaged file: its checksum is wrong.
        let mut bytes = fs::read(&zip).unwrap();
        let name = b"handheld/lcd-grid-v2.slangp";
        let data = bytes.windows(name.len()).position(|at| at == name).unwrap() + name.len();
        bytes[data + 3] ^= 0x10;
        fs::write(&zip, &bytes).unwrap();
        assert!(install(&zip, &folder.pack(), &|_, _| true).is_err());
        assert_eq!(folder.names(), ["pack.zip", "slang"]);

        // The page of a hotspot in place of the pack.
        fs::write(&zip, "<html>").unwrap();
        untouched(&zip, ErrorKind::InvalidData, u64::MAX);
    }

    /// Windows does not move a folder while a file in it is open, which makes each of the two moves fail here.
    #[cfg(windows)]
    #[test]
    fn a_pack_that_cannot_be_put_in_place_leaves_the_one_before() {
        let folder = Folder::new("place");
        let zip = folder.zip(&PACK);
        fs::create_dir_all(folder.pack()).unwrap();
        let mine = folder.pack().join("mine.slangp");
        fs::write(&mine, "").unwrap();
        for open in [mine.clone(), folder.0.join("slang.new/handheld/lcd-grid-v2.slangp")] {
            let held = RefCell::new(None);
            let error = install(&zip, &folder.pack(), &|done, _| {
                if done == 6 {
                    *held.borrow_mut() = Some(File::open(&open).unwrap());
                }
                true
            });
            let error = error.unwrap_err().to_string();
            assert!(error.starts_with("the pack could not be put in place"), "{error}");
            drop(held);
            assert_eq!(folder.names(), ["pack.zip", "slang"]);
            assert_eq!(fs::read_dir(folder.pack()).unwrap().count(), 1);
            assert!(mine.exists());
        }
        assert_eq!(install(&zip, &folder.pack(), &|_, _| true).unwrap(), PRESETS);
        assert!(!mine.exists());
    }

    /// Gives a few bytes at a time, and an interruption before each, as a socket may.
    struct Socket<'a>(&'a [u8], bool, bool);
    impl Read for Socket<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.1 = !self.1;
            if self.1 {
                return Err(ErrorKind::Interrupted.into());
            }
            if self.0.is_empty() && self.2 {
                return Err(ErrorKind::TimedOut.into());
            }
            let len = buffer.len().min(100);
            self.0.read(&mut buffer[..len])
        }
    }

    #[test]
    fn a_download_is_unpacked_and_its_zip_removed() {
        let folder = Folder::new("download");
        let zip = folder.zip(&PACK);
        let bytes = fs::read(&zip).unwrap();
        let total = Some(bytes.len() as u64);
        let into = folder.0.join("download.zip");
        fs::remove_file(zip).unwrap();

        let error = download(&mut Socket(&bytes, false, true), total, &into, &folder.pack(), &|_| true).unwrap_err();
        assert_eq!((error.kind(), folder.names().len()), (ErrorKind::TimedOut, 0));
        let little = |step| matches!(step, Step::Downloading { done: ..=250, .. });
        let error = download(&mut Socket(&bytes, false, false), None, &into, &folder.pack(), &little).unwrap_err();
        assert_eq!((error.kind(), folder.names().len()), (ErrorKind::Interrupted, 0));

        let received = Cell::new(0);
        let last = Cell::new(None);
        let watch = |step| {
            if let Step::Downloading { done, total: of } = step {
                assert!(done >= received.replace(done) && of == total);
            }
            last.set(Some(step));
            true
        };
        let found = download(&mut Socket(&bytes, false, false), total, &into, &folder.pack(), &watch).unwrap();
        assert_eq!((found, Some(received.get())), (PRESETS.map(str::to_owned).to_vec(), total));
        assert_eq!(last.get(), Some(Step::Unpacking { done: 6, total: 7 }));
        assert_eq!(folder.names(), ["slang"]);
    }
}
