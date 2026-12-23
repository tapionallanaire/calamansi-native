// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-codec-packs`: Texture codec (tiled/linear encode and decode) and custom texture packs.
//!
//! Texture packs: finding, decoding on workers, and dumping. `image_interface` reads the pictures.
//!
//! | C++ | Rust |
//! |---|---|
//! | `FindCustomTextures`, `ReadConfig`, `PrepareDumping` | [`TexturePack::load`] |
//! | `CustomTexture`, `Material::LoadFromDisk` | [`Material`], whose images are set once |
//! | `Decode` with its `upload`, `TickFrame` | [`TexturePack::decode`] and an [`UploadQueue`] of the surface cache |

use crate::codec;
use crate::image_interface::{decode_dds, decode_png, encode_png};
use crate::surface::{SurfaceParams, SurfaceType};
use cal3ds_api::Settings;
use cal3ds_common::files::{self, HostFile, OpenMode, UserDirs, UserPath};
use cal3ds_common::host::{ThreadWorker, host_memory};
use cal3ds_common::math::flip_rgba8_texture;
use cal3ds_pica::rasterizer::{LoadProgress, LoadStage};
use log::{debug, error, info, warn};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum CustomFormat {
    Rgba8 = 0,
    Bc1 = 1,
    Bc3 = 2,
    Bc5 = 3,
    Bc7 = 4,
    Astc4 = 5,
    Astc6 = 6,
    Astc8 = 7,
}
impl CustomFormat {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rgba8 => "RGBA8",
            Self::Bc1 => "BC1",
            Self::Bc3 => "BC3",
            Self::Bc5 => "BC5",
            Self::Bc7 => "BC7",
            Self::Astc4 => "ASTC4",
            Self::Astc6 => "ASTC6",
            Self::Astc8 => "ASTC8",
        }
    }
    pub const fn is_compressed(self) -> bool {
        !matches!(self, Self::Rgba8)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomImage {
    pub width: u32,
    pub height: u32,
    pub format: CustomFormat,
    pub levels: Vec<Vec<u8>>,
}
impl CustomImage {
    /// `None` if the file cannot be read or decoded. The log then says why.
    fn read(path: &Path, flip_png: bool) -> Option<Self> {
        let data = files::read(path)
            .inspect_err(|error| error!("Failed to open custom texture: {}: {error}", path.display()))
            .ok()?;
        let image = match FileFormat::of(path.extension()?.to_str()?)? {
            FileFormat::Png => decode_png(&data).map(|(width, height, mut pixels)| {
                if flip_png {
                    flip_rgba8_texture(&mut pixels, width, height);
                }
                Self { width, height, format: CustomFormat::Rgba8, levels: vec![pixels] }
            }),
            FileFormat::Dds | FileFormat::Ktx => decode_dds(&data),
        };
        if image.is_none() {
            error!("Failed to decode custom texture: {}", path.display());
        }
        image
    }
    fn bytes(&self) -> u64 {
        self.levels.iter().map(|level| level.len() as u64).sum()
    }
}

/// Pictures that replace a texture. Images are set once a worker has decoded them.
///
/// Textures that a pack maps to the same files share one material, so that the files are decoded and kept once.
#[derive(Debug)]
pub struct Material {
    /// One of the textures it is for, for the log. What was asked for may have another hash: an upload that has to know it
    /// must keep it itself.
    pub hash: u64,
    /// Empty if the pack has only a normal map for the texture. Such a material cannot be decoded.
    pub colour_file: PathBuf,
    pub normal_file: Option<PathBuf>,
    /// Colour and normal map; `None` inside if decoding failed.
    // ponytail: a colour file that is used with different normal maps is decoded and kept once for each of them. The C++
    // shares it; that needs an `Arc` around each `CustomImage` here.
    pub images: OnceLock<Option<(CustomImage, Option<CustomImage>)>>,
}
impl Material {
    /// Waits if another thread is at it.
    fn load(&self, flip_png: bool) -> Option<&(CustomImage, Option<CustomImage>)> {
        self.images.get_or_init(|| self.read_images(flip_png)).as_ref()
    }
    fn read_images(&self, flip_png: bool) -> Option<(CustomImage, Option<CustomImage>)> {
        if self.colour_file.as_os_str().is_empty() {
            error!("Unable to create material without color texture!");
            return None;
        }
        debug!("Loading Color map {}", self.colour_file.display());
        let colour = CustomImage::read(&self.colour_file, flip_png)?;
        let Some(file) = &self.normal_file else { return Some((colour, None)) };
        debug!("Loading Normal map {}", file.display());
        let normal = CustomImage::read(file, flip_png)?;
        if (normal.width, normal.height) != (colour.width, colour.height) {
            error!(
                "Normal map {} of material with hash {:#016X} has dimensions {}x{} which do not match the color texture \
                 dimensions {}x{}",
                file.display(),
                self.hash,
                normal.width,
                normal.height,
                colour.width,
                colour.height
            );
            return None;
        }
        if normal.format != colour.format {
            error!(
                "Normal map {} is stored with {} format which does not match color format {}",
                file.display(),
                normal.format.name(),
                colour.format.name()
            );
            return None;
        }
        Some((colour, Some(normal)))
    }
    fn is_decoded(&self) -> bool {
        matches!(self.images.get(), Some(Some(_)))
    }
}

/// Uploads that wait for the images of their material, which are decoded on a worker.
///
/// `T` is what the surface cache needs to know for the upload. It has to check that the surface still exists and still
/// holds the texture that was hashed: some frames may have gone by.
#[derive(Debug)]
pub struct UploadQueue<T>(VecDeque<(Arc<Material>, T)>);
impl<T> Default for UploadQueue<T> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}
impl<T> UploadQueue<T> {
    /// More in one frame would be seen as a hitch.
    const MAX_PER_TICK: usize = 8;

