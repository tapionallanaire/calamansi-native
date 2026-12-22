// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-pipelines`: the driver's pipeline cache and its files, one for each title and driver.
//!
//! A file is named by the hash of the driver's identity and headed by that identity in full: what the driver says of
//! itself (ids, version, pipeline cache UUID, name, build info) and the size and content hash of the library that builds
//! the pipelines. It must match in full for the file to be taken, so that two drivers that give the same version (or the
//! same UUID) never get each other's data, and a change of driver does not delete the other driver's cache.

use crate::device::Device;
use crate::scheduler::fatal;
use ash::vk;
use bytemuck::{Pod, Zeroable};
use cal3ds_common::files::{self, HostFile, OpenMode, UserDirs, UserPath};
use cal3ds_common::math::hash64;
use parking_lot::Mutex;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// What heads a file. The identity of the driver follows, then the driver's own data.
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
struct Header {
    magic: [u8; 8],
    /// Seconds since 1970: when the file was last written or loaded, which tells the drivers in use from those that are
    /// not. Loaded counts: a driver whose pipelines are all stored does not write its file again, and by the time of
    /// writing alone the driver used every day had the oldest file (the app's own driver lost its cache to five others
    /// tried after it).
    used_at: u64,
    identity_size: u32,
    reserved: u32,
}
const MAGIC: [u8; 8] = *b"AZDRVPC1";
/// Files that a title keeps, one for each driver, those used last: switching between several drivers keeps each one's
/// pipelines, and a driver tried once, or the version of a driver before its update, does not stay on the disk for good.
const MOST_FILES: usize = 6;
/// A file not used for this long goes whatever the count.
const KEPT: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// The time of use is renewed in a file that is loaded when it is older than this.
const USE_STEP: Duration = Duration::from_secs(60 * 60);

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs())
}
impl Header {
    /// `None` if the file is not of this form: one from before the files were kept for each driver.
    fn read(file: &[u8]) -> Option<Self> {
        let header: Self = bytemuck::pod_read_unaligned(file.get(..size_of::<Self>())?);
        (header.magic == MAGIC).then_some(header)
    }
}
/// The identity, and the driver's data.
fn split(file: &[u8]) -> Option<(&[u8], &[u8])> {
    let header = Header::read(file)?;
    file[size_of::<Header>()..].split_at_checked(header.identity_size as usize)
}

/// What the files of one driver are known by.
#[derive(Clone, Debug)]
struct Driver {
    vendor: u32,
    device: u32,
    uuid: [u8; vk::UUID_SIZE],
    identity: String,
}
impl Driver {
    fn new(device: &Device) -> Self {
        let features = &device.features;
        let start = Instant::now();
        // For a driver loaded in place of the system's that is the driver's own file, otherwise the vendor's driver or the
        // loader.
        let library = library::fingerprint(device.raw.fp_v1_0().create_graphics_pipelines as *const _);
        let (path, library) = library.map_or((None, String::new()), |(path, library)| (Some(path), library));
        let uuid: String = features.pipeline_cache_uuid.iter().map(|byte| format!("{byte:02x}")).collect();
        let identity = format!(
            "vendor {:08X}, device {:08X}, driver id {}, version {:08X}, pipeline cache UUID {uuid}, name {:?}, info \
             {:?}{}{library}",
            features.vendor,
            features.device,
            features.driver.as_raw(),
            features.driver_version,
            features.driver_name,
            features.driver_info,
            if library.is_empty() { "" } else { ", " },
        );
        let driver =
            Self { vendor: features.vendor, device: features.device, uuid: features.pipeline_cache_uuid, identity };
        log::info!(
            target: "Render.Vulkan",
            "The driver's pipeline caches are kept as {:016X}: {} ({}, {:.1} ms)",
            driver.key(),
            driver.identity,
            path.as_deref().unwrap_or("the driver's library not found"),
            start.elapsed().as_secs_f64() * 1000.0
        );
        driver
    }
    fn key(&self) -> u64 {
        hash64(self.identity.as_bytes())
    }
    fn file(&self, title: u64) -> String {
        format!("{title:016X}-{:X}{:X}-{:016X}.bin", self.vendor, self.device, self.key())
    }
    /// From before the files were kept for each driver.
    fn legacy_file(&self, title: u64) -> String {
        format!("{title:016X}-{:X}{:X}.bin", self.vendor, self.device)
    }
    /// Whether the driver may be given this data.
    fn validate(&self, data: &[u8]) -> Result<(), String> {
        // VkPipelineCacheHeaderVersionOne.
        #[derive(Clone, Copy, Pod, Zeroable)]
        #[repr(C)]
        struct One {
            size: u32,
            version: i32,
            vendor: u32,
            device: u32,
            uuid: [u8; vk::UUID_SIZE],
        }
        let header: One =
            data.get(..size_of::<One>()).map(bytemuck::pod_read_unaligned).ok_or("it is shorter than its header")?;
        if (header.size as usize) < size_of::<One>() {
            return Err(format!("the length of its header is {}", header.size));
        }
        if header.version != vk::PipelineCacheHeaderVersion::ONE.as_raw() {
            return Err(format!("the version of its header is {}", header.version));
        }
        if (header.vendor, header.device) != (self.vendor, self.device) {
            return Err(format!(
                "it is of device {:X}:{:X}, not {:X}:{:X}",
                header.vendor, header.device, self.vendor, self.device
            ));
        }
        if header.uuid != self.uuid {
            return Err("it is of another UUID".into());
        }
        Ok(())
    }
}

