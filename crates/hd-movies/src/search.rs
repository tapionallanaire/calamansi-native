//! Finding the game's movies in the player's video: one pass over it at 6 pictures a second (locate), then the exact
//! rectangle the game's picture is (refine).

use crate::ffmpeg::{Format, Info, Pictures, Source};
use crate::locate::{candidates, claim, distance, normalized, spread, Candidate, Claimed, Thumb, COARSE_FPS, THUMB};
use crate::thumb::{luma_plane, Integral};
use crate::Progress;

const COARSE_WIDTH: usize = 160;
/// game frames a movie is located by
const SAMPLES: usize = 30;

pub struct Located {
    /// each movie's start in the video, seconds; none when it isn't there
    pub starts: Vec<Option<f64>>,
    /// the video's rectangle the game's picture is: x, y, width, height
    rect: (f64, f64, f64, f64),
}

pub fn locate(names: &[String], game: &[Vec<Thumb>], video: &Source, pre: &str, v: &Info, progress: &Progress) -> Result<Located, String> {
    let (cw, ch) = (COARSE_WIDTH, ((v.height as f64 * COARSE_WIDTH as f64 / v.width as f64 / 2.0).round() as usize * 2).max(2));
    let mut pictures = Pictures::open(video, 0.0, &format!("{pre}scale={cw}:{ch}:flags=area"), cw, ch, Format::Rgb)?;
    // ponytail: the whole pass is kept in memory, 0.3 GB an hour of 16:9 video, as the black bars are only known at
    // its end; a second pass over the video would do without
    let (mut planes, mut times) = (Vec::new(), Vec::new());
    let mut next = 0.0;
    while let Some(at) = pictures.next()? {
        progress.check()?;
        if at + 1e-6 < next {
            continue;
        }
        next = at + 1.0 / COARSE_FPS;
        planes.push(luma_plane(&pictures.picture));
        times.push(at);
        if planes.len() % 60 == 0 {
            progress.say(format!("Looking through your video… {:.0} of {:.0} s", at, v.seconds));
        }
    }
    drop(pictures);
    if planes.is_empty() {
        return Err("The video has no pictures.".into());
    }
    // black bars: rows and columns never brighter than black
    let mut bright = vec![false; cw * ch];
    for plane in &planes {
        for (b, &p) in bright.iter_mut().zip(plane) {
            *b |= p > 32;
        }
    }
    let rows: Vec<usize> = (0..ch).filter(|&y| (0..cw).any(|x| bright[y * cw + x])).collect();
    let cols: Vec<usize> = (0..cw).filter(|&x| (0..ch).any(|y| bright[y * cw + x])).collect();
    let (Some(&top), Some(&bottom), Some(&left), Some(&right)) = (rows.first(), rows.last(), cols.first(), cols.last()) else {
        return Err("The video is black throughout.".into());
    };
    let (ax, ay, aw, ah) = (left as f64, top as f64, (right + 1 - left) as f64, (bottom + 1 - top) as f64);
    let shapes = [("sides cropped", ah * 5.0 / 3.0, ah), ("top and bottom cropped", aw, aw * 3.0 / 5.0), ("squeezed", aw, ah)];
    // the game's frames to find: textured eye-0 frames spread over each movie
    let samples: Vec<Vec<(usize, Thumb)>> = game
        .iter()
        .map(|g| {
            let eye: Vec<usize> = (0..g.len()).step_by(2).filter(|&f| spread(&g[f]) > 20.0).collect();
            let count = SAMPLES.min(eye.len());
            (0..count)
                .map(|i| eye[if count > 1 { i * (eye.len() - 1) / (count - 1) } else { 0 }])
                .filter_map(|f| normalized(&g[f]).map(|n| (f, n)))
                .collect()
        })
        .collect();
    let flat = [99f32; THUMB];
    let mut best: Option<(f32, &str, (f64, f64, f64, f64), Vec<Thumb>)> = None;
    for (shape, sw, sh) in shapes {
        if sw > aw + 1.0 || sh > ah + 1.0 {
            continue;
        }
        progress.check()?;
        let (x, y) = (ax + (aw - sw) / 2.0, ay + (ah - sh) / 2.0);
        let thumbs: Vec<Thumb> = planes.iter().map(|p| normalized(&Integral::new(p, cw, ch).thumb(x, y, sw, sh)).unwrap_or(flat)).collect();
        let mut nearest: Vec<f32> = samples
            .iter()
            .flatten()
            .map(|(_, t)| thumbs.iter().map(|r| distance(r, t)).fold(f32::INFINITY, f32::min))
            .collect();
        nearest.sort_by(f32::total_cmp);
        let score = nearest.get(nearest.len() / 2).copied().unwrap_or(f32::INFINITY);
        log::info!("HD movie import: the game's picture {shape}: median distance {score:.3}");
        if best.as_ref().is_none_or(|b| score < b.0) {
            best = Some((score, shape, (x, y, sw, sh), thumbs));
        }
    }
    let (_, shape, (x, y, sw, sh), thumbs) = best.ok_or("The video's pictures can't hold the game's.")?;
    drop(planes);
    let mut found: Vec<Candidate> = Vec::new();
    for (m, s) in samples.iter().enumerate() {
        progress.check()?;
        let here = candidates(m, s, &thumbs, &times, &game[m]);
        if here.is_empty() {
            log::info!("HD movie import: {} not found", names[m]);
        }
        for c in &here {
            log::info!("HD movie import: {} may start at {:.2} s ({} of {} frames agree, all frames {:.3})", names[m], c.start, c.agree, s.len(), c.score);
        }
        found.extend(here);
    }
    let lengths: Vec<f64> = game.iter().map(|g| g.len() as f64 / 60.0).collect();
    let Claimed { starts, passed } = claim(&found, &lengths);
    for (m, start, other) in passed {
        log::info!("HD movie import: {} not at {start:.2} s, {} matches it better", names[m], names[other]);
    }
    for (name, start) in names.iter().zip(&starts) {
        match start {
            Some(start) => log::info!("HD movie import: start {name} {start:.2}"),
            None => log::info!("HD movie import: start {name} none"),
        }
    }
    let (fx, fy) = (v.width as f64 / cw as f64, v.height as f64 / ch as f64);
    let rect = (x * fx, y * fy, sw * fx, sh * fy);
    log::info!("HD movie import: the game's picture is {shape}, {:.0}x{:.0} at ({:.0}, {:.0})", rect.2, rect.3, rect.0, rect.1);
    Ok(Located { starts, rect })
}