    pub fn push(&mut self, material: Arc<Material>, upload: T) {
        self.0.push_back((material, upload));
    }
    /// Once per frame: what can be uploaded now, the oldest first. Those whose images could not be decoded are dropped.
    pub fn take_ready(&mut self) -> Vec<(Arc<Material>, T)> {
        let mut ready = Vec::new();
        let mut at = 0;
        while at < self.0.len() && ready.len() < Self::MAX_PER_TICK {
            match self.0[at].0.images.get().map(Option::is_some) {
                None => at += 1,
                Some(true) => ready.extend(self.0.remove(at)),
                Some(false) => drop(self.0.remove(at)),
            }
        }
        ready
    }
    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileFormat {
    Png,
    Dds,
    Ktx,
}
impl FileFormat {
    fn of(extension: &str) -> Option<Self> {
        match extension {
            "png" => Some(Self::Png),
            "dds" => Some(Self::Dds),
            "ktx" => Some(Self::Ktx),
            _ => None,
        }
    }
}

/// `pack.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Config {
    skip_mipmap: bool,
    flip_png_files: bool,
    use_new_hash: bool,
    /// Textures that a file is for, by its name without the folders, besides the one in the name itself.
    hashes: HashMap<String, Vec<u64>>,
}
impl Default for Config {
    fn default() -> Self {
        Self { skip_mipmap: false, flip_png_files: true, use_new_hash: true, hashes: HashMap::new() }
    }
}
impl Config {
    /// `None` without a usable file. What is missing in it is as in the template; the C++ ends the program there.
    fn read(folder: &Path) -> Option<Self> {
        let path = folder.join("pack.json");
        let text = match files::read(&path) {
            Ok(text) if !text.is_empty() => text,
            _ => {
                info!("Unable to find pack config file, using legacy defaults");
                return None;
            }
        };
        Self::parse(&String::from_utf8_lossy(&text))
            .inspect_err(|error| error!("{} cannot be used, using legacy defaults: {error}", path.display()))
            .ok()
    }
    fn parse(text: &str) -> serde_json::Result<Self> {
        let text = without_comments(text.trim_start_matches('\u{FEFF}'));
        let json: serde_json::Value = serde_json::from_str(&text)?;
        let defaults = Self::default();
        let option = |name: &str, default| json["options"][name].as_bool().unwrap_or(default);
        let mut config = Self {
            skip_mipmap: option("skip_mipmap", defaults.skip_mipmap),
            flip_png_files: option("flip_png_files", defaults.flip_png_files),
            use_new_hash: option("use_new_hash", defaults.use_new_hash),
            hashes: HashMap::new(),
        };
        for (key, value) in json["textures"].as_object().into_iter().flatten() {
            let Some((hash, _)) = leading_hex(key.trim_start()) else {
                error!("Key {key} is invalid, skipping");
                continue;
            };
            let names = match value {
                serde_json::Value::String(_) => std::slice::from_ref(value),
                serde_json::Value::Array(names) => names,
                _ => {
                    error!("Material with key {key} is invalid");
                    continue;
                }
            };
            for name in names.iter().filter_map(serde_json::Value::as_str) {
                config.hashes.entry(files::file_name(name).to_owned()).or_default().push(hash);
            }
        }
        Ok(config)
    }

