// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-android-runtime`: which Vulkan driver opens (`GpuDriverHelper`, `GpuDriverMetadata`, `driver_probe`).
//!
//! The order is: the driver the user installed, the one the app comes with, the system's. Replacement drivers are for
//! Adreno GPUs and open through adrenotools, whose libraries (`libadrenotools.so`, `libmain_hook.so`, `libhook_impl.so`,
//! `libfile_redirect_hook.so`) are native libraries of the app. Without those only the system's driver is there.

use cal3ds_api::Settings;
use cal3ds_common::logging::{PROFILING, diagnostics};
use cal3ds_vulkan::Device;
use libloading::Library;
use parking_lot::Mutex;
use serde_json::Value;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

const LOG: &str = "Frontend";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriverChoice {
    /// The one the user picked, in the app's own folder.
    Custom(PathBuf),
    BuiltIn(PathBuf),
    System,
}

/// The driver opened last. A process keeps one, as sessions come and go.
struct Opened {
    /// `None` is the system's.
    path: Option<PathBuf>,
    redirect: Option<PathBuf>,
    library: Arc<Library>,
}
static OPENED: Mutex<Option<Opened>> = Mutex::new(None);

/// Tries the drivers in order and remembers one that crashed, for this app version and system build.
///
/// `built_in` is one of the app's native libraries, `None` also if the user chose the system's driver. It has to show that
/// it works once per `build` (version code and `Build.FINGERPRINT`), and the outcome is kept in `state_dir`: a trial that
/// is still noted as running when the app starts is one the app did not survive. A driver the user picked has no trial.
///
/// Call it at the start of the app and after another driver was installed, not while a session runs.
pub fn choose_driver(
    custom: Option<PathBuf>,
    built_in: Option<PathBuf>,
    state_dir: &Path,
    build: &str,
) -> DriverChoice {
    // What was at a path may be another driver now.
    *OPENED.lock() = None;
    choose(custom, built_in, state_dir, build, |path, prove| {
        let hooks = path.parent().unwrap_or(Path::new(""));
        let Some(library) = open_library(Some(path), hooks, None) else { return false };
        if prove && !proves_itself(path, &library) {
            return false;
        }
        *OPENED.lock() = Some(Opened { path: Some(path.into()), redirect: None, library });
        true
    })
}

const TRIAL_FILE: &str = "built_in_driver";

/// `open` gets the driver, and whether that has to prove itself. It says whether the driver was taken.
fn choose(
    custom: Option<PathBuf>,
    built_in: Option<PathBuf>,
    state_dir: &Path,
    build: &str,
    open: impl FnOnce(&Path, bool) -> bool,
) -> DriverChoice {
    if let Some(custom) = custom {
        if custom.is_file() {
            return DriverChoice::Custom(custom);
        }
        log::warn!(target: LOG, "GPU driver {} is not there", custom.display());
        return DriverChoice::System;
    }
    let Some(built_in) = built_in else { return DriverChoice::System };

    let trial = state_dir.join(TRIAL_FILE);
    let outcome = fs::read_to_string(&trial).unwrap_or_default();
    let is = |word: &str| outcome.strip_prefix(word).and_then(|rest| rest.strip_prefix(' ')) == Some(build);
    if is("fails") || is("running") {
        log::warn!(target: LOG, "GPU driver {} is not used, earlier trial: {outcome}", built_in.display());
        return DriverChoice::System;
    }
    let proven = is("works");
    if !proven {
        // On the storage before the driver is touched, in case the device does not survive it.
        let write = || -> io::Result<()> {
            let mut file = File::create(&trial)?;
            write!(file, "running {build}")?;
            file.sync_all()
        };
        if let Err(error) = write() {
            log::error!(target: LOG, "The trial of the GPU driver cannot be noted, so it is not tried: {error}");
            return DriverChoice::System;
        }
    }
    let works = open(&built_in, !proven);
    if !proven && let Err(error) = fs::write(&trial, format!("{} {build}", if works { "works" } else { "fails" })) {
        log::error!(target: LOG, "The outcome of the GPU driver's trial cannot be noted: {error}");
    }
    log::info!(target: LOG, "The app's own GPU driver {}: taken {works}", built_in.display());
    if works { DriverChoice::BuiltIn(built_in) } else { DriverChoice::System }
}

