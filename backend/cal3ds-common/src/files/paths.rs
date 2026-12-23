// SPDX-License-Identifier: GPL-3.0-or-later
//! The emulator's folders, and paths as text.
//!
//! The text functions take `/` and `\`, because a path may come from the guest, from a tar archive or from another host.
//! For a path of this host alone use `std::path`.

use std::collections::HashMap;
use std::io;
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;

/// Text file with the console's keys, in [`UserPath::SysData`].
pub const KEYS_FILE: &str = "keys.txt";
/// The shared system font, in [`UserPath::SysData`].
pub const SHARED_FONT_FILE: &str = "shared_font.bin";

/// The user folder of this name is the app's, and in the data folder of native play (`engine/core`). Native play has the saves,
/// SD card and NAND of the game in `user` beside it, and emulated play has the same ones. See "User folder" in DESIGN.md.
const BESIDE_NATIVE: &str = "emulation";

/// Folders of the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UserPath {
    User,
    /// `savedata` and `extdata` are in it: `cal3ds_fs::{save, ext_save}`. So are NAND and SD card. It is laid out as in
    /// native play, and whatever moves here must move there.
    Saves,
    Config,
    Cache,
    Shader,
    Nand,
    Sdmc,
    SysData,
    /// `textures/<title id>` and `mods/<title id>` are in it.
    LoadDir,
    DumpDir,
    Cheats,
    States,
    Log,
    Amiibo,
    Icons,
    Dlls,
}

/// Set once per run. Passed down, unlike the C++ global, so that two runs in one process (tests) do not
/// share folders.
#[derive(Clone, Debug)]
pub struct UserDirs {
    root: PathBuf,
    /// Folders that are not in their place below `root`.
    moved: HashMap<UserPath, PathBuf>,
}

impl UserDirs {
    pub fn new(root: PathBuf) -> Self {
        Self { root, moved: HashMap::new() }
    }

    /// Where the C++ emulator keeps its data if nobody says otherwise. The app on Android knows its folder and does not
    /// need this; there it is `$HOME`, for tests that run without the app.
    pub fn platform_default() -> io::Result<Self> {
        #[cfg(windows)]
        {
            let local = std::env::current_exe()?.with_file_name("user");
            if local.is_dir() {
                log::info!("Using the local user directory");
                return Ok(Self::new(local));
            }
            let roaming = std::env::var_os("APPDATA").filter(|folder| !folder.is_empty());
            Ok(Self::new(Path::new(&roaming.ok_or(io::ErrorKind::NotFound)?).join("Azahar")))
        }
        #[cfg(target_os = "android")]
        {
            let home = std::env::var_os("HOME").filter(|folder| !folder.is_empty());
            Ok(Self::new(home.ok_or(io::ErrorKind::NotFound)?.into()))
        }
        #[cfg(not(any(windows, target_os = "android")))]
        {
            if let Ok(local) = std::env::current_dir().map(|folder| folder.join("user"))
                && local.exists()
            {
                return Ok(Self::new(local));
            }
            // The XDG base directories. The variables must hold absolute paths.
            let folder = |variable: &str, below_home: &str| {
                let folder = match std::env::var_os(variable) {
                    Some(folder) => PathBuf::from(folder),
                    None => std::env::home_dir().ok_or(io::ErrorKind::NotFound)?.join(below_home),
                };
                let problem = || io::Error::new(io::ErrorKind::InvalidInput, format!("{variable} is not absolute"));
                if folder.is_absolute() { Ok(folder.join("azahar-emu")) } else { Err(problem()) }
            };
            let mut dirs = Self::new(folder("XDG_DATA_HOME", ".local/share")?);
            dirs.moved.insert(UserPath::Config, folder("XDG_CONFIG_HOME", ".config")?);
            dirs.moved.insert(UserPath::Cache, folder("XDG_CACHE_HOME", ".cache")?);
            Ok(dirs)
        }
    }