    /// Which kind of picture a file is and the textures it is for. `None` if it is no picture of the pack.
    fn parse_name(&self, name: &str) -> Option<(Map, Vec<u64>)> {
        let mut parts: Vec<_> = name.split_terminator('.').collect();
        if parts.len() > 3 {
            error!("Invalid filename {name}, ignoring");
            return None;
        }
        let format = FileFormat::of(parts.pop()?)?;
        if format == FileFormat::Dds && self.skip_mipmap {
            error!("Mipmap skip is incompatible with DDS textures, skipping!");
            return None;
        }
        // One more part says that the picture is something else than the colour.
        let map = match parts.get(1) {
            None => Map::Colour,
            Some(&"norm") => Map::Normal,
            Some(kind) => {
                error!("Unknown material extension {kind}");
                Map::Colour
            }
        };
        let mut hashes = self.hashes.get(name).cloned().unwrap_or_default();
        // A pack may map a file to another texture and still leave it the name it was dumped with.
        if let Some(hash) = parts.first().and_then(|stem| hash_in_name(stem))
            && !hashes.contains(&hash)
        {
            hashes.push(hash);
        }
        Some((map, hashes))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Map {
    Colour,
    Normal,
}

/// JSON without the `//` and `/* */` comments, which packs may have.
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['"', '/']) {
        let (before, from) = rest.split_at(at);
        out.push_str(before);
        let length = if let Some(string) = from.strip_prefix('"') {
            let mut escaped = false;
            let end = string.find(|c| {
                let ends = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                ends
            });
            let length = end.map_or(from.len(), |end| end + 2);
            out.push_str(&from[..length]);
            length
        } else if from.starts_with("//") {
            from.find('\n').unwrap_or(from.len())
        } else if let Some(comment) = from.strip_prefix("/*") {
            out.push(' ');
            comment.find("*/").map_or(from.len(), |end| end + 4)
        } else {
            out.push('/');
            1
        };
        rest = &from[length..];
    }
    out + rest
}
/// The number that a text begins with and what follows, as `strtoull` reads it. `None` if it has more than 64 bits.
fn leading_hex(text: &str) -> Option<(u64, &str)> {
    let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
    let (digits, rest) = digits.split_at(digits.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(digits.len()));
    Some((u64::from_str_radix(digits, 16).ok()?, rest))
}
/// The hash in `tex1_<width>x<height>_<hash>_<format>`. Anything may follow, such as the `_mip0` of a dump.
fn hash_in_name(stem: &str) -> Option<u64> {
    let after_decimal = |text: &'_ str| text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
    let text = stem.strip_prefix("tex1_")?;
    let (width, text) = text.split_at(after_decimal(text));
    let text = text.strip_prefix('x')?;
    let (height, text) = text.split_at(after_decimal(text));
    let (hash, text) = leading_hex(text.strip_prefix('_')?)?;
    let has_format = text.strip_prefix('_')?.starts_with(|c: char| c.is_ascii_digit());
    (!width.is_empty() && !height.is_empty() && has_format).then_some(hash)
}

/// The template for a new pack, for the folder of the dumps.
const TEMPLATE: &str = r#"{
    "author": "citra",
    "version": "1.0.0",
    "description": "A graphics pack",
    "options": {
        "skip_mipmap": false,
        "flip_png_files": true,
        "use_new_hash": true
    }
}"#;

struct Entry {
    material: Arc<Material>,
    /// A worker decodes it, or has.
    queued: AtomicBool,
}