/// Whether the driver that a Vulkan library opened with a replacement uses is that driver, and works on this device: one
/// that cannot be loaded is silently replaced by the system's. Only for Mesa's Turnip, which is what the app may come with.
///
/// This makes the device of the renderer. (The C++ makes a bare one, under the names of the renderer, because Turnip may
/// take what it is told of an application once for the process.) So a driver that lacks what the renderer needs fails
/// here, where the system's is still to be had.
fn proves_itself(path: &Path, library: &Arc<Library>) -> bool {
    /// `VK_DRIVER_ID_MESA_TURNIP`.
    const TURNIP: i32 = 18;
    let start = Instant::now();
    let (works, found) = match Device::new(None, Some(library.clone()), &Settings::default()) {
        Err(error) => (false, error),
        Ok(device) => {
            let features = &device.features;
            if features.driver.as_raw() == TURNIP {
                (true, format!("{}, {} {}", features.name, features.driver_name, features.driver_info))
            } else {
                (false, format!("was not taken: {} answers", features.name))
            }
        }
    };
    log::info!(
        target: LOG, "GPU driver {} {}: {found} ({:.1} ms)", path.display(),
        if works { "works" } else { "is not used" }, start.elapsed().as_secs_f64() * 1000.0
    );
    works
}

/// For `OpenRequest::driver`. `None` is the system's, also for a driver that does not open.
pub fn open_driver(choice: &DriverChoice, native_library_dir: &Path) -> Option<Arc<Library>> {
    open_driver_redirected(choice, native_library_dir, None)
}

/// With `renderer_debug`, the files that the driver opens are looked for in the folder `redirect`, which has to exist. That
/// goes for the system's driver too, and `None` then only comes back without adrenotools.
pub fn open_driver_redirected(
    choice: &DriverChoice,
    native_library_dir: &Path,
    redirect: Option<&Path>,
) -> Option<Arc<Library>> {
    if let DriverChoice::Custom(path) | DriverChoice::BuiltIn(path) = choice {
        let library = open_kept(Some(path), native_library_dir, redirect);
        if library.is_some() {
            return library;
        }
        log::error!(target: LOG, "GPU driver {} does not open, the system's is used", path.display());
    }
    // Without a redirection the renderer opens the system's by itself.
    redirect.and_then(|_| open_kept(None, native_library_dir, redirect))
}
fn open_kept(path: Option<&Path>, hooks: &Path, redirect: Option<&Path>) -> Option<Arc<Library>> {
    let mut opened = OPENED.lock();
    if let Some(opened) = &*opened
        && opened.path.as_deref() == path
        && opened.redirect.as_deref() == redirect
    {
        return Some(opened.library.clone());
    }
    let library = open_library(path, hooks, redirect);
    *opened = library.map(|library| Opened { path: path.map(Into::into), redirect: redirect.map(Into::into), library });
    opened.as_ref().map(|opened| opened.library.clone())
}

/// `adrenotools_open_libvulkan`: the system's Vulkan library, in a namespace where it finds this driver for the system's.
/// Without a driver it is the system's, for `redirect`.
#[cfg(all(target_os = "android", target_arch = "aarch64"))]
fn open_library(driver: Option<&Path>, hooks: &Path, redirect: Option<&Path>) -> Option<Arc<Library>> {
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::ptr::{null, null_mut};
    const CUSTOM: c_int = 1 << 0;
    const FILE_REDIRECT: c_int = 1 << 1;
    /// Flags of `dlopen`, features, folder for temporary libraries, that of the hooks, that of the driver, the driver,
    /// folder for its files, and what a mapping of GPU memory comes back in.
    type Open = unsafe extern "C" fn(
        c_int,
        c_int,
        *const c_char,
        *const c_char,
        *const c_char,
        *const c_char,
        *const c_char,
        *mut *mut c_void,
    ) -> *mut c_void;

    // It puts folder and name together as they are.
    let folder = |path: &Path| CString::new(format!("{}/", path.to_str()?)).ok();
    let tools = hooks.join("libadrenotools.so");
    let tools = cal3ds_common::host::open_library(&[tools.to_str()?, "libadrenotools.so"])?;
    let hooks = folder(hooks)?;
    let driver = match driver {
        Some(path) => Some((folder(path.parent()?)?, CString::new(path.file_name()?.to_str()?).ok()?)),
        None => None,
    };
    let redirect = match redirect {
        Some(path) => Some(folder(path)?),
        None => None,
    };
    // It refuses a path without its feature.
    let features = if driver.is_some() { CUSTOM } else { 0 } | if redirect.is_some() { FILE_REDIRECT } else { 0 };
    // SAFETY: the signature is that of `adrenotools/driver.h`, and the strings live through the call. What it gives is a
    // handle of `dlopen` that is ours. The code of adrenotools has to stay, as hooks run whenever the driver is used.
    let handle = unsafe {
        let open = *tools.get::<Open>(b"adrenotools_open_libvulkan\0").ok()?;
        std::mem::forget(tools);
        open(
            libc::RTLD_NOW,
            features,
            null(),
            hooks.as_ptr(),
            driver.as_ref().map_or(null(), |(folder, _)| folder.as_ptr()),
            driver.as_ref().map_or(null(), |(_, name)| name.as_ptr()),
            redirect.as_ref().map_or(null(), |path| path.as_ptr()),
            null_mut(),
        )
    };
    // SAFETY: as above.
    (!handle.is_null()).then(|| Arc::new(unsafe { libloading::os::unix::Library::from_raw(handle) }.into()))
}
#[cfg(not(all(target_os = "android", target_arch = "aarch64")))]
fn open_library(_: Option<&Path>, _: &Path, _: Option<&Path>) -> Option<Arc<Library>> {
    None
}

