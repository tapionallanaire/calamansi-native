// SPDX-License-Identifier: GPL-3.0-or-later
//! Which paths are the host's own and which belong to the app's storage access.

use super::{file_name, parent_path};
use parking_lot::RwLock;
use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Opens paths that `std::fs` cannot. The Android frontend installs one for `content://` paths:
/// `JavaStorage` for the functions that the Java side of the C++ emulator has.
///
/// Only `open` and `list` are needed to play from such a path. A provider that also holds the user folder needs the rest.
pub trait StorageProvider: Send + Sync {
    /// The file exists, unless `write` is set and the provider can create it.
    fn open(&self, path: &str, write: bool) -> io::Result<File>;
    fn list(&self, path: &str) -> io::Result<Vec<String>>;

    /// All other paths go to `std::fs`.
    fn handles(&self, path: &str) -> bool {
        path.starts_with("content://")
    }
    /// `mode` is one of `ParcelFileDescriptor.parseMode`: `r`, `w`, `wt`, `wa`, `rw`, `rwt`, `rwa`.
    fn open_mode(&self, path: &str, mode: &str) -> io::Result<File> {
        self.open(path, mode != "r")
    }
    fn exists(&self, path: &str) -> bool {
        self.open(path, false).is_ok() || self.is_dir(path)
    }
    fn is_dir(&self, _path: &str) -> bool {
        false
    }
    fn size(&self, path: &str) -> io::Result<u64> {
        Ok(self.open(path, false)?.metadata()?.len())
    }
    fn create_file(&self, _folder: &str, _name: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn create_dir(&self, _folder: &str, _name: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    /// A file or a folder.
    fn delete(&self, _path: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    /// Another name in the same folder. No file has that name.
    fn rename(&self, _path: &str, _name: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    /// The same name in another folder. No file there has it.
    fn move_to(&self, _name: &str, _from_folder: &str, _to_folder: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

static PROVIDER: RwLock<Option<Arc<dyn StorageProvider>>> = RwLock::new(None);

pub fn set_storage_provider(provider: Arc<dyn StorageProvider>) {
    *PROVIDER.write() = Some(provider);
}

pub(super) enum Place<'a> {
    Host(&'a Path),
    Provider(Arc<dyn StorageProvider>, &'a str),
}
pub(super) fn place(path: &Path) -> Place<'_> {
    if let Some(text) = path.to_str() {
        let provider = PROVIDER.read();
        if let Some(provider) = provider.as_ref().filter(|provider| provider.handles(text)) {
            return Place::Provider(provider.clone(), text);
        }
    }
    // A slash at the end would make the system insist on a folder.
    Place::Host(host_path(path, cfg!(target_os = "android")).components().as_path())
}
/// The app puts a `!` before a path of the host, because the C++ takes others as below the user folder.
fn host_path(path: &Path, marked: bool) -> &Path {
    path.to_str().filter(|_| marked).and_then(|path| path.strip_prefix('!')).map_or(path, Path::new)
}

pub(super) fn next_number() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// `/` for what is at the top.
pub(super) fn folder_of(path: &str) -> &str {
    match parent_path(path) {
        "" => "/",
        folder if folder.len() == path.len() => "/",
        folder => folder,
    }
}
fn joined(folder: &str, name: &str) -> String {
    format!("{}/{name}", folder.trim_end_matches('/'))
}

pub(super) fn create_dir_all(provider: &dyn StorageProvider, path: &str) -> io::Result<()> {
    let path = path.trim_end_matches('/');
    if path.is_empty() || provider.is_dir(path) {
        return Ok(());
    }
    let folder = folder_of(path);
    create_dir_all(provider, folder)?;
    provider.create_dir(folder, file_name(path))
}

/// Android can give a file another name or another folder, but not both at once, and it does not replace a file: it makes
/// a `name (1)`. So a file at `to` goes out of the way first and comes back if something fails. A folder at `to` is refused:
/// to delete it would delete what is in it.
///
/// The C++ went through a folder `/tmp` in the user's folder and never emptied it.
pub(super) fn rename(provider: &dyn StorageProvider, from: &str, to: &str) -> io::Result<()> {
    if from == to {
        return Ok(());
    }
    let ((from_folder, from_name), (to_folder, to_name)) =
        ((folder_of(from), file_name(from)), (folder_of(to), file_name(to)));
    let unused = |name: &str| format!("{name}.{}.{}", std::process::id(), next_number());

    // Android's shared storage takes `A` and `a` for one name. Then the file at `to` is the one to be renamed.
    let same = from.to_lowercase() == to.to_lowercase();
    if !same && provider.is_dir(to) {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let old = (!same && provider.exists(to)).then(|| unused(to_name));
    if let Some(old) = &old {
        provider.rename(to, old)?;
    }
    let moved = if from_folder == to_folder {
        provider.rename(from, to_name)
    } else if from_name == to_name {
        provider.move_to(from_name, from_folder, to_folder)
    } else {
        // Under a name that neither folder has.
        let between = unused(from_name);
        provider.rename(from, &between).and_then(|()| {
            let moved = provider.move_to(&between, from_folder, to_folder).and_then(|()| {
                provider.rename(&joined(to_folder, &between), to_name).inspect_err(|_| {
                    let _ = provider.move_to(&between, to_folder, from_folder);
                })
            });
            moved.inspect_err(|_| {
                let _ = provider.rename(&joined(from_folder, &between), from_name);
            })
        })
    };
    if let Some(old) = old {
        let old = joined(to_folder, &old);
        let done = if moved.is_ok() { provider.delete(&old) } else { provider.rename(&old, to_name) };
        if let Err(error) = done {
            log::error!("{old} is left over: {error}");
        }
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mark_of_a_host_path_goes_on_android_only() {
        assert_eq!(host_path(Path::new("!/storage/a.cci"), true), Path::new("/storage/a.cci"));
        assert_eq!(host_path(Path::new("/storage/!a.cci"), true), Path::new("/storage/!a.cci"));
        assert_eq!(host_path(Path::new("!a.cci"), false), Path::new("!a.cci"));
    }
    #[test]
    fn folders() {
        assert_eq!(folder_of("/a/b"), "/a");
        assert_eq!(folder_of("/a"), "/");
        assert_eq!(folder_of("a"), "/");
        assert_eq!(joined("/", "a"), "/a");
        assert_eq!(joined("/a", "b"), "/a/b");
    }
}