/// the rectangle within a few percent of the first guess that matches the game's frames best.
pub fn refine(game: &[Vec<Thumb>], video: &Source, pre: &str, v: &Info, located: &Located, progress: &Progress) -> Result<(f64, f64, f64, f64), String> {
    let (x, y, sw, sh) = located.rect;
    let steps = [-0.01, -0.005, 0.0, 0.005, 0.01];
    let mut tries: Vec<(f64, f64, f64)> = Vec::new();
    for i in 0..17 {
        for &dx in &steps {
            for &dy in &steps {
                tries.push((0.95 + 0.005 * i as f64, dx, dy));
            }
        }
    }
    let mut totals = vec![0f64; tries.len()];
    let mut used = 0;
    for (m, start) in located.starts.iter().enumerate() {
        let Some(start) = start else { continue };
        if used >= 6 {
            break;
        }
        let g = &game[m];
        let f = (0..g.len()).step_by(2).max_by(|&a, &b| spread(&g[a]).total_cmp(&spread(&g[b]))).unwrap_or(0);
        let Some(t) = normalized(&g[f]) else { continue };
        let mut best = vec![f64::INFINITY; tries.len()];
        let mut pictures = Pictures::open(video, (start + f as f64 / 60.0 - 0.25).max(0.0), &format!("{pre}null"), v.width, v.height, Format::Rgb)?;
        for _ in 0..30 {
            progress.check()?;
            if pictures.next()?.is_none() {
                break;
            }
            let plane = luma_plane(&pictures.picture);
            let whole = Integral::new(&plane, v.width, v.height);
            for (i, &(s, dx, dy)) in tries.iter().enumerate() {
                let (cw, chh) = (sw * s, sh * s);
                let (cx, cy) = (x + (sw - cw) / 2.0 + dx * sw, y + (sh - chh) / 2.0 + dy * sh);
                if let Some(n) = normalized(&whole.thumb(cx, cy, cw, chh)) {
                    best[i] = best[i].min(distance(&n, &t) as f64);
                }
            }
        }
        for (total, b) in totals.iter_mut().zip(best) {
            *total += b;
        }
        used += 1;
    }
    if used == 0 {
        return Ok(located.rect);
    }
    let (s, dx, dy) = tries[totals.iter().enumerate().min_by(|a, b| a.1.total_cmp(b.1)).unwrap().0];
    let (cw, chh) = (sw * s, sh * s);
    let rect = (x + (sw - cw) / 2.0 + dx * sw, y + (sh - chh) / 2.0 + dy * sh, cw, chh);
    log::info!("HD movie import: refined to {:.0}x{:.0} at ({:.0}, {:.0}) from {used} movies", rect.2, rect.3, rect.0, rect.1);
    Ok(rect)
}