/// Whether the device has Qualcomm's KGSL driver for the GPU, which is what replacement drivers need.
pub fn is_adreno() -> bool {
    Path::new("/dev/kgsl-3d0").exists()
}

/// `meta.json` of a driver package. Without a `name` it is no driver.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct DriverMetadata {
    pub name: Option<String>,
    pub description: Option<String>,
    pub author: Option<String>,
    pub vendor: Option<String>,
    pub version: Option<String>,
    pub min_api: i32,
    /// File name in the package.
    pub library_name: Option<String>,
}

impl DriverMetadata {
    const MAX_SIZE: u64 = 500_000;

    /// What comes before a damaged or missing entry counts, as in the C++ app.
    pub fn parse(json: &[u8]) -> Self {
        let mut data = Self::default();
        let json = json.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(json);
        // Whatever follows the object does not matter.
        let first = serde_json::Deserializer::from_slice(json).into_iter::<Value>().next();
        if let Some(Ok(json)) = first {
            data.fill(&json);
        }
        data
    }
    fn fill(&mut self, json: &Value) -> Option<()> {
        let text = |key: &str| match json.get(key)? {
            Value::String(text) => Some(text.clone()),
            other => Some(other.to_string()),
        };
        self.name = Some(text("name")?);
        self.description = Some(text("description")?);
        self.author = Some(text("author")?);
        self.vendor = Some(text("vendor")?);
        self.version = Some(text("driverVersion")?);
        self.min_api = match json.get("minApi")? {
            Value::String(text) => text.trim().parse::<f64>().ok()?,
            other => other.as_f64()?,
        } as i32;
        self.library_name = Some(text("libraryName")?);
        Some(())
    }
    fn read(from: impl Read) -> io::Result<Self> {
        let mut json = Vec::new();
        from.take(Self::MAX_SIZE + 1).read_to_end(&mut json)?;
        Ok(if json.len() as u64 > Self::MAX_SIZE { Self::default() } else { Self::parse(&json) })
    }
    /// Empty if the file cannot be read.
    pub fn from_file(path: &Path) -> Self {
        File::open(path).and_then(Self::read).unwrap_or_default()
    }
    /// Of the first JSON file in a package. Empty for a file that is no package.
    fn from_package(package: &Path, read: PackageReader) -> Self {
        let mut data = Self::default();
        let result = read(package, &mut |name, content| {
            let is_it = !name.ends_with('/') && name.to_lowercase().contains(".json");
            if is_it {
                data = Self::read(content)?;
            }
            Ok(!is_it)
        });
        if let Err(error) = result {
            log::warn!(target: LOG, "{}: {error}", package.display());
        }
        data
    }

    /// Where the library is in `folder`. A name that leads out of there is none.
    fn library_in(&self, folder: &Path) -> Option<PathBuf> {
        let name = Path::new(self.library_name.as_deref()?);
        let mut parts = name.components();
        matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None)).then(|| folder.join(name))
    }
}

/// Goes through the entries of a zip file in order, with their names and contents, until the visitor says `false`. Names
/// of folders end with `/`.
type PackageReader = fn(&Path, &mut dyn FnMut(&str, &mut dyn Read) -> io::Result<bool>) -> io::Result<()>;

fn read_zip(package: &Path, visit: &mut dyn FnMut(&str, &mut dyn Read) -> io::Result<bool>) -> io::Result<()> {
    let mut zip = zip::ZipArchive::new(BufReader::new(File::open(package)?))?;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index)?;
        let name = entry.name().to_owned();
        if !visit(&name, &mut entry)? {
            break;
        }
    }
    Ok(())
}

/// In the list of drivers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriverEntry {
    BuiltIn,
    System,
    Package(PathBuf),
}

/// In the installation folder: the system's driver was chosen. Without it, and without a driver installed there, the one
/// the app comes with is used.
const SYSTEM_DRIVER_FILE: &str = "use_system_driver";

/// The drivers there are, and the one that is installed. After [`Self::install`] comes [`Self::choose`] again.
pub struct DriverStore {
    /// `filesDir` of the app.
    files_dir: PathBuf,
    /// `gpu_drivers` in the user's folder: the packages, which go with the user's data.
    packages: PathBuf,
    native_library_dir: PathBuf,
    /// The driver the app was built with, for whatever device.
    packaged: Option<DriverMetadata>,
    api_level: i32,
    supported: bool,
    read: PackageReader,
}

