//! shader precompile: makes the pipelines a game's run would otherwise make
//! itself, ahead of the run and with the driver it runs on, into the cache
//! file the run reads (pipeline_cache), so there is one cache, not two.
//!
//! what it makes: the pipelines every game draws with, the generic ones
//! (generic_keys) and the fixed ones of transfers, upright screens, depth
//! reads and tone, and the pipelines earlier runs of the game recorded in
//! its keys file, compiled again for this driver. which is all of it after
//! a driver or an app update made the cache of no use.
//!
//! what it can't: the specialized pipeline of a draw no run of the game has
//! seen. its key is the combiner, texture, lighting and alpha registers at
//! the draw, which games set from their code as often as from their model
//! files; reading the model files of ten games for those registers found at
//! most a fifth of the combinations their runs used, and none of the rest of
//! the key, so no guess is made. those still compile on first sight, while
//! the generic pipeline draws in their place. the CPU's vertex programs are
//! not kept compiled between runs at all, the run compiles the recorded
//! ones as it starts (jit.rs).
//!
//! a precompile is current while its manifest, beside the cache, names the
//! same identity: this build's shaders and key layout, the settings that
//! shape the pipelines, and the driver as the caller tells it from files.
//! a run checks the driver Vulkan reports too.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ash::vk;

use super::{pipeline_cache, Hardware, FRAGMENT_CONSTANTS, KEYS_VERSION};
use crate::backend::RendererOptions;
use crate::device::SharedDevice;

/// the manifest's first line, with its version.
const MANIFEST_HEADER: &str = "zakuro shader precompile 1";
/// the biggest manifest read, a few lines.
const MOST_MANIFEST_BYTES: u64 = 1024;
/// how long a run waits for a pipeline before saying how far it got.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// the driver a precompile was made with, as Vulkan tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DriverId {
    pipeline_cache_uuid: [u8; vk::UUID_SIZE],
    driver_version: u32,
    vendor: u32,
    device: u32,
}

/// what the manifest beside a cache says it was precompiled for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Manifest {
    identity: u64,
    driver: DriverId,
    pipelines: usize,
}

/// what a run did.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// the cache was precompiled for this identity and driver already, so
    /// nothing was made.
    pub already: bool,
    /// the pipelines made, generic and fixed ones, and those of keys earlier
    /// runs recorded, of which there were recorded.
    pub pipelines: usize,
    pub recorded: usize,
    pub seconds: f64,
}

/// the settings a precompile runs with: the game's, which shape its
/// pipelines, with the warm-up of the keys file on, so its pipelines are
/// queued, and of vertex programs off, which keeps nothing.
pub fn options(game: RendererOptions) -> RendererOptions {
    RendererOptions { warm_pipelines: true, warm_vertex_programs: false, wait_for_shaders: false, ..game }
}

