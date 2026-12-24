//! translated vertex shaders a driver is known to die on, each noted on disk while the driver compiles it
//! Qualcomm's compiler can end the process instead of answering with an error. a note still there at the next start
//! names the shader it died on, and the CPU shades that one from then on, the rest stay on the GPU
//! shortcut: a run killed from outside while compiling leaves a note too, that shader is on the CPU until the
//! game's cache is cleared; count the notes per shader if it ever shows

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use ash::vk;

static TRIALS: Mutex<Option<Trials>> = Mutex::new(None);

struct Trials {
    /// the shaders being compiled, a line each
    path: PathBuf,
    trying: Vec<u64>,
    refused: Vec<u64>,
    sources: HashMap<vk::ShaderModule, u64>,
}

/// a shader's name on disk, FNV-1a of its translation, the same in every run
fn name(source: &str) -> u64 {
    source.bytes().fold(0xCBF2_9CE4_8422_2325, |hash, byte| (hash ^ byte as u64).wrapping_mul(0x100_0000_01B3))
}

fn read(path: &Path) -> Vec<u64> {
    std::fs::read_to_string(path).map_or_else(|_| Vec::new(), |text| text.lines().filter_map(|line| u64::from_str_radix(line, 16).ok()).collect())
}

fn write(path: &Path, names: &[u64]) {
    let text: String = names.iter().map(|name| format!("{name:016X}\n")).collect();
    let written = if names.is_empty() { std::fs::remove_file(path) } else { std::fs::write(path, text) };
    if let Err(error) = written {
        log::warn!("could not note the shaders being compiled in {}, {error}", path.display());
    }
}

impl Trials {
    fn open(kept: &Path) -> Trials {
        let (path, refusals) = (kept.with_extension("trying"), kept.with_extension("refused"));
        let (left, mut refused) = (read(&path), read(&refusals));
        if !left.is_empty() {
            log::warn!("the driver died on {} vertex shaders last time, the CPU shades them from now on: {left:016X?}", left.len());
            refused.extend(left);
            refused.sort_unstable();
            refused.dedup();
            write(&refusals, &refused);
            write(&path, &[]);
        }
        Trials { path, trying: Vec::new(), refused, sources: HashMap::new() }
    }
}

fn with<T>(act: impl FnOnce(&mut Trials) -> T) -> Option<T> {
    TRIALS.lock().unwrap_or_else(PoisonError::into_inner).as_mut().map(act)
}

/// starts noting for a game, beside its kept pipelines, or stops with None
pub(super) fn start(kept: Option<&Path>) {
    *TRIALS.lock().unwrap_or_else(PoisonError::into_inner) = kept.map(Trials::open);
}

/// whether the driver died on this translation before
pub(super) fn refused(source: &str) -> bool {
    with(|trials| trials.refused.contains(&name(source))).unwrap_or(false)
}

/// the translation a module was made of
pub(super) fn made(module: vk::ShaderModule, source: &str) {
    with(|trials| trials.sources.insert(module, name(source)));
}

/// a shader the driver is compiling, noted till this drops
pub(super) struct Trial(u64);

pub(super) fn trying(module: vk::ShaderModule) -> Option<Trial> {
    with(|trials| {
        let name = *trials.sources.get(&module)?;
        trials.trying.push(name);
        write(&trials.path, &trials.trying);
        Some(Trial(name))
    })?
}

impl Drop for Trial {
    fn drop(&mut self) {
        with(|trials| {
            if let Some(at) = trials.trying.iter().position(|&name| name == self.0) {
                trials.trying.swap_remove(at);
                write(&trials.path, &trials.trying);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash::vk::Handle;

    /// a shader whose compile ended the process is left out from then on, one that compiled is not
    #[test]
    fn a_shader_the_driver_died_on_is_not_tried_again() {
        let folder = std::env::temp_dir().join(format!("zakuro-trials-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let kept = folder.join("game.bin");
        let module = vk::ShaderModule::from_raw;
        start(Some(&kept));
        made(module(1), "good");
        made(module(2), "deadly");
        drop(trying(module(1)));
        assert!(trying(module(3)).is_none(), "not a translated shader");
        // the process ends here: the note never drops
        std::mem::forget(trying(module(2)));

        start(Some(&kept));
        assert!(refused("deadly") && !refused("good"));
        start(Some(&kept));
        assert!(refused("deadly"), "kept for every later run");
        assert!(!kept.with_extension("trying").exists());
        start(None);
        assert!(!refused("deadly"));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