impl DriverStore {
    /// `packaged` is `gpu_driver/meta.json` of the app's assets, in a build that comes with a driver. `api_level` is
    /// `Build.VERSION.SDK_INT`.
    pub fn new(
        files_dir: PathBuf,
        packages: PathBuf,
        native_library_dir: PathBuf,
        packaged: Option<&[u8]>,
        api_level: i32,
    ) -> Self {
        let packaged =
            packaged.map(DriverMetadata::parse).filter(|data| data.name.is_some() && data.library_name.is_some());
        let supported = supports_custom_drivers(api_level) && is_adreno();
        Self { files_dir, packages, native_library_dir, packaged, api_level, supported, read: read_zip }
    }

    fn installation(&self) -> PathBuf {
        self.files_dir.join("gpu_driver")
    }
    /// The driver the user installed, without a name if there is none.
    pub fn installed(&self) -> DriverMetadata {
        DriverMetadata::from_file(&self.installation().join("meta.json"))
    }
    /// The one the app was built with, for the licences.
    pub fn packaged(&self) -> Option<&DriverMetadata> {
        self.packaged.as_ref()
    }
    /// That driver, if it is for this device.
    pub fn built_in(&self) -> Option<&DriverMetadata> {
        self.packaged.as_ref().filter(|data| {
            let is_there = || data.library_in(&self.native_library_dir).is_some_and(|path| path.is_file());
            data.min_api <= self.api_level && self.supported && is_there()
        })
    }

    /// [`choose_driver`] with what is installed.
    pub fn choose(&self, build: &str) -> io::Result<DriverChoice> {
        self.make_folders()?;
        // Profiling builds take a driver package left for them, so that driver builds can be tried without going through
        // the driver manager.
        if PROFILING && let Some(folder) = diagnostics::files_dir() {
            self.install_test_driver(&folder.join("test_driver.zip"));
        }
        let (custom, built_in) = self.candidates();
        Ok(choose_driver(custom, built_in, &self.files_dir, build))
    }
    fn candidates(&self) -> (Option<PathBuf>, Option<PathBuf>) {
        let installed = self.installed();
        if installed.name.is_some() {
            // One without a library, or with a bad name, opens as little as in the C++: the system's is used.
            return (installed.library_in(&self.installation()), None);
        }
        if self.installation().join(SYSTEM_DRIVER_FILE).exists() {
            return (None, None);
        }
        (None, self.built_in().and_then(|data| data.library_in(&self.native_library_dir)))
    }
    fn make_folders(&self) -> io::Result<()> {
        fs::create_dir_all(self.installation())?;
        fs::create_dir_all(&self.packages)
    }

    /// The default first, then the system's driver, which has no name, then the packages, by name from Z to A.
    pub fn list(&self) -> Vec<(DriverEntry, DriverMetadata)> {
        let files = fs::read_dir(&self.packages).into_iter().flatten().flatten().map(|entry| entry.path());
        let mut packages: Vec<_> = files
            .filter(|path| path.is_file())
            .map(|path| (DriverMetadata::from_package(&path, self.read), path))
            .filter(|(data, _)| data.name.is_some())
            .collect();
        packages.sort_by(|(a, _), (b, _)| b.name.cmp(&a.name));
        let built_in = self.built_in().map(|data| (DriverEntry::BuiltIn, data.clone()));
        let system = (DriverEntry::System, DriverMetadata::default());
        let packages = packages.into_iter().map(|(data, path)| (DriverEntry::Package(path), data));
        built_in.into_iter().chain([system]).chain(packages).collect()
    }

    /// The driver that is used; without a name it is the system's.
    pub fn current(&self, choice: &DriverChoice) -> DriverMetadata {
        match choice {
            DriverChoice::BuiltIn(_) => self.packaged.clone().unwrap_or_default(),
            _ => self.installed(),
        }
    }
    /// Whether this entry of [`Self::list`] is the one that is used. The app can come with a driver whose package was also
    /// installed: the two have the same metadata.
    pub fn is_current(&self, (entry, data): &(DriverEntry, DriverMetadata), choice: &DriverChoice) -> bool {
        matches!(choice, DriverChoice::BuiltIn(_)) == (*entry == DriverEntry::BuiltIn) && *data == self.current(choice)
    }

