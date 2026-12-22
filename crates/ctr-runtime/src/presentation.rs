//! What a present can leave out, how a failed surface is made again, and how fast the game itself
//! runs (3comp's presentation.rs, pacing.rs and rebuild_second).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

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

/// The console's clock, in cycles a second.
const CLOCK: f64 = 268_111_856.0;

/// Counters that only grow, read together.
#[derive(Clone, Copy, Default)]
pub(crate) struct Counts {
    /// guest cycles
    pub cycles: u64,
    /// pictures the game handed over (`zakuro_core::GAME_FRAMES`)
    pub game: u64,
    /// different pictures put up (`zakuro_core::DISTINCT_PICTURES`)
    pub distinct: u64,
    /// presents, repeats included
    pub presents: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Rates {
    /// different pictures a second; the game's own count while the CPU draws the screens, which
    /// the engine does not tell apart
    pub fps: f32,
    pub present_fps: f32,
    /// 100 at the console's speed
    pub speed_pct: f32,
}

/// Rates over windows of half a second.
pub(crate) struct RateWindow {
    since: Instant,
    from: Counts,
}

impl RateWindow {
    pub(crate) fn new(now: Instant, from: Counts) -> Self {
        RateWindow { since: now, from }
    }

    /// The rates of the window that ends now, none while it goes on.
    pub(crate) fn roll(&mut self, now: Instant, counts: Counts) -> Option<Rates> {
        let elapsed = now.duration_since(self.since);
        if elapsed < Duration::from_millis(500) {
            return None;
        }
        // a loaded state can set the cycles back
        let rate = |to: u64, from: u64| to.saturating_sub(from) as f64 / elapsed.as_secs_f64();
        let distinct = rate(counts.distinct, self.from.distinct);
        let game = rate(counts.game, self.from.game);
        let rates = Rates {
            fps: if distinct > 0.0 { distinct } else { game } as f32,
            present_fps: rate(counts.presents, self.from.presents) as f32,
            speed_pct: (rate(counts.cycles, self.from.cycles) / CLOCK * 100.0) as f32,
        };
        *self = RateWindow::new(now, counts);
        Some(rates)
    }
}

/// Deletes the pipelines kept for the game built in `build_dir`, and says how many bytes went.
/// The game must be closed, since it writes them once more as it closes.
pub fn clear_shader_cache(build_dir: &Path) -> std::io::Result<u64> {
    let cache = build_dir.join(crate::PIPELINE_CACHE);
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
    fn a_30_fps_game_reads_30_at_full_speed() {
        let start = Instant::now();
        let mut window = RateWindow::new(start, Counts::default());
        let second = Counts { cycles: CLOCK as u64, game: 30, distinct: 30, presents: 60 };
        assert_eq!(window.roll(start + Duration::from_millis(400), second), None);
        let rates = window.roll(start + Duration::from_secs(1), second).unwrap();
        assert_eq!(rates, Rates { fps: 30.0, present_fps: 60.0, speed_pct: 100.0 });
        // screens the CPU draws, at half speed
        let next = Counts { cycles: second.cycles + CLOCK as u64 / 2, game: 45, ..second };
        let rates = window.roll(start + Duration::from_secs(2), next).unwrap();
        assert_eq!(rates, Rates { fps: 15.0, present_fps: 0.0, speed_pct: 50.0 });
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