/// the settings that change the pipelines made or the device they are made
/// on: where vertices are shaded, generic shaders only, the depth format,
/// static blending, frame generation's device features.
fn options_bits(options: RendererOptions) -> u32 {
    let placement = match options.gpu_shaders {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    placement
        | (options.translate_shaders as u32) << 2
        | (options.generic_shaders as u32) << 3
        | (options.float_depth as u32) << 4
        | (options.static_blend as u32) << 5
        | (options.frame_generation as u32) << 6
}

/// this build's shaders and key layout, which a cache made before an app
/// update that changed them has no pipelines of.
fn renderer() -> u64 {
    let shaders = [
        super::SHADE_SPIRV,
        super::VERTEX_SPIRV,
        super::FRAGMENT_SPIRV,
        super::FRAGMENT_DEPTH_SPIRV,
        super::TRANSFER_SPIRV,
        super::DEPTH_SPIRV,
        super::UPRIGHT_SPIRV,
        super::UPRIGHT_IMAGE_SPIRV,
        super::TONE_SPIRV,
    ];
    let mut words: Vec<u64> = shaders.iter().map(|spirv| cityhasher::hash::<u64>(spirv)).collect();
    words.extend([KEYS_VERSION as u64, FRAGMENT_CONSTANTS as u64]);
    hash_words(&words)
}

fn hash_words(words: &[u64]) -> u64 {
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    cityhasher::hash::<u64>(&bytes)
}

/// what a precompile is made for, from a renderer, settings and driver.
fn identity_of(renderer: u64, options: u32, driver: &str) -> u64 {
    hash_words(&[renderer, options as u64, cityhasher::hash::<u64>(driver.as_bytes())])
}

/// what a precompile with the game's settings and the driver named would
/// be made for. driver is whatever tells the driver apart without loading
/// it: a custom driver's file, or the system's build.
pub fn identity(game: RendererOptions, driver: &str) -> u64 {
    identity_of(renderer(), options_bits(game), driver)
}

/// the manifest that goes with a cache file.
fn manifest_path(cache: &Path) -> PathBuf {
    cache.with_extension("precompiled")
}

fn encode(manifest: &Manifest) -> String {
    let uuid: String = manifest.driver.pipeline_cache_uuid.iter().map(|byte| format!("{byte:02x}")).collect();
    let DriverId { driver_version, vendor, device, .. } = manifest.driver;
    format!(
        "{MANIFEST_HEADER}\nidentity {:016x}\ndriver {uuid} {driver_version:08x} {vendor:08x} {device:08x}\npipelines {}\n",
        manifest.identity, manifest.pipelines
    )
}

/// the manifest in bytes, none unless they are one whole, as encode writes.
fn decode(bytes: &[u8]) -> Option<Manifest> {
    let text = std::str::from_utf8(bytes).ok()?.strip_suffix('\n')?;
    let lines: Vec<&str> = text.split('\n').collect();
    let [header, identity, driver, pipelines] = lines.as_slice() else { return None };
    if *header != MANIFEST_HEADER {
        return None;
    }
    // exactly digits hex digits, which from_str_radix alone doesn't hold to (it takes a sign)
    let hex = |text: &str, digits: usize| {
        (text.len() == digits && text.bytes().all(|b| b.is_ascii_hexdigit())).then(|| u64::from_str_radix(text, 16).ok()).flatten()
    };
    let identity = hex(identity.strip_prefix("identity ")?, 16)?;
    let parts: Vec<&str> = driver.strip_prefix("driver ")?.split(' ').collect();
    let [uuid, version, vendor, device] = parts.as_slice() else { return None };
    // all hex digits, so each two bytes are two characters
    if uuid.len() != 2 * vk::UUID_SIZE || !uuid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut pipeline_cache_uuid = [0; vk::UUID_SIZE];
    for (i, byte) in pipeline_cache_uuid.iter_mut().enumerate() {
        *byte = hex(&uuid[2 * i..2 * i + 2], 2)? as u8;
    }
    let word = |text: &str| hex(text, 8).map(|value| value as u32);
    let driver = DriverId { pipeline_cache_uuid, driver_version: word(version)?, vendor: word(vendor)?, device: word(device)? };
    let pipelines = pipelines.strip_prefix("pipelines ").filter(|count| count.bytes().all(|b| b.is_ascii_digit()))?.parse().ok()?;
    Some(Manifest { identity, driver, pipelines })
}

/// the manifest beside a cache, none when there is none or it is no use.
fn read_manifest(cache: &Path) -> Option<Manifest> {
    let path = manifest_path(cache);
    let size = std::fs::metadata(&path).ok()?.len();
    if size > MOST_MANIFEST_BYTES {
        return None;
    }
    decode(&std::fs::read(path).ok()?)
}

/// writes the manifest beside a cache by way of a file of its own, so a run
/// cut short leaves the last whole one or none.
fn write_manifest(cache: &Path, manifest: &Manifest) -> Result<(), String> {
    let path = manifest_path(cache);
    let partial = path.with_extension(format!("{}.partial", std::process::id()));
    let written = std::fs::write(&partial, encode(manifest)).and_then(|()| std::fs::rename(&partial, &path));
    written.map_err(|error| {
        let _ = std::fs::remove_file(&partial);
        format!("could not write {}, {error}", path.display())
    })
}

/// whether the cache at path was precompiled for identity, its cache file
/// there too, which clearing the shader cache takes away.
fn current_at(cache: &Path, identity: u64) -> bool {
    cache.is_file() && read_manifest(cache).is_some_and(|manifest| manifest.identity == identity)
}

/// whether a precompile of the game with the title id given, for its
/// settings and the driver named (see identity), would find nothing to do.
/// reads files, loads no driver.
pub fn current(title: u64, game: RendererOptions, driver: &str) -> bool {
    pipeline_cache(title).is_some_and(|cache| current_at(&cache, identity(game, driver)))
}

/// device, on the library a run would load: the driver CALAMANSI_VK_DRIVER
/// names, or the system's.
pub fn own_device() -> Result<SharedDevice, String> {
    device(crate::instance::entry().map_err(|error| format!("no Vulkan library: {error}"))?)
}

/// a device on the Vulkan library given, made as the game's presenter makes
/// its own, which the game draws with: the surface extensions on the
/// instance and the swapchain on the device, where the library has them.
pub fn device(entry: ash::Entry) -> Result<SharedDevice, String> {
    // SAFETY: a query of the library, with no layer named
    let available = unsafe { entry.enumerate_instance_extension_properties(None) }.unwrap_or_default();
    let has = |name: &std::ffi::CStr| available.iter().any(|e| e.extension_name_as_c_str() == Ok(name));
    let surface = has(ash::khr::surface::NAME);
    #[cfg(target_os = "android")]
    let window = ash::khr::android_surface::NAME;
    #[cfg(windows)]
    let window = ash::khr::win32_surface::NAME;
    #[cfg(not(any(target_os = "android", windows)))]
    let window = ash::khr::surface::NAME;
    let instance_extensions: Vec<_> = if surface && has(window) {
        let mut names = vec![ash::khr::surface::NAME.as_ptr()];
        if window != ash::khr::surface::NAME {
            names.push(window.as_ptr());
        }
        names
    } else {
        Vec::new()
    };
    let device_extensions = if surface { vec![ash::khr::swapchain::NAME.as_ptr()] } else { Vec::new() };
    super::own_device_on(entry, &instance_extensions, &device_extensions)
}

/// precompiles the pipelines of the game with the title id given into its
/// cache, on device, for the game's settings, which the caller has set as
/// options gives them (set_renderer_options), and the driver named as
/// identity takes it. progress gets the pipelines made and their number as
/// they come. stops at cancelled, keeping what was made, and errs then with
/// "Stopped.". the process is the run's alone: it sets the renderer's
/// settings and counts warm-up in process-wide counters.
pub fn run(device: SharedDevice, title: u64, game: RendererOptions, driver: &str, cancelled: &AtomicBool, progress: &mut dyn FnMut(usize, usize)) -> Result<Outcome, String> {
    if crate::backend::renderer_options() != Some(options(game)) {
        return Err("the renderer's settings are not the precompile's (set_renderer_options(precompile::options(game)))".to_owned());
    }
    let cache = pipeline_cache(title).ok_or("there is no folder for caches here (XDG_CACHE_HOME)")?;
    run_at(device, &cache, identity(game, driver), cancelled, progress)
}

fn run_at(device: SharedDevice, cache: &Path, identity: u64, cancelled: &AtomicBool, progress: &mut dyn FnMut(usize, usize)) -> Result<Outcome, String> {
    let started = Instant::now();
    // SAFETY: the physical device came from this instance
    let properties = unsafe { device.instance.get_physical_device_properties(device.physical) };
    let driver = DriverId {
        pipeline_cache_uuid: properties.pipeline_cache_uuid,
        driver_version: properties.driver_version,
        vendor: properties.vendor_id,
        device: properties.device_id,
    };
    if let Some(manifest) = read_manifest(cache).filter(|manifest| cache.is_file() && manifest.identity == identity && manifest.driver == driver) {
        return Ok(Outcome { already: true, pipelines: manifest.pipelines, recorded: 0, seconds: started.elapsed().as_secs_f64() });
    }
    crate::WARM_QUEUED[1].store(0, Ordering::Relaxed);
    let mut hardware = Hardware::with_device(Arc::new(device), false, Some(cache.to_path_buf()))?;
    if !hardware.saves_pipelines() {
        return Err("The game is running. Close it, then precompile its shaders.".to_owned());
    }
    // counted before anything is taken in: the compiler threads are at them already
    let queued = hardware.compiler.outstanding;
    // of them, the keys of earlier runs, those this run's vertex stage draws with
    let recorded = crate::WARM_QUEUED[1].load(Ordering::Relaxed).min(queued);
    let fixed = hardware.make_fixed_pipelines()?;
    let total = queued + fixed;
    progress(fixed, total);
    let mut left = total - fixed;
    while left > 0 && !cancelled.load(Ordering::Relaxed) {
        left = hardware.pipelines_left(PROGRESS_EVERY);
        progress(total - left, total);
    }
    // keeps the cache on disk, what was made of it when cancelled
    drop(hardware);
    if cancelled.load(Ordering::Relaxed) {
        return Err("Stopped.".to_owned());
    }
    write_manifest(cache, &Manifest { identity, driver, pipelines: total })?;
    Ok(Outcome { already: false, pipelines: total, recorded, seconds: started.elapsed().as_secs_f64() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        Manifest {
            identity: 0x0123_4567_89AB_CDEF,
            driver: DriverId { pipeline_cache_uuid: std::array::from_fn(|i| i as u8 * 17), driver_version: 0x8040_0000, vendor: 0x5143, device: 0x4305_0A01 },
            pipelines: 4321,
        }
    }

    /// a folder of the test's own, gone when it ends.
    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Folder {
            let path = std::env::temp_dir().join(format!("zakuro-precompile-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Folder(path)
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_manifest_reads_back_as_written() {
        let manifest = manifest();
        assert_eq!(decode(encode(&manifest).as_bytes()), Some(manifest));
    }

    #[test]
    fn a_cut_or_hostile_manifest_is_none() {
        let good = encode(&manifest());
        for cut in 0..good.len() {
            assert_eq!(decode(&good.as_bytes()[..cut]), None, "cut at {cut}");
        }
        let changed = |from: &str, to: &str| decode(good.replacen(from, to, 1).as_bytes());
        assert_eq!(changed("precompile 1", "precompile 2"), None, "another version");
        assert_eq!(changed("identity 0123", "identity 0x23"), None);
        assert_eq!(changed("identity 0123456789abcdef", "identity 123456789abcdef"), None, "short");
        assert_eq!(changed("pipelines 4321", "pipelines -4321"), None);
        assert_eq!(changed("pipelines 4321", "pipelines 99999999999999999999999"), None, "past usize");
        assert_eq!(changed("pipelines 4321", "pipelines +4321"), None);
        assert_eq!(changed("driver 00", "driver zz"), None);
        assert_eq!(changed("driver 00", "driver 0"), None, "short uuid");
        assert_eq!(changed("driver 00", "driver é"), None, "a two-byte character");
        assert_eq!(changed(" 80400000", "  80400000"), None);
        assert_eq!(decode(format!("{good}extra\n").as_bytes()), None);
        assert_eq!(decode(good.replace('\n', "\r\n").as_bytes()), None);
        assert_eq!(decode(&[0xFF; 64]), None);
        assert_eq!(decode(b""), None);
        let mut seed = 7u32;
        for _ in 0..2000 {
            let bytes: Vec<u8> = (0..(seed % 200)).map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                // mostly the manifest's own characters, to get past the first checks
                b"zakuro shader precompile 1\nidentitydriverpipelines 0123456789abcdef"[(seed >> 8) as usize % 66]
            }).collect();
            let _ = decode(&bytes);
        }
    }

    #[test]
    fn the_identity_follows_the_shaders_the_settings_and_the_driver() {
        let base = identity_of(1, 0, "system:build/1");
        assert_eq!(base, identity_of(1, 0, "system:build/1"));
        assert_ne!(base, identity_of(2, 0, "system:build/1"), "an app update changed the shaders");
        assert_ne!(base, identity_of(1, 0, "system:build/2"), "a system update");
        assert_ne!(base, identity_of(1, 0, "custom:abc"), "a custom driver");
        let options = options(RendererOptions {
            gpu_shaders: None,
            translate_shaders: true,
            cpu_shader_jit: true,
            wait_for_shaders: true,
            generic_shaders: false,
            depth_blits: true,
            float_depth: false,
            static_blend: false,
            pooled_uploads: true,
            upload_size_budget: true,
            threaded_picture_copy: true,
            fast_texture_decode: true,
            async_pack_lookup: true,
            warm_vertex_programs: true,
            warm_pipelines: false,
            shade_ahead: true,
            frame_generation: false,
        });
        assert!(options.warm_pipelines && !options.warm_vertex_programs && !options.wait_for_shaders);
        let bits = options_bits(options);
        // settings that make other pipelines
        for other in [
            RendererOptions { gpu_shaders: Some(true), ..options },
            RendererOptions { gpu_shaders: Some(false), ..options },
            RendererOptions { static_blend: true, ..options },
            RendererOptions { float_depth: true, ..options },
            RendererOptions { generic_shaders: true, ..options },
            RendererOptions { frame_generation: true, ..options },
        ] {
            assert_ne!(options_bits(other), bits);
        }
        // and ones that don't
        for same in [RendererOptions { shade_ahead: false, ..options }, RendererOptions { pooled_uploads: false, ..options }] {
            assert_eq!(options_bits(same), bits);
        }
        assert_eq!(renderer(), renderer());
    }

    #[test]
    fn a_precompile_is_current_with_its_cache_and_identity_only() {
        let folder = Folder::new("current");
        let cache = folder.0.join("0004000000ABCD00.bin");
        assert!(!current_at(&cache, 5));
        write_manifest(&cache, &Manifest { identity: 5, ..manifest() }).unwrap();
        assert!(!current_at(&cache, 5), "the shader cache was cleared");
        std::fs::write(&cache, b"cache").unwrap();
        assert!(current_at(&cache, 5));
        assert!(!current_at(&cache, 6), "another driver or build");
        std::fs::write(manifest_path(&cache), vec![b'a'; MOST_MANIFEST_BYTES as usize + 1]).unwrap();
        assert!(!current_at(&cache, 5));
        let leftovers: Vec<_> = std::fs::read_dir(&folder.0).unwrap().flatten().filter(|e| e.path().to_string_lossy().contains("partial")).collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn only_one_process_writes_a_cache_at_a_time() {
        let folder = Folder::new("lock");
        let cache = folder.0.join("pipelines").join("0004000000ABCD00.bin");
        let first = super::super::lock_kept(&cache).expect("free").expect("this file system locks");
        assert!(super::super::lock_kept(&cache).is_err(), "held");
        drop(first);
        assert!(super::super::lock_kept(&cache).is_ok_and(|lock| lock.is_some()), "let go");
    }

    /// on a real GPU: a run makes the cache and its manifest, a second does
    /// nothing, another identity runs again, and a run while another holds
    /// the cache refuses. the tests' renderer waits for its pipelines, so
    /// what is queued here is made as it is asked for.
    #[test]
    fn a_second_run_does_nothing_until_the_identity_changes() {
        let Ok(device) = super::super::own_device() else { return };
        let folder = Folder::new("run");
        let cache = folder.0.join("0004000000ABCD00.bin");
        let never = AtomicBool::new(false);
        let mut seen = Vec::new();
        let first = run_at(device, &cache, 1, &never, &mut |made, total| seen.push((made, total))).unwrap();
        assert!(!first.already && first.pipelines >= 6, "{first:?}");
        assert_eq!(seen.last(), Some(&(first.pipelines, first.pipelines)));
        assert!(cache.is_file() && current_at(&cache, 1));
        let second = run_at(super::super::own_device().unwrap(), &cache, 1, &never, &mut |_, _| {}).unwrap();
        assert!(second.already, "{second:?}");
        let third = run_at(super::super::own_device().unwrap(), &cache, 2, &never, &mut |_, _| {}).unwrap();
        assert!(!third.already && current_at(&cache, 2) && !current_at(&cache, 1));
        assert_eq!(third.pipelines, first.pipelines, "the same pipelines are counted, made or found in the cache");
        let game = super::super::lock_kept(&cache).unwrap();
        let refused = run_at(super::super::own_device().unwrap(), &cache, 3, &never, &mut |_, _| {});
        assert!(refused.is_err_and(|error| error.contains("running")));
        drop(game);
        let stopped = run_at(super::super::own_device().unwrap(), &cache, 3, &AtomicBool::new(true), &mut |_, _| {});
        assert_eq!(stopped, Err("Stopped.".to_owned()));
        assert!(current_at(&cache, 2), "a stopped run leaves the manifest it found");
    }

    /// a start held for the warm-up reads the count, also after a game that was
    /// closed in the middle of its own: nothing may be left of it, nor fewer.
    #[test]
    fn a_renderer_closed_amid_its_warm_up_leaves_nothing_counted() {
        let Ok(device) = super::super::own_device() else { return };
        let folder = Folder::new("warm");
        let mut hardware = Hardware::with_device(Arc::new(device), false, Some(folder.0.join("0004000000ABCD00.bin"))).unwrap();
        let keys = super::super::generic_keys(false);
        let module = hardware.vertex_module(keys[0].vertex);
        hardware.compiler.warm(keys, 1, |key| super::super::Job::Compile(key, module));
        assert!(crate::WARM_QUEUED[1].load(Ordering::Relaxed) > 0);
        drop(hardware);
        assert_eq!(crate::WARM_LEFT[1].load(Ordering::Relaxed), 0);
    }
}