/// The files of a folder.
struct Store {
    folder: PathBuf,
    driver: Driver,
}
impl Store {
    fn write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        let identity = self.driver.identity.as_bytes();
        let header = Header { magic: MAGIC, used_at: now(), identity_size: identity.len() as u32, reserved: 0 };
        // Being killed while writing does not leave half a cache behind.
        files::replace_file(path, |file| {
            file.write_all(bytemuck::bytes_of(&header))?;
            file.write_all(identity)?;
            file.write_all(data)
        })
    }
    /// The driver's data for a title, if there is any that it can take.
    fn load(&self, title: u64) -> Option<Vec<u8>> {
        let path = self.folder.join(self.driver.file(title));
        let read = |path: &Path| {
            let failed =
                |error: &io::Error| log::error!(target: "Render.Vulkan", "Error reading pipeline cache: {error}");
            files::read(path).inspect_err(failed).ok()
        };
        if files::exists(&path) {
            let file = read(&path)?;
            let split = split(&file);
            let Some((_, data)) = split.filter(|(identity, _)| *identity == self.driver.identity.as_bytes()) else {
                // Only a clash of the names' hashes comes here: the file is another driver's, and is not given to this one.
                // It is written over at the next store.
                let whose = split.map_or("no identity".into(), |(identity, _)| String::from_utf8_lossy(identity));
                log::warn!(
                    target: "Render.Vulkan",
                    "The pipeline cache file of title_id={title:016X} is for another driver ({whose}): not used"
                );
                return None;
            };
            if let Err(why) = self.driver.validate(data) {
                log::warn!(target: "Render.Vulkan", "Pipeline cache invalid ({why}), removing");
                delete(&path);
                return None;
            }
            // The driver is in use: its file is not one to remove for the others'.
            note_used(&path, &file);
            return Some(data.to_vec());
        }
        // A file from before the caches were kept for each driver is taken by the driver it was made with (as far as the
        // driver's own header tells) and renamed for it. Any other driver leaves it for that one.
        let legacy = self.folder.join(self.driver.legacy_file(title));
        if !files::exists(&legacy) {
            log::info!(target: "Render.Vulkan", "No pipeline cache found for title_id={title:016X} and this driver");
            return None;
        }
        let data = read(&legacy)?;
        if let Err(why) = self.driver.validate(&data) {
            log::info!(
                target: "Render.Vulkan",
                "The pipeline cache of title_id={title:016X} from before the caches were kept per driver is another \
                 driver's ({why}): left for it"
            );
            return None;
        }
        match self.write(&path, &data) {
            Ok(()) => {
                delete(&legacy);
                log::info!(
                    target: "Render.Vulkan",
                    "The pipeline cache of title_id={title:016X} kept for this driver from now on"
                );
            }
            Err(error) => log::error!(target: "Render.Vulkan", "Error during pipeline cache write: {error}"),
        }
        Some(data)
    }
    /// Leaves the title the files of the drivers used last, and of those none that was not used for a month.
    fn prune(&self, title: u64) {
        let own = self.driver.file(title);
        let prefix = format!("{title:016X}-");
        let names = files::list(&self.folder).unwrap_or_default();
        let others =
            names.into_iter().filter(|name| name.starts_with(&prefix) && name.ends_with(".bin") && *name != own);
        let mut others: Vec<_> = others.map(|name| self.folder.join(name)).map(|path| (used_at(&path), path)).collect();
        others.sort_by(|a, b| b.cmp(a));
        let now = now();
        for (index, (used_at, path)) in others.iter().enumerate() {
            // A file of the old naming has no time of use, and goes by the count alone.
            let too_old = *used_at != 0 && now.saturating_sub(*used_at) > KEPT.as_secs();
            if index + 1 >= MOST_FILES || too_old {
                log::info!(
                    target: "Render.Vulkan",
                    "Removing the pipeline cache of a driver not used lately: {}",
                    path.display()
                );
                delete(path);
            }
        }
    }
}
fn delete(path: &Path) {
    if let Err(error) = files::delete(path) {
        log::warn!(target: "Render.Vulkan", "{} is not deleted: {error}", path.display());
    }
}
/// 0 for a file from before the files were kept for each driver.
fn used_at(path: &Path) -> u64 {
    let mut head = [0; size_of::<Header>()];
    let _ = HostFile::open(path, OpenMode::Read).and_then(|mut file| file.read_exact(&mut head));
    Header::read(&head).map_or(0, |header| header.used_at)
}
/// Renews the time of use of a file that was loaded, in place, if it is an hour old or in the future.
fn note_used(path: &Path, file: &[u8]) {
    let now = now();
    let recent = |used_at| now >= used_at && now - used_at < USE_STEP.as_secs();
    if Header::read(file).is_none_or(|header| recent(header.used_at)) {
        return;
    }
    let write = || {
        let mut file = HostFile::open(path, OpenMode::ReadWrite)?;
        file.seek(SeekFrom::Start(std::mem::offset_of!(Header, used_at) as u64))?;
        file.write_all(&now.to_le_bytes())
    };
    if let Err(error) = write() {
        log::warn!(target: "Render.Vulkan", "The time of use of a pipeline cache file was not renewed: {error}");
    }
}

