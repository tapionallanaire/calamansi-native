// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-shader-disk-cache`: reads the files of a title when it starts.
//!
//! There is a file each for vertex, fragment and geometry shaders and for pipelines. A file made with other generators,
//! or for another host or other settings, still has the configurations: the shaders are made again from them, into a new
//! file that takes the place of the old one. A file that cannot be read is started afresh.

use super::store::{Contents, Entry, EntryKind, Writer};
use super::*;
use cal3ds_common::files::{self, OpenMode};
use cal3ds_common::host::LruCache;
use cal3ds_pica::rasterizer::LoadStage;
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum FileKind {
    Vertex,
    Fragment,
    Geometry,
    Pipeline,
}
impl FileKind {
    const ALL: [Self; 4] = [Self::Vertex, Self::Fragment, Self::Geometry, Self::Pipeline];

    fn suffix(self) -> &'static str {
        ["vs", "fs", "gs", "pl"][self as usize]
    }
    /// For the progress.
    fn title(self) -> &'static str {
        ["Vertex Shader", "Fragment Shader", "Geometry Shader", "Pipeline"][self as usize]
    }
    /// Version and size of the struct that is stored. The version changes with any other change of its layout or of what a
    /// bit in it means: a test watches the layouts.
    fn layout(self) -> [u32; 2] {
        match self {
            Self::Vertex => [1, size_of::<StoredVertexConfig>() as u32],
            Self::Fragment => [FsConfig::VERSION, size_of::<FsConfig>() as u32],
            Self::Geometry => [1, size_of::<GsConfig>() as u32],
            Self::Pipeline => [1, size_of::<StaticPipelineState>() as u32],
        }
    }
}

/// The first entry of each file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub(super) struct FileInfo {
    magic: [u8; 8],
    version: u32,
    /// [`FileKind`]
    kind: u32,
    layout: [u32; 2],
    /// Of the sources that shaders are made with.
    generators: u64,
    profile: u64,
}
impl FileInfo {
    const MAGIC: [u8; 8] = *b"CAL3DSVK";
    const VERSION: u32 = 1;
}

/// Why a file was not loaded.
enum Failure {
    /// Start it afresh.
    Reset,
    /// The user does not want to wait. The file stays as it is, and nothing is added to it.
    Stopped,
}

/// Reports at most every 10 ms.
struct Progress<'a> {
    report: LoadProgress<'a>,
    last: Option<Instant>,
}
impl Progress<'_> {
    fn note(&mut self, done: usize, total: usize, title: &str) {
        let now = Instant::now();
        if self.last.is_none_or(|last| now - last >= Duration::from_millis(10)) {
            self.last = Some(now);
            (self.report)(LoadStage::Build, done, total, title);
        }
    }
}

/// A file that is being loaded.
struct Loading<'a, 'p> {
    kind: FileKind,
    contents: Contents,
    /// What is stored has to be made again, into the new file.
    regenerate: bool,
    /// The new file, or the end of the old one.
    file: Arc<Writer>,
    stop: &'a AtomicBool,
    progress: &'a mut Progress<'p>,
    done: usize,
}
impl Loading<'_, '_> {
    /// Before each entry.
    fn check_stop(&self) -> Result<(), Failure> {
        if self.stop.load(Relaxed) { Err(Failure::Stopped) } else { Ok(()) }
    }
    fn note_done(&mut self) {
        let total = self.contents.entries.len() - 1;
        self.progress.note(self.done, total, self.kind.title());
        self.done += 1;
    }
    /// Those after the file info.
    fn entries(&self) -> std::ops::Range<usize> {
        1..self.contents.entries.len()
    }
    fn entry(&self, index: usize) -> &Entry {
        &self.contents.entries[index]
    }
}
fn malformed<T>() -> Result<T, Failure> {
    log::error!(target: LOG, "Malformed disk shader cache");
    Err(Failure::Reset)
}