    /// Goes back to the default: the driver the app comes with, if it works here, or the system's.
    pub fn install_default(&self) -> io::Result<()> {
        remove_folder(&self.installation())?;
        self.make_folders()
    }
    /// `false` if a package is no driver, and the default is installed then.
    pub fn install(&self, entry: &DriverEntry) -> io::Result<bool> {
        // In the event that the driver is bad.
        self.install_default()?;
        match entry {
            DriverEntry::BuiltIn => self.forget_trial()?,
            DriverEntry::System => _ = File::create(self.installation().join(SYSTEM_DRIVER_FILE))?,
            DriverEntry::Package(package) => {
                if DriverMetadata::from_package(package, self.read).name.is_none() {
                    // Not one that is somewhere else than with the packages.
                    if package.starts_with(&self.packages) {
                        fs::remove_file(package)?;
                    }
                    return Ok(false);
                }
                if let Err(error) = self.unpack(package) {
                    self.install_default()?;
                    return Err(error);
                }
            }
        }
        Ok(true)
    }
    /// The default was asked for: a driver that did not work gets another trial.
    fn forget_trial(&self) -> io::Result<()> {
        match fs::remove_file(self.files_dir.join(TRIAL_FILE)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
    fn unpack(&self, package: &Path) -> io::Result<()> {
        let folder = self.installation();
        (self.read)(package, &mut |name, content| {
            let parts = Path::new(name).components();
            // Nothing in a package may be written outside the folder.
            if !parts.clone().all(|part| matches!(part, Component::Normal(_) | Component::CurDir)) {
                return Err(io::Error::other(format!("{name} leads out of the package")));
            }
            let path = folder.join(name);
            if name.ends_with('/') {
                fs::create_dir_all(path)?;
            } else {
                fs::create_dir_all(path.parent().unwrap_or(&folder))?;
                io::copy(content, &mut File::create(path)?)?;
            }
            Ok(true)
        })
    }

    /// Puts a package the user picked with the others. `None` if it is no driver, or not for this version of Android.
    pub fn add_package(&self, package: &Path) -> io::Result<Option<PathBuf>> {
        self.make_folders()?;
        let data = DriverMetadata::from_package(package, self.read);
        if data.name.is_none() || data.min_api > self.api_level {
            return Ok(None);
        }
        let name = package.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let copy = self.packages.join(name);
        // It may be there already, also by another path: a copy onto itself would empty it.
        let is_same = matches!((copy.canonicalize(), package.canonicalize()), (Ok(a), Ok(b)) if a == b);
        if !is_same {
            fs::copy(package, &copy)?;
        }
        Ok(Some(copy))
    }

    /// `test_driver.zip` from the app's folder on the shared storage (where adb can put it) takes the place of the current
    /// driver, once: the file is removed afterwards. An empty file goes back to the system's driver, one that is no
    /// package to the driver the app comes with, which gets another trial.
    fn install_test_driver(&self, zip: &Path) {
        let Some(size) = fs::metadata(zip).ok().filter(|data| data.is_file()).map(|data| data.len()) else { return };
        let install = || {
            self.install_default()?;
            self.forget_trial()?;
            if size > 0 { self.unpack(zip) } else { self.install(&DriverEntry::System).map(|_| ()) }
        };
        match install() {
            Ok(()) => log::info!(target: LOG, "Test driver of {size} bytes installed"),
            Err(error) => log::error!(target: LOG, "Test driver {} not installed: {error}", zip.display()),
        }
        if let Err(error) = fs::remove_file(zip) {
            log::error!(target: LOG, "Test driver {} stays: {error}", zip.display());
        }
    }
}

/// adrenotools needs Android 9.
fn supports_custom_drivers(api_level: i32) -> bool {
    cfg!(target_arch = "aarch64") && api_level >= 28
}

fn remove_folder(folder: &Path) -> io::Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::surfaces::tests::Folder;

    const META: &str = r#"{"schemaVersion": 1, "name": "Turnip A", "description": "d", "author": "x", "vendor": "Mesa",
        "driverVersion": "Vulkan 1.3", "minApi": 28, "libraryName": "vulkan.a.so"}"#;

    /// Stands in for a zip file: a line for each entry, with its name and its content.
    fn read_lines(package: &Path, visit: &mut dyn FnMut(&str, &mut dyn Read) -> io::Result<bool>) -> io::Result<()> {
        for line in fs::read_to_string(package)?.lines() {
            let (name, content) = line.split_once('|').ok_or(io::ErrorKind::InvalidData)?;
            if !visit(name, &mut content.as_bytes())? {
                break;
            }
        }
        Ok(())
    }
    fn meta(name: &str) -> String {
        META.replace("Turnip A", name).replace('\n', " ")
    }