/// The driver's cache of a title. Goes when the last build with it is done.
pub(in crate::pipelines) struct CacheHandle {
    device: Arc<Device>,
    pub handle: vk::PipelineCache,
}
impl CacheHandle {
    fn new(device: &Arc<Device>, data: &[u8]) -> Result<Arc<Self>, vk::Result> {
        let info = vk::PipelineCacheCreateInfo::default().initial_data(data);
        // SAFETY: the data lives through the call and was the driver's own.
        let handle = unsafe { device.raw.create_pipeline_cache(&info, None) }?;
        Ok(Arc::new(Self { device: device.clone(), handle }))
    }
}
impl Drop for CacheHandle {
    fn drop(&mut self) {
        // SAFETY: whoever builds with it keeps it.
        unsafe { self.device.raw.destroy_pipeline_cache(self.handle, None) };
    }
}

struct Stored {
    /// `None` until [`DriverCache::load`]. There is nothing to keep then, and no title to keep it for.
    title: Option<u64>,
    /// How large the driver's data in the file is, as it was loaded or last written. A cache of that size is not written
    /// again.
    size: usize,
}
pub(in crate::pipelines) struct DriverCache {
    device: Arc<Device>,
    /// `None` if nothing is to be kept on disk.
    store: Option<Store>,
    handle: Mutex<Arc<CacheHandle>>,
    /// Held while the file is written.
    stored: Mutex<Stored>,
}
impl DriverCache {
    /// Empty until [`Self::load`].
    pub fn new(device: &Arc<Device>, dirs: &UserDirs, keep: bool) -> Self {
        let handle = CacheHandle::new(device, &[]).unwrap_or_else(|error| fatal("No pipeline cache", error));
        Self {
            device: device.clone(),
            store: keep.then(|| Store { folder: folder(dirs), driver: Driver::new(device) }),
            handle: Mutex::new(handle),
            stored: Mutex::new(Stored { title: None, size: 0 }),
        }
    }
    pub fn handle(&self) -> Arc<CacheHandle> {
        self.handle.lock().clone()
    }
    /// The builds of the title before must be done, or what they still give the driver goes into this title's file.
    pub fn load(&self, title: u64) {
        let mut stored = self.stored.lock();
        // Nothing of this title is stored yet, whatever the title before had.
        *stored = Stored { title: Some(title), size: 0 };
        let data = self.store.as_ref().filter(|store| make_folder(&store.folder)).and_then(|store| store.load(title));
        let data = data.unwrap_or_default();
        if !data.is_empty() {
            let size = data.len() / 1024;
            log::info!(target: "Render.Vulkan", "Loading pipeline cache for title_id={title:016X} with size {size} KB");
        }
        let failed =
            |error: &vk::Result| log::error!(target: "Render.Vulkan", "Failed to create pipeline cache: {error}");
        let made = CacheHandle::new(&self.device, &data).inspect_err(failed);
        stored.size = data.len();
        // An empty one if it does not take the data. The one before if that fails too.
        if let Ok(handle) = made.or_else(|_| CacheHandle::new(&self.device, &[]).inspect_err(failed)) {
            *self.handle.lock() = handle;
        }
    }
    pub fn save(&self) {
        let Some(store) = &self.store else { return };
        let mut stored = self.stored.lock();
        let Some(title) = stored.title else { return };
        let handle = self.handle();
        // SAFETY: the driver sees to it that others use the cache meanwhile.
        let data = match unsafe { self.device.raw.get_pipeline_cache_data(handle.handle) } {
            Ok(data) => data,
            Err(error) => {
                return log::error!(target: "Render.Vulkan", "No data of the driver's pipeline cache: {error}");
            }
        };
        // Megabytes to shared storage, which now and then takes many seconds: not when the file holds it already. This is
        // come by at every load of a save state and every exit, and the cache grows with every pipeline that is new to it.
        if data.len() == stored.size {
            let size = data.len() / 1024;
            log::info!(target: "Render.Vulkan", "The driver's pipeline cache is as stored ({size} KB): not written");
            return;
        }
        let start = Instant::now();
        if let Err(error) = store.write(&store.folder.join(store.driver.file(title)), &data) {
            return log::error!(target: "Render.Vulkan", "Error during pipeline cache write: {error}");
        }
        // A title's first file for this driver: the files of drivers not used lately go.
        if stored.size == 0 {
            store.prune(title);
        }
        log::info!(
            target: "Render.Vulkan",
            "The driver's pipeline cache written: {} KB (the file held {} KB) in {} ms",
            data.len() / 1024,
            stored.size / 1024,
            start.elapsed().as_millis()
        );
        stored.size = data.len();
    }
}

