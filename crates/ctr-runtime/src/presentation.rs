//! What a present can leave out, and how a failed surface is made again (3comp's presentation.rs and
//! rebuild_second).

use std::path::Path;
use std::sync::Arc;

/// A screen's pixels as the engine reads them: RGBA, width, height.
pub(crate) type CpuImage = (Arc<Vec<u8>>, u32, u32);

/// The pixels to hand the presenter: none when it already holds this very picture.
/// `last` keeps the `Arc` alive, so a later picture cannot reuse its address.
pub(crate) fn cpu_pixels<'a>(last: &mut Option<CpuImage>, image: Option<&'a CpuImage>) -> &'a [u8] {
    let Some(image) = image.filter(|(pixels, width, height)| !pixels.is_empty() && *width > 0 && *height > 0) else {
        *last = None;
        return &[];
    };
    if last.as_ref().is_some_and(|old| Arc::ptr_eq(&old.0, &image.0) && (old.1, old.2) == (image.1, image.2)) {
        return &[];
    }
    *last = Some(image.clone());
    &image.0
}

/// What a present that would only repeat the last picture does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Repeats {
    Show,
    /// Left out while the GPU has not finished the last present: one more picture queued behind it
    /// only fills the swapchain, and the present call then holds the game up.
    SkipWhileBehind,
    Skip,
}

impl Repeats {
    /// From `CALAMANSI_SKIP_REPEATS`.
    pub(crate) fn from_switch(value: &str) -> Self {
        match value {
            "1" => Repeats::SkipWhileBehind,
            "2" => Repeats::Skip,
            _ => Repeats::Show,
        }
    }
}

/// How many times one window's surface is made again after present errors.
pub(crate) const REBUILDS: u32 = 3;

/// Makes a window's surface again after `error`, as often as the window has tries left, or says why not.
pub(crate) fn rebuild(
    tries: &mut u32,
    what: &str,
    mut error: String,
    mut make: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    while *tries < REBUILDS {
        *tries += 1;
        log::warn!("{what}: {error}; making its surface again ({tries}/{REBUILDS})");
        match make() {
            Ok(()) => return Ok(()),
            Err(again) => error = again,
        }
    }
    Err(error)
}

/// Deletes the pipelines kept for the game built in `build_dir`, and says how many bytes went.
/// The game must be closed, since it writes them once more as it closes.
pub fn clear_shader_cache(build_dir: &Path) -> std::io::Result<u64> {
    let cache = crate::precompile::pipeline_cache_path(build_dir);
    let mut freed = 0;
    for file in [cache.clone(), cache.with_extension("keys"), cache.with_extension("precompiled")] {
        match std::fs::metadata(&file) {
            Ok(meta) => {
                std::fs::remove_file(&file)?;
                freed += meta.len();
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(freed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_cpu_picture_is_reused() {
        let mut last = None;
        let image = (Arc::new(vec![1; 16]), 2, 2);
        assert_eq!(cpu_pixels(&mut last, Some(&image)), image.0.as_slice());
        assert!(cpu_pixels(&mut last, Some(&image)).is_empty());
        let resized = (image.0.clone(), 4, 1);
        assert_eq!(cpu_pixels(&mut last, Some(&resized)), image.0.as_slice());
        let changed = (Arc::new(vec![1; 16]), 4, 1);
        assert_eq!(cpu_pixels(&mut last, Some(&changed)), changed.0.as_slice());
        // a picture from the GPU, or a hidden screen, in between: uploaded again
        assert!(cpu_pixels(&mut last, None).is_empty());
        assert_eq!(cpu_pixels(&mut last, Some(&changed)), changed.0.as_slice());
    }

    #[test]
    fn a_window_gets_three_new_surfaces_in_all() {
        let mut tries = 0;
        let mut made = 0;
        assert!(rebuild(&mut tries, "test", "lost".into(), || {
            made += 1;
            if made == 2 { Ok(()) } else { Err("no".into()) }
        })
        .is_ok());
        assert_eq!((tries, made), (2, 2));
        assert_eq!(rebuild(&mut tries, "test", "lost".into(), || Err("still no".into())), Err("still no".into()));
        assert_eq!(rebuild(&mut tries, "test", "lost".into(), || panic!("no try is left")), Err("lost".into()));
    }

    #[test]
    fn clearing_the_shader_cache_leaves_the_build() {
        let dir = std::env::temp_dir().join(format!("ctr-shader-cache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, size) in [("vk_pipeline_cache.bin", 5), ("vk_pipeline_cache.keys", 3), ("manifest.json", 7)] {
            std::fs::write(dir.join(name), vec![0; size]).unwrap();
        }
        assert_eq!(clear_shader_cache(&dir).unwrap(), 8);
        assert_eq!(clear_shader_cache(&dir).unwrap(), 0);
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(left, ["manifest.json"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