    /// Moves one folder, as the settings do with NAND and SD card. It must exist.
    pub fn set(&mut self, which: UserPath, folder: PathBuf) -> io::Result<()> {
        // An empty path would be the top of a storage provider.
        if folder.as_os_str().is_empty() || !super::is_dir(&folder) {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        self.moved.insert(which, folder);
        Ok(())
    }

    /// Creates the folder if it is missing.
    pub fn get(&self, which: UserPath) -> PathBuf {
        let folder = self.path(which);
        if let Err(error) = super::create_dir_all(&folder) {
            log::error!("could not create {}: {error}", folder.display());
        }
        folder
    }

    /// Where the folder is or would be.
    pub fn path(&self, which: UserPath) -> PathBuf {
        if let Some(folder) = self.moved.get(&which) {
            return folder.clone();
        }
        let saves = || match self.root.file_name() {
            Some(name) if name == BESIDE_NATIVE => self.root.with_file_name("user"),
            _ => self.root.join("user"),
        };
        self.root.join(match which {
            UserPath::User => return self.root.clone(),
            UserPath::Saves => return saves(),
            UserPath::Nand => return saves().join("nand"),
            UserPath::Sdmc => return saves().join("sdmc"),
            UserPath::Config => "config",
            UserPath::Cache => "cache",
            UserPath::Shader => "shaders",
            UserPath::SysData => "sysdata",
            UserPath::LoadDir => "load",
            UserPath::DumpDir => "dump",
            UserPath::Cheats => "cheats",
            UserPath::States => "states",
            UserPath::Log => "log",
            UserPath::Amiibo => "amiibo",
            UserPath::Icons => "icons",
            UserPath::Dlls => "external_dlls",
        })
    }

    /// For a save state, which may be loaded where the emulator's folders and the ROM are elsewhere.
    pub fn portable_path(&self, path: &str, rom: &str) -> String {
        self.places(rom).into_iter().fold(slashes(path), |path, (placeholder, place)| match place.as_str() {
            "" => path,
            place => path.replacen(place, placeholder, 1),
        })
    }
    /// Reads what [`portable_path`](Self::portable_path) made.
    pub fn local_path(&self, path: &str, rom: &str) -> String {
        self.places(rom)
            .into_iter()
            .fold(path.to_owned(), |path, (placeholder, place)| path.replacen(placeholder, &place, 1))
    }
    fn places(&self, rom: &str) -> [(&'static str, String); 4] {
        let folder = |which| {
            let mut folder = slashes(&self.path(which).to_string_lossy());
            if !folder.ends_with('/') {
                folder.push('/');
            }
            folder
        };
        [
            ("%CITRA_ROM_FILE%", slashes(rom)),
            ("%CITRA_USER_DIR%", folder(UserPath::User)),
            ("%CITRA_USER_SDMC%", folder(UserPath::Sdmc)),
            ("%CITRA_USER_NAND%", folder(UserPath::Nand)),
        ]
    }
}

/// Windows takes both; the others know only this one.
fn slashes(path: &str) -> String {
    if cfg!(windows) { path.replace('\\', "/") } else { path.to_owned() }
}

const SEPARATORS: [char; 2] = ['/', '\\'];

/// `C:\Users\Yuzu\save.bin` to `C:`, `Users`, `Yuzu` and `save.bin`. A separator at the start gives an empty first part.
pub fn split_components(path: &str) -> Vec<&str> {
    path.split_terminator(SEPARATORS).collect()
}
/// Up to the last separator. All of it if there is none.
pub fn parent_path(path: &str) -> &str {
    path.rfind(SEPARATORS).map_or(path, |at| &path[..at])
}
/// After the first part: `/a/b/c` to `b/c`. All of it if there is only one part.
pub fn path_without_top(path: &str) -> &str {
    let path = path.trim_start_matches(SEPARATORS);
    path.split_once(SEPARATORS).map_or(path, |(_, rest)| rest)
}
/// After the last separator.
pub fn file_name(path: &str) -> &str {
    path.rfind(SEPARATORS).map_or(path, |at| &path[at + 1..])
}
/// After the last dot. Empty if there is none.
pub fn extension(name: &str) -> &str {
    name.rfind('.').map_or("", |at| &name[at + 1..])
}
/// Without the separator at the end, if there is one.
pub fn remove_trailing_slash(path: &str) -> &str {
    path.strip_suffix(SEPARATORS).unwrap_or(path)
}

/// One kind of separator, never two in a row, and none at the end. `separator` is `/`, `\` or [`std::path::MAIN_SEPARATOR`].
///
/// On Android only the separator at the end goes: `content://` must stay as it is.
pub fn sanitize_path(path: &str, separator: char) -> String {
    debug_assert!(SEPARATORS.contains(&separator));
    if cfg!(target_os = "android") {
        return remove_trailing_slash(path).to_owned();
    }
    let mut clean = String::with_capacity(path.len());
    for (at, c) in path.chars().enumerate() {
        let c = if SEPARATORS.contains(&c) { separator } else { c };
        // On Windows `\\server\share` is a network path, so the first two may be the same.
        let may_repeat = cfg!(windows) && at == 1;
        if c != separator || may_repeat || !clean.ends_with(separator) {
            clean.push(c);
        }
    }
    remove_trailing_slash(&clean).to_owned()
}

/// The 8.3 name of a file: name and extension, filled up with spaces, with a 0 at the end. Loosely after
/// <https://en.wikipedia.org/wiki/8.3_filename>. Two files can get the same one.
pub fn split_filename_83(name: &str) -> ([u8; 9], [u8; 4]) {
    let mut short = *b"        \0";
    let mut extension = *b"   \0";
    // Of bytes, as in the C++: a guest sees the UTF-8 of a letter that is not ASCII.
    let (stem, end) = match name.rfind('.') {
        Some(point) => (&name.as_bytes()[..point], &name.as_bytes()[point + 1..]),
        None => (name.as_bytes(), &[][..]),
    };
    let mut allowed = stem.iter().filter(|byte| !b".\"/\\[]:;=, ".contains(byte));
    for (to, byte) in short[..8].iter_mut().zip(&mut allowed) {
        *to = byte.to_ascii_uppercase();
    }
    if allowed.next().is_some() {
        short[6..8].copy_from_slice(b"~1");
    }
    for (to, byte) in extension[..3].iter_mut().zip(end) {
        *to = byte.to_ascii_uppercase();
    }
    (short, extension)
}