/// Of the driver's caches and the load flags.
pub(in crate::pipelines) fn folder(dirs: &UserDirs) -> PathBuf {
    dirs.path(UserPath::Shader).join("vulkan").join("pipeline")
}
/// Whether it is there now.
pub(in crate::pipelines) fn make_folder(folder: &Path) -> bool {
    let failed = |error: &io::Error| log::error!(target: "Render.Vulkan", "Failed to create directory={}: {error}", folder.display());
    files::create_dir_all(folder).inspect_err(failed).is_ok()
}

mod library {
    use std::ffi::c_void;

    /// Path of the library the function is in, and size and content hash of that. Two builds of a driver that say the same
    /// of themselves still differ here. `None` where it cannot be read. Worked out once for each library.
    #[cfg(not(unix))]
    pub fn fingerprint(_: *const c_void) -> Option<(String, String)> {
        None
    }
    #[cfg(unix)]
    pub fn fingerprint(function: *const c_void) -> Option<(String, String)> {
        use std::ffi::{CStr, c_char, c_int};
        /// `Dl_info`.
        #[repr(C)]
        struct Info {
            file: *const c_char,
            base: *const c_void,
            symbol: *const c_char,
            address: *const c_void,
        }
        unsafe extern "C" {
            fn dladdr(address: *const c_void, info: *mut Info) -> c_int;
        }
        let null = std::ptr::null();
        let mut info = Info { file: std::ptr::null(), base: null, symbol: std::ptr::null(), address: null };
        // SAFETY: it only looks the address up, and writes a struct of this form.
        if unsafe { dladdr(function, &mut info) } == 0 || info.file.is_null() {
            return None;
        }
        // SAFETY: a C string that stays while the library is loaded, which our device sees to.
        let path = unsafe { CStr::from_ptr(info.file) }.to_str().ok()?.to_owned();

        use std::collections::HashMap;
        use std::sync::{LazyLock, Mutex};
        static KNOWN: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);
        let mut known = KNOWN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(known) = known.get(&path) {
            return Some((path, known.clone()));
        }
        // A system path, not one of the user's folders.
        let library = of_file(std::fs::File::open(&path).ok()?).ok()?;
        known.insert(path.clone(), library.clone());
        Some((path, library))
    }
    /// Over the first and the last 8 MiB of a larger file, which the code and its build note are in.
    #[cfg(any(unix, test))]
    pub fn of_file(mut file: impl std::io::Read + std::io::Seek) -> std::io::Result<String> {
        use std::io::{Read, SeekFrom};
        const PART: u64 = 8 << 20;
        let size = file.seek(SeekFrom::End(0))?;
        file.rewind()?;
        let mut content = Vec::new();
        if size <= 2 * PART {
            file.read_to_end(&mut content)?;
        } else {
            (&mut file).take(PART).read_to_end(&mut content)?;
            file.seek(SeekFrom::Start(size - PART))?;
            file.read_to_end(&mut content)?;
        }
        if content.is_empty() {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        Ok(format!("library {size} bytes, content {:016X}", cal3ds_common::math::hash64(&content)))
    }
}
#[cfg(test)]
mod tests;