    struct Rig {
        folder: Folder,
        store: DriverStore,
    }
    impl Rig {
        fn new(name: &str) -> Self {
            let folder = Folder::new(name);
            let place = |name| folder.0.join(name);
            let mut store = DriverStore::new(
                place("files"),
                place("packages"),
                place("lib"),
                Some(meta("Own").replace("vulkan.a", "vulkan.own").as_bytes()),
                30,
            );
            store.read = read_lines;
            store.supported = true;
            fs::create_dir_all(place("lib")).unwrap();
            fs::write(place("lib").join("vulkan.own.so"), "").unwrap();
            store.make_folders().unwrap();
            Self { folder, store }
        }
        fn package(&self, name: &str, lines: &str) -> PathBuf {
            let path = self.folder.0.join(name);
            fs::write(&path, lines).unwrap();
            path
        }
        /// What would be tried: the user's driver or the app's, by file name.
        fn candidates(&self) -> [Option<String>; 2] {
            let (custom, built_in) = self.store.candidates();
            [custom, built_in].map(|path| Some(path?.file_name()?.to_str()?.to_owned()))
        }
    }
    fn own() -> [Option<String>; 2] {
        [None, Some("vulkan.own.so".into())]
    }

    #[test]
    fn metadata() {
        let data = DriverMetadata::parse(META.as_bytes());
        assert_eq!((data.name.as_deref(), data.min_api), (Some("Turnip A"), 28));
        assert_eq!((data.version.as_deref(), data.library_name.as_deref()), (Some("Vulkan 1.3"), Some("vulkan.a.so")));
        assert_eq!(DriverMetadata::parse(format!("\u{FEFF}{META} and more").as_bytes()), data);
        assert_eq!(DriverMetadata::parse(META.replace("28", "\"28\"").as_bytes()), data);
        let numbers = DriverMetadata::parse(META.replace("\"Vulkan 1.3\"", "24").as_bytes());
        assert_eq!(numbers.version.as_deref(), Some("24"));
        // What comes before the fault counts.
        let part = DriverMetadata::parse(META.replace("minApi", "min").as_bytes());
        assert_eq!((part.version.as_deref(), part.min_api, part.library_name), (Some("Vulkan 1.3"), 0, None));
        for bad in ["", "{", "[]", "\"name\"", "{\"names\": 1}"] {
            assert_eq!(DriverMetadata::parse(bad.as_bytes()), DriverMetadata::default(), "{bad}");
        }
        let long = format!("{META}{}", " ".repeat(500_001));
        assert_eq!(DriverMetadata::read(long.as_bytes()).unwrap(), DriverMetadata::default());
    }