impl<S: Send + Sync + 'static> DiskCache<S> {
    pub(super) fn load_files(&mut self, stop: &AtomicBool, progress: LoadProgress<'_>) {
        if self.version.is_none() {
            log::info!(target: LOG, "This build does not know its shader generators: no shaders are kept on disk");
            return;
        }
        if let Err(error) = files::create_dir_all(&self.folder()) {
            log::error!(target: LOG, "Failed to create {}: {error}", self.folder().display());
        }
        let mut progress = Progress { report: progress, last: None };
        for kind in FileKind::ALL {
            if stop.load(Relaxed) {
                return;
            }
            let file = match self.load_file(kind, stop, &mut progress) {
                Ok(file) => Some(file),
                Err(failure) => {
                    self.forget(kind);
                    match failure {
                        Failure::Reset => self.create(kind, &self.path(kind, false)),
                        Failure::Stopped => None,
                    }
                }
            };
            self.files[kind as usize] = file;
        }
    }

    pub(super) fn path(&self, kind: FileKind, is_new: bool) -> PathBuf {
        let new = if is_new { "_new" } else { "" };
        self.folder().join(format!("{:016X}_{}{new}.cal3ds", self.title_id, kind.suffix()))
    }
    fn info(&self, kind: FileKind) -> FileInfo {
        FileInfo {
            magic: FileInfo::MAGIC,
            version: FileInfo::VERSION,
            kind: kind as u32,
            layout: kind.layout(),
            generators: hash64(self.version.unwrap_or_default().as_bytes()),
            // As text, so that a new field is in it without anyone thinking of this.
            profile: hash64(format!("{:?}", self.profile).as_bytes()),
        }
    }
    /// Empties the file if there is one.
    fn create(&self, kind: FileKind, path: &Path) -> Option<Arc<Writer>> {
        let file = open(&self.writer, path, OpenMode::Write)?;
        file.append(EntryKind::FileInfo, 0, bytes_of(&self.info(kind)).to_vec());
        Some(file)
    }
    fn forget(&mut self, kind: FileKind) {
        match kind {
            FileKind::Vertex => {
                self.vertex.clear();
                *self.vertex_sources.lock() = VertexSources::default();
            }
            FileKind::Fragment => self.fragment.clear(),
            FileKind::Geometry => self.geometry.clear(),
            FileKind::Pipeline => {
                self.pipelines.clear();
                self.stored_pipelines.clear();
            }
        }
    }

    fn load_file(
        &mut self,
        kind: FileKind,
        stop: &AtomicBool,
        progress: &mut Progress<'_>,
    ) -> Result<Arc<Writer>, Failure> {
        let (path, new_path, title) = (self.path(kind, false), self.path(kind, true), self.title_id);
        log::info!(target: LOG, "Loading {} disk cache for title {title:016X}", kind.title());
        if !files::exists(&path) && files::exists(&new_path) {
            // It was made anew, and that was cut short between the old one being deleted and the new one taking its name.
            log::warn!(target: LOG, "Shader cache {} is gone, taking {}", path.display(), new_path.display());
            let _ = files::rename(&new_path, &path);
        }
        let contents = Contents::read(&path).map_err(|error| {
            log::info!(target: LOG, "Missing {} disk cache for title {title:016X}: {error}", kind.title());
            Failure::Reset
        })?;

        let wanted = self.info(kind);
        let Some(first) = contents.entries.first().filter(|entry| entry.is(EntryKind::FileInfo)) else {
            return malformed();
        };
        let Some(info) = contents.pod::<FileInfo>(first) else { return malformed() };
        if (info.magic, info.version, info.kind) != (wanted.magic, wanted.version, wanted.kind) {
            return malformed();
        }
        if info.layout != wanted.layout {
            log::error!(target: LOG, "The {} disk cache was made for another configuration, resetting...", kind.title());
            return Err(Failure::Reset);
        }
        // The list of pipelines only names shaders. Without geometry shaders there is nothing to make again.
        let has_code = match kind {
            FileKind::Pipeline => false,
            FileKind::Geometry => self.needs_geometry_shaders(),
            _ => true,
        };
        let mut regenerate = false;
        if has_code && info.generators != wanted.generators {
            log::info!(target: LOG, "Cache contains shaders of other generators, cache needs regeneration.");
            regenerate = true;
        } else if has_code && info.profile != wanted.profile {
            log::info!(target: LOG, "Cache has driver and user settings mismatch, cache needs regeneration.");
            regenerate = true;
        }
        let file = if regenerate { self.create(kind, &new_path) } else { open(&self.writer, &path, OpenMode::Append) };
        let file = file.ok_or(Failure::Reset)?;

        let mut loading = Loading { kind, contents, regenerate, file, stop, progress, done: 0 };
        let result = match kind {
            FileKind::Vertex => self.load_vertex(&mut loading),
            FileKind::Fragment => self.load_fragment(&mut loading),
            FileKind::Geometry => self.load_geometry(&mut loading),
            FileKind::Pipeline => self.load_pipelines(&mut loading),
        };
        let file = loading.file;
        if !regenerate {
            return result.map(|()| file);
        }

        // What is written to the new file is on its way to it on a thread of its own, entry by entry, which can take
        // seconds. The old file only goes once all of it is there: an app that is closed meanwhile would otherwise be
        // left with neither.
        let is_whole = Arc::into_inner(file).is_some_and(Writer::finish);
        if result.is_err() || !is_whole {
            let _ = files::delete(&new_path);
            result?;
        } else if let Err(error) = files::rename(&new_path, &path) {
            log::error!(target: LOG, "Unable to move the shader cache {} into place: {error}", new_path.display());
        }
        open(&self.writer, &path, OpenMode::Append).ok_or(Failure::Reset)
    }

    fn load_vertex(&mut self, loading: &mut Loading<'_, '_>) -> Result<(), Failure> {
        // The entries of each kind first. Those of programs and code are found by their id.
        let mut configs = Vec::new();
        let mut programs = HashKeyMap::default();
        let mut codes = HashKeyMap::default();
        for index in loading.entries() {
            loading.check_stop()?;
            let entry = loading.entry(index);
            if entry.is(EntryKind::VertexConfig) {
                configs.push(index);
                continue;
            } else if entry.is(EntryKind::VertexProgram) {
                programs.entry(entry.id).or_insert(index);
            } else if entry.is(EntryKind::VertexSpirv) {
                codes.entry(entry.id).or_insert(index);
            } else {
                return malformed();
            }
            loading.note_done();
        }

        if !loading.regenerate {
            // Not those that only a configuration names: the app may have been killed before the program was written.
            self.vertex_sources.lock().programs.extend(programs.keys());
        }

        let mut maker = self.vertex_maker();
        maker.file = Some(loading.file.clone());
        maker.stores_configs = loading.regenerate;
        // Many configurations share a program. Setups are large, and those of one program lie close together.
        let mut setups = LruCache::new(10, ShaderSetup::new);
        for index in configs {
            loading.check_stop()?;
            loading.note_done();
            let entry = loading.entry(index);
            let Some(stored) = loading.contents.pod::<StoredVertexConfig>(entry) else { return malformed() };
            let (id, config) = (entry.id, stored.config);
            if id != hash_struct(&config) {
                log::error!(target: LOG, "Unexpected VsConfig hash mismatch");
                continue;
            }
            if self.vertex.contains_key(&id) {
                continue;
            }

            if !loading.regenerate {
                let known = self.vertex_sources.lock().shaders.get(&stored.source).cloned();
                let made = match (known, codes.get(&stored.source)) {
                    (Some(known), _) => Some(known),
                    (None, Some(&code)) => {
                        let Some(spirv) = loading.contents.words(loading.entry(code)) else { return malformed() };
                        let shader = maker.make.compile(id, vk::ShaderStageFlags::VERTEX, &spirv);
                        shader.map(|shader| (id, shader)).inspect(|made| {
                            self.vertex_sources.lock().shaders.insert(stored.source, made.clone());
                        })
                    }
                    (None, None) => None,
                };
                if made.is_some() {
                    self.settle_vertex(id, made);
                    continue;
                }
            }

            let (found, setup) = setups.request(stored.program);
            if !found {
                let Some(program) = programs.get(&stored.program) else {
                    log::error!(target: LOG, "Missing program code for config entry");
                    // The key has the setup of another program now.
                    setups.clear();
                    continue;
                };
                let words = loading.contents.words(loading.entry(*program));
                let Some(read) = words.as_deref().and_then(read_program) else { return malformed() };
                *setup = read;
            }
            let reached = setup.reached(config.entry);
            if (reached.code_hash, reached.swizzle_hash) != (config.program_hash, config.swizzle_hash) {
                log::error!(target: LOG, "Unexpected ShaderSetup hash mismatch");
                continue;
            }
            if let Some(made) = maker.make(setup, &config, id, 0) {
                self.settle_vertex(id, Some(made));
            } else {
                log::error!(target: LOG, "Failed to retrieve programmable vertex shader");
            }
        }
        Ok(())
    }

    fn load_fragment(&mut self, loading: &mut Loading<'_, '_>) -> Result<(), Failure> {
        let kinds = [EntryKind::FragmentConfig, EntryKind::FragmentSpirv];
        let profile = self.profile;
        let make = |config: &FsConfig| fragment_spirv(config, false, &profile, true);
        self.fragment = self.load_simple(loading, kinds, vk::ShaderStageFlags::FRAGMENT, make)?;
        Ok(())
    }
    fn load_geometry(&mut self, loading: &mut Loading<'_, '_>) -> Result<(), Failure> {
        let kinds = [EntryKind::GeometryConfig, EntryKind::GeometrySpirv];
        if !self.needs_geometry_shaders() {
            // Only what is in the file already matters.
            for index in loading.entries() {
                loading.check_stop()?;
                let entry = loading.entry(index);
                if entry.is(kinds[0]) {
                    self.geometry.insert(entry.id, None);
                } else if !entry.is(kinds[1]) {
                    return malformed();
                }
                loading.note_done();
            }
            return Ok(());
        }
        let (stage, profile) = (vk::ShaderStageFlags::GEOMETRY, self.profile);
        let make = |config: &GsConfig| {
            if profile.use_spirv_generator {
                Some(vs_spirv::fixed_geometry(config, profile.clip_planes))
            } else {
                compiled(&glsl::fixed_geometry(config, profile.clip_planes), stage)
            }
        };
        let shaders = self.load_simple(loading, kinds, stage, make)?;
        self.geometry = shaders.into_iter().map(|(id, shader)| (id, Some(shader))).collect();
        Ok(())
    }
    /// Shaders that need nothing but their configuration, by the hash of that.
    fn load_simple<C: Pod>(
        &self,
        loading: &mut Loading<'_, '_>,
        [config_kind, code_kind]: [EntryKind; 2],
        stage: vk::ShaderStageFlags,
        make: impl Fn(&C) -> Option<Vec<u32>>,
    ) -> Result<HashKeyMap<Arc<S>>, Failure> {
        let mut shaders = HashKeyMap::default();
        let mut configs = Vec::new();
        for index in loading.entries() {
            loading.check_stop()?;
            let entry = loading.entry(index);
            if entry.is(config_kind) {
                configs.push(index);
                continue;
            } else if !entry.is(code_kind) {
                return malformed();
            }
            // Other generators, another driver or other settings may give other code.
            if !loading.regenerate && !shaders.contains_key(&entry.id) {
                let Some(spirv) = loading.contents.words(entry) else { return malformed() };
                match self.make().compile(entry.id, stage, &spirv) {
                    Some(shader) => drop(shaders.insert(entry.id, shader)),
                    // It is made again below.
                    None => log::error!(target: LOG, "Unexpected program compilation failure"),
                }
            }
            loading.note_done();
        }

        for index in configs {
            loading.check_stop()?;
            loading.note_done();
            let entry = loading.entry(index);
            if shaders.contains_key(&entry.id) {
                continue;
            }
            let Some(config) = loading.contents.pod::<C>(entry) else { return malformed() };
            if entry.id != hash64(bytes_of(&config)) {
                log::error!(target: LOG, "Unexpected {} config hash mismatch", loading.kind.title());
                continue;
            }
            let made = make(&config).and_then(|spirv| Some((self.make().compile(entry.id, stage, &spirv)?, spirv)));
            let Some((shader, spirv)) = made else {
                log::error!(target: LOG, "Failed to retrieve {}", loading.kind.title());
                continue;
            };
            loading.file.append(code_kind, entry.id, cast_slice(&spirv).to_vec());
            if loading.regenerate {
                loading.file.append(config_kind, entry.id, bytes_of(&config).to_vec());
            }
            shaders.insert(entry.id, shader);
        }
        Ok(shaders)
    }

    fn load_pipelines(&mut self, loading: &mut Loading<'_, '_>) -> Result<(), Failure> {
        // Pipelines of the list whose shaders are not stored (any more) are left out. Counted, not logged one by one:
        // there are thousands in a list that has seen the shaders change, the logger writes every error line out to
        // storage at once, and with storage slow that held the load of a save state up for half a minute.
        let mut without = [0u32; 3];
        let mut taken = HashSet::new();
        for index in loading.entries() {
            loading.check_stop()?;
            let entry = loading.entry(index);
            if !entry.is(EntryKind::Pipeline) {
                return malformed();
            }
            let Some(state) = loading.contents.pod::<StaticPipelineState>(entry) else { return malformed() };
            self.pipelines.insert(entry.id);
            loading.note_done();
            match self.stored_pipeline(state) {
                Ok(pipeline) => {
                    // Several can be the same, as the shaders are now.
                    let id = hash_struct(&pipeline.state);
                    self.pipelines.insert(id);
                    if taken.insert(id) {
                        self.stored_pipelines.push(pipeline);
                    }
                }
                Err(stage) => without[stage] += 1,
            }
        }
        if without != [0; 3] {
            let [vertex, geometry, fragment] = without;
            log::info!(
                target: LOG,
                "Stored pipelines left out because a shader of theirs is not stored: {vertex} for the vertex shader, \
                 {fragment} for the fragment shader, {geometry} for the geometry shader; {} taken",
                self.stored_pipelines.len()
            );
        }
        Ok(())
    }
    /// With the names that its shaders have in this session. The error is the index of a shader that is not there.
    pub(super) fn stored_pipeline(&mut self, mut state: StaticPipelineState) -> Result<StoredPipeline<S>, usize> {
        let vertex = match state.shaders[0] {
            TRIVIAL_VERTEX_SHADER => self.trivial_vertex_shader(false),
            WIDE_TRIVIAL_VERTEX_SHADER => self.trivial_vertex_shader(true),
            id => {
                let (hash, shader) = self.vertex.get(&id).and_then(Option::as_ref).ok_or(0usize)?;
                state.shaders[0] = *hash;
                shader.clone()
            }
        };
        let geometry = match state.shaders[1] {
            0 => None,
            // The name stays in the state, for a host that needs the shader.
            _ if !self.needs_geometry_shaders() => None,
            id => Some(self.geometry.get(&id).cloned().flatten().ok_or(1usize)?),
        };
        let fragment = self.fragment.get(&state.shaders[2]).ok_or(2usize)?.clone();
        Ok(StoredPipeline { state, shaders: [Some(vertex), geometry, Some(fragment)] })
    }
}

fn open(worker: &Arc<ThreadWorker>, path: &Path, mode: OpenMode) -> Option<Arc<Writer>> {
    Writer::open(worker, path, mode)
        .inspect_err(|error| log::error!(target: LOG, "Could not open the shader cache {}: {error}", path.display()))
        .ok()
        .map(Arc::new)
}
/// The opposite of `stored_program`.
fn read_program(words: &[u32]) -> Option<ShaderSetup> {
    let (&[program, swizzles], words) = words.split_first_chunk()?;
    let is_right = |len: u32| len as usize <= PROGRAM_WORDS;
    if !is_right(program) || !is_right(swizzles) || words.len() != (program + swizzles) as usize {
        return None;
    }
    let (program, swizzles) = words.split_at(program as usize);
    Some(setup_of(program, swizzles))
}