/// The pack of a game, and the dumps of its textures.
///
/// Made again when the settings `custom_textures`, `dump_textures` or `async_custom_loading` change.
pub struct TexturePack {
    entries: HashMap<u64, Entry>,
    /// Files in the pack's folder, whatever they are.
    file_count: usize,
    config: Config,
    decode_async: AtomicBool,
    dump_folder: PathBuf,
    dumped: Mutex<HashSet<u64>>,
    workers: OnceLock<ThreadWorker>,
}
impl TexturePack {
    /// Finds the pictures in `load/textures/<title id>` if the settings ask for a pack. Without one it is only good for
    /// dumping.
    pub fn load(dirs: &UserDirs, title_id: u64, settings: &Settings) -> Self {
        let folder = |which| dirs.path(which).join("textures").join(format!("{title_id:016X}"));
        let (pack_folder, dump_folder) = (folder(UserPath::LoadDir), folder(UserPath::DumpDir));

        let mut config = Config::default();
        if settings.dump_textures {
            // A pack that is there and has the old hash, because its file says so or because there is no file, is
            // continued with the old hash.
            if files::exists(&pack_folder) {
                config = Config::read(&pack_folder).unwrap_or(Config { use_new_hash: false, ..config });
            }
            write_template(&dump_folder);
        }

        let (mut entries, mut file_count) = (HashMap::new(), 0);
        if settings.custom_textures {
            if let Err(error) = files::create_dir_all(&pack_folder) {
                error!("Unable to create {}: {error}", pack_folder.display());
            }
            config = Config::read(&pack_folder).unwrap_or(Config { use_new_hash: false, skip_mipmap: true, ..config });
            (entries, file_count) = find_materials(&pack_folder, &config);
        }
        Self {
            entries,
            file_count,
            config,
            decode_async: AtomicBool::new(settings.async_custom_loading),
            dump_folder,
            dumped: Mutex::default(),
            workers: OnceLock::new(),
        }
    }

    /// Decodes all pictures before the game starts, as far as the memory allows. What is left is decoded when it is
    /// needed, while the game waits.
    pub fn preload(&self, stop: &AtomicBool, progress: LoadProgress<'_>) {
        const GIB: u64 = 1 << 30;
        let installed = host_memory().0;
        // 2 GiB stay free for the system if it has 4 or more, and half of the memory if it has less.
        self.preload_up_to(installed.saturating_sub(2 * GIB).max(installed / 2), stop, progress);
    }
    fn preload_up_to(&self, max_bytes: u64, stop: &AtomicBool, progress: LoadProgress<'_>) {
        self.decode_async.store(false, Relaxed);
        let mut bytes = 0;
        for (done, entry) in self.entries.values().enumerate() {
            if bytes > max_bytes {
                warn!("Aborting texture preload due to insufficient memory");
                return;
            }
            if stop.load(Relaxed) {
                return;
            }
            let is_new = entry.material.images.get().is_none();
            if let Some((colour, normal)) = entry.material.load(self.config.flip_png_files)
                && is_new
            {
                bytes += colour.bytes() + normal.as_ref().map_or(0, CustomImage::bytes);
            }
            progress(LoadStage::Preload, done, self.file_count, "");
        }
    }

    pub fn material(&self, hash: u64) -> Option<Arc<Material>> {
        let entry = self.entries.get(&hash);
        if entry.is_none() {
            warn!("Unable to find replacement for surface with hash {hash:016X}");
        }
        entry.map(|entry| entry.material.clone())
    }

    /// Decodes now, or on a worker if the settings say so. `true` once the images are there.
    ///
    /// On `false` the upload goes into an [`UploadQueue`], which drops it if the images cannot be decoded. If
    /// [`decodes_async`](Self::decodes_async), the C++ puts uploads into the queue even when the images are there, so
    /// that not more than eight of them come in one frame.
    pub fn decode(&self, material: &Arc<Material>) -> bool {
        let flip_png = self.config.flip_png_files;
        if !self.decodes_async() {
            return material.load(flip_png).is_some();
        }
        let queued = self.entries.get(&material.hash).is_some_and(|entry| entry.queued.swap(true, Relaxed));
        if !queued && material.images.get().is_none() {
            let material = material.clone();
            self.workers().queue(move || {
                material.load(flip_png);
            });
        }
        material.is_decoded()
    }
    /// As the settings say, until [`preload`](Self::preload) ran.
    pub fn decodes_async(&self) -> bool {
        self.decode_async.load(Relaxed)
    }