    #[test]
    fn a_zip_file_is_a_package() {
        let mut rig = Rig::new("zip");
        rig.store.read = read_zip;
        let path = rig.folder.0.join("a.zip");
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        for (name, content) in [("libs/", None), ("libs/vulkan.b.so", Some("b")), ("vulkan.a.so", Some("driver"))] {
            match content {
                None => zip.add_directory(name, zip::write::SimpleFileOptions::default()).unwrap(),
                Some(content) => {
                    zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
                    zip.write_all(content.as_bytes()).unwrap();
                }
            }
        }
        zip.start_file("meta.json", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(META.as_bytes()).unwrap();
        zip.finish().unwrap();

        let package = rig.store.add_package(&path).unwrap().unwrap();
        rig.store.install(&DriverEntry::Package(package)).unwrap();
        assert_eq!(rig.candidates(), [Some("vulkan.a.so".into()), None]);
        assert_eq!(fs::read(rig.store.installation().join("vulkan.a.so")).unwrap(), b"driver");
        assert_eq!(fs::read(rig.store.installation().join("libs/vulkan.b.so")).unwrap(), b"b");
        // No package at all.
        fs::write(&path, "text").unwrap();
        assert_eq!(rig.store.add_package(&path).unwrap(), None);
    }

    #[test]
    fn a_library_stays_in_its_folder() {
        let at = |name: &str| {
            let data = DriverMetadata { library_name: Some(name.into()), ..Default::default() };
            data.library_in(Path::new("f")).is_some()
        };
        assert!(at("vulkan.so"));
        for bad in ["", "..", "../vulkan.so", "/system/vulkan.so", "a/vulkan.so"] {
            assert!(!at(bad), "{bad}");
        }
    }

    #[test]
    fn trial_of_the_built_in_driver() {
        let folder = Folder::new("trial");
        let trial = folder.0.join(TRIAL_FILE);
        let noted = || fs::read_to_string(&trial).unwrap();
        let own = PathBuf::from("own.so");
        let is_own = DriverChoice::BuiltIn(own.clone());
        let run = |build: &str, open: &dyn Fn(bool) -> bool| {
            choose(None, Some(own.clone()), &folder.0, build, |path, prove| {
                assert_eq!(path, own);
                open(prove)
            })
        };
        let not_tried = |_| panic!("the driver was touched");

        let first = run("1 a", &|prove| {
            assert_eq!(noted(), "running 1 a", "noted before the driver is touched");
            prove
        });
        assert_eq!((first, &*noted()), (is_own.clone(), "works 1 a"));
        // It is known now, and only has to open.
        assert_eq!(run("1 a", &|prove| !prove), is_own);
        assert_eq!(run("1 a", &|_| false), DriverChoice::System);
        assert_eq!(noted(), "works 1 a");

        // Another version of the app or of the system is another trial.
        assert_eq!(run("1 b", &|prove| !prove), DriverChoice::System);
        assert_eq!(noted(), "fails 1 b");
        assert_eq!(run("1 b", &not_tried), DriverChoice::System);
        assert_eq!(run("2 b", &|prove| prove), is_own);
        // `1` is not the start of `12`.
        fs::write(&trial, "fails 12").unwrap();
        assert_eq!(run("1", &|prove| prove), is_own);

        // The app did not survive it.
        let died = std::panic::catch_unwind(|| run("3 b", &|_| panic!("a crash in the driver")));
        assert!(died.is_err());
        assert_eq!(noted(), "running 3 b");
        assert_eq!(run("3 b", &not_tried), DriverChoice::System);

        // Without a note it is too dangerous.
        let nowhere = folder.0.join("not/there");
        assert_eq!(choose(None, Some(own.clone()), &nowhere, "4", |_, _| not_tried(true)), DriverChoice::System);
    }

    #[test]
    fn the_users_driver_comes_first() {
        let folder = Folder::new("order");
        let custom = folder.0.join("custom.so");
        let run = || choose(Some(custom.clone()), Some("own.so".into()), &folder.0, "1", |_, _| panic!("not asked"));
        assert_eq!(run(), DriverChoice::System, "not the app's own");
        fs::write(&custom, "").unwrap();
        assert_eq!(run(), DriverChoice::Custom(custom.clone()));
        assert_eq!(choose(None, None, &folder.0, "1", |_, _| panic!("not asked")), DriverChoice::System);
        assert!(!folder.0.join(TRIAL_FILE).exists());
    }

    #[test]
    fn install_and_go_back() {
        let rig = Rig::new("install");
        let store = &rig.store;
        assert_eq!(rig.candidates(), own());

        let package = rig.package("a.zip", &format!("sub/|\nsub/x.txt|1\nmeta.json|{}\nvulkan.a.so|code\n", meta("A")));
        let package = store.add_package(&package).unwrap().unwrap();
        assert!(store.install(&DriverEntry::Package(package.clone())).unwrap());
        // Added again from where it is, by another path.
        let size = fs::metadata(&package).unwrap().len();
        let detour = store.packages.join("../packages/a.zip");
        assert!(store.add_package(&detour).unwrap().is_some());
        assert!(size > 0 && fs::metadata(&package).unwrap().len() == size);
        assert_eq!(rig.candidates(), [Some("vulkan.a.so".into()), None]);
        assert_eq!(fs::read(store.installation().join("vulkan.a.so")).unwrap(), b"code");
        assert_eq!(fs::read(store.installation().join("sub/x.txt")).unwrap(), b"1");

        assert!(store.install(&DriverEntry::System).unwrap());
        assert_eq!(rig.candidates(), [None, None]);
        assert!(!store.installation().join("vulkan.a.so").exists());

        let trial = store.files_dir.join(TRIAL_FILE);
        fs::write(&trial, "fails 1").unwrap();
        store.install_default().unwrap();
        assert_eq!(rig.candidates(), own());
        assert!(trial.exists());
        assert!(store.install(&DriverEntry::BuiltIn).unwrap());
        assert!(!trial.exists(), "it gets another trial");
    }

    #[test]
    fn bad_packages() {
        let rig = Rig::new("bad");
        let store = &rig.store;
        let none = |lines: &str| store.add_package(&rig.package("x.zip", lines)).unwrap().is_none();
        assert!(none("vulkan.so|code\n") && none("not a package\n") && none("meta.json|{}\n"));
        assert!(none(&format!("meta.json|{}\n", meta("New").replace("28", "31"))), "for a newer Android");
        assert_eq!(fs::read_dir(&store.packages).unwrap().count(), 0);

        // One that is damaged goes, one from elsewhere stays.
        let inside = store.packages.join("bad.zip");
        let outside = rig.package("bad.zip", "vulkan.so|code\n");
        fs::copy(&outside, &inside).unwrap();
        assert!(!store.install(&DriverEntry::Package(inside.clone())).unwrap());
        assert!(!store.install(&DriverEntry::Package(outside.clone())).unwrap());
        assert!(!inside.exists() && outside.exists());

        for name in ["../evil", "/evil", "a/../../evil"] {
            let evil = rig.package("evil.zip", &format!("meta.json|{}\n{name}|x\n", meta("Evil")));
            assert!(store.install(&DriverEntry::Package(evil)).is_err(), "{name}");
            assert_eq!(rig.candidates(), own(), "the default is back");
            assert!(!store.files_dir.join("evil").exists() && !rig.folder.0.join("evil").exists());
        }
    }

    #[test]
    fn the_list() {
        let rig = Rig::new("list");
        let store = &rig.store;
        for name in ["A", "C", "B"] {
            rig.package(&format!("packages/{name}.zip"), &format!("x/|\nx/Meta.JSON|{}\n", meta(name)));
        }
        rig.package("packages/readme.txt", "no driver");
        let list = store.list();
        let names: Vec<_> = list.iter().map(|(_, data)| data.name.as_deref().unwrap_or("-")).collect();
        assert_eq!(names, ["Own", "-", "C", "B", "A"]);
        assert_eq!((&list[0].0, &list[1].0), (&DriverEntry::BuiltIn, &DriverEntry::System));

        let current = |choice: DriverChoice| -> Vec<_> {
            list.iter().filter(|entry| store.is_current(entry, &choice)).map(|(entry, _)| entry.clone()).collect()
        };
        assert_eq!(current(DriverChoice::BuiltIn("own.so".into())), [DriverEntry::BuiltIn]);
        assert_eq!(current(DriverChoice::System), [DriverEntry::System]);
        let lines = format!("meta.json|{}\n", meta("B"));
        store.install(&DriverEntry::Package(rig.package("b.zip", &lines))).unwrap();
        assert_eq!(current(DriverChoice::Custom("b.so".into())), [DriverEntry::Package(store.packages.join("B.zip"))]);
    }

    #[test]
    fn built_in_only_where_it_can_work() {
        let mut rig = Rig::new("built-in");
        assert!(rig.store.built_in().is_some());
        rig.store.api_level = 27;
        assert!(rig.store.built_in().is_none() && rig.store.packaged().is_some());
        rig.store.api_level = 28;
        rig.store.supported = false;
        assert!(rig.store.built_in().is_none(), "another GPU");
        rig.store.supported = true;
        fs::remove_file(rig.store.native_library_dir.join("vulkan.own.so")).unwrap();
        assert!(rig.store.built_in().is_none());
        assert_eq!(supports_custom_drivers(28), cfg!(target_arch = "aarch64"));
        assert!(!supports_custom_drivers(27));
    }

    #[test]
    fn test_driver() {
        let rig = Rig::new("test-driver");
        let trial = rig.store.files_dir.join(TRIAL_FILE);
        for (lines, expected) in [
            (format!("meta.json|{}\n", meta("T")), [Some("vulkan.a.so".to_owned()), None]),
            (String::new(), [None, None]),
            ("not a package".into(), own()),
        ] {
            fs::write(&trial, "fails 1").unwrap();
            let zip = rig.package("test_driver.zip", &lines);
            rig.store.install_test_driver(&zip);
            assert_eq!(rig.candidates(), expected, "{lines}");
            assert!(!zip.exists() && !trial.exists());
        }
        // Without a file everything stays.
        fs::write(&trial, "fails 1").unwrap();
        let zip = rig.folder.0.join("test_driver.zip");
        rig.store.install_test_driver(&zip);
        assert!(trial.exists());
        // A folder of that name is none, and could not be removed: the driver would be lost at each start.
        fs::create_dir(&zip).unwrap();
        rig.store.install_test_driver(&zip);
        assert!(trial.exists());
    }

    /// The system's own library passes for a driver that was silently replaced, or there is no Vulkan at all.
    #[test]
    fn another_driver_does_not_prove_itself() {
        let name = if cfg!(windows) { "vulkan-1.dll" } else { "libvulkan.so.1" };
        // SAFETY: the system's Vulkan library.
        let Ok(library) = (unsafe { Library::new(name) }) else {
            return eprintln!("not tested, there is no Vulkan here");
        };
        assert!(!proves_itself(Path::new("turnip.so"), &Arc::new(library)));
    }

    #[test]
    fn nothing_opens_without_the_tools() {
        let folder = Path::new("not-there");
        assert!(open_driver(&DriverChoice::System, folder).is_none());
        for choice in [DriverChoice::System, DriverChoice::Custom("not-there/a.so".into())] {
            assert!(open_driver(&choice, folder).is_none());
            assert!(open_driver_redirected(&choice, folder, Some(folder)).is_none());
        }
        let state = Folder::new("no-tools");
        assert_eq!(choose_driver(None, Some("not-there/a.so".into()), &state.0, "1"), DriverChoice::System);
        assert_eq!(fs::read_to_string(state.0.join(TRIAL_FILE)).unwrap(), "fails 1");
    }
}