    /// Saves a texture as a PNG, with the hash in its name, if it was not saved yet. A worker does it.
    ///
    /// `data` is what the guest has: all of `params`, which is one level of the texture.
    pub fn dump(&self, params: &SurfaceParams, level: u32, data: &[u8], hash: u64) {
        let (width, height) = (params.width, params.height);
        let name = format!("tex1_{width}x{height}_{hash:016X}_{}_mip{level}.png", params.format as u32);
        let path = self.dump_folder.join(name);
        if self.dumped.lock().contains(&hash) || files::exists(&path) {
            return;
        }
        // Everything else is probably a render target.
        if !width.is_power_of_two() || !height.is_power_of_two() {
            warn!("Not dumping {hash:016X} because size isn't a power of 2 ({width}x{height})");
            return;
        }
        if let Err(error) = files::create_dir_all(&self.dump_folder) {
            error!("Unable to create {}: {error}", self.dump_folder.display());
            return;
        }

        let (params, data) = (params.clone(), data.to_vec());
        self.workers().queue(move || {
            let mut pixels = vec![0; width as usize * height as usize * 4];
            codec::decode(&params, params.interval(), &data, &mut pixels, params.kind == SurfaceType::Colour);
            flip_rgba8_texture(&mut pixels, width, height);
            let Some(png) = encode_png(width, height, &pixels) else { return };
            let written = HostFile::open(&path, OpenMode::Write).and_then(|mut file| file.write_all(&png));
            if let Err(error) = written {
                error!("Failed to save {}: {error}", path.display());
            }
        });
        self.dumped.lock().insert(hash);
    }

    /// Whether the smaller levels are made from the picture for the largest one. Packs without a `pack.json` are so.
    pub fn skip_mipmaps(&self) -> bool {
        self.config.skip_mipmap
    }
    /// Whether textures are hashed as the guest has them, and not decoded.
    pub fn uses_new_hash(&self) -> bool {
        self.config.use_new_hash
    }

    fn workers(&self) -> &ThreadWorker {
        self.workers.get_or_init(|| {
            let processors = std::thread::available_parallelism().map_or(2, |count| count.get().max(2));
            ThreadWorker::new(processors / 2, "Custom textures")
        })
    }
}

fn write_template(folder: &Path) {
    let path = folder.join("pack.json");
    if files::exists(&path) {
        return;
    }
    // The C++ does not make the folder first, and so writes the file only from the second start on.
    let written = files::create_dir_all(folder)
        .and_then(|()| HostFile::open(&path, OpenMode::Write)?.write_all(TEMPLATE.as_bytes()));
    if let Err(error) = written {
        error!("Unable to write {}: {error}", path.display());
    }
}

/// The materials of a pack, and how many files it has.
fn find_materials(folder: &Path, config: &Config) -> (HashMap<u64, Entry>, usize) {
    let tree = files::scan_tree(folder, 64, None)
        .inspect_err(|error| error!("Unable to read {}: {error}", folder.display()))
        .unwrap_or_default();
    let files = files::files_in(&tree);
    let mut found: HashMap<u64, [Option<&Path>; 2]> = HashMap::new();
    for file in &files {
        let Some((map, hashes)) = config.parse_name(&file.name) else { continue };
        for hash in hashes {
            match &mut found.entry(hash).or_default()[map as usize] {
                Some(first) => error!(
                    "Textures {} and {} are assigned to the same material, ignoring!",
                    first.display(),
                    file.path.display()
                ),
                place => *place = Some(&file.path),
            }
        }
    }
    let (mut materials, mut entries) = (HashMap::new(), HashMap::new());
    for (hash, pictures) in found {
        let new = || {
            let [colour, normal] = pictures;
            Arc::new(Material {
                hash,
                colour_file: colour.unwrap_or(Path::new("")).into(),
                normal_file: normal.map(Into::into),
                images: OnceLock::new(),
            })
        };
        let material = materials.entry(pictures).or_insert_with(new).clone();
        entries.insert(hash, Entry { material, queued: AtomicBool::new(false) });
    }
    (entries, files.len())
}

#[cfg(test)]
mod tests;
