//! HD movies made from the player's own video of a game's anime movies (a disc rip or an upload, any size, rate or
//! framing) and the game's own movies in their ROM: what zakuro_gpu::movie draws in place of the game's frames
//! (`<name>.thumbs`, `<name>.h264`, `<name>.units`, `movies.json`).
//!
//! 1. the game's movies (every .moflex under its romfs movie/ folder, movie/A/s07.moflex named A_s07) are read from
//!    the ROM as a 20x12 thumbnail of every frame;
//! 2. one pass over the whole video at 6 pictures a second finds the black bars, how the game's 5:3 picture sits in
//!    the video and every place each movie may start, by the game's own frames; the best places are claimed first,
//!    one movie to a stretch of video, so versions of a movie that differ in a few scenes each get their own. a movie
//!    not in the video is left out;
//! 3. per movie, its stretch of the video at full rate is matched picture by picture, and pairs of frames where the
//!    video shows something else keep the game's own picture;
//! 4. the pictures, cropped and scaled to 1600x960, are encoded by the platform, one access unit a pair, then decoded
//!    back and checked against the game.
//!
//! From 3comp's importer (https://github.com/teton-dev/3comp, crates/zakuro-android/src/hd_import.rs, MIT).

mod clip;
mod ffmpeg;
mod locate;
mod matching;
mod search;
mod thumb;

use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use zakuro_fs::romfs::{FileEntry, RomFs};

pub use clip::ClipWriter;
pub use ffmpeg::unavailable;

use ffmpeg::{Format, Pictures, Source};
use locate::{distance, movie_names, Thumb, TH, TW};
use matching::{decide, walk, WINDOW};
use thumb::thumb;

/// the HD pictures' size, 4 times the game's 400x240, and the texture they are drawn as.
pub const PICTURE: (usize, usize) = (1600, 960);
const CANVAS: (usize, usize) = (2048, 1024);

/// the titles whose movies are known to work, see the file.
const TITLES: &str = include_str!("../../../profiles/games/hd_movies.tsv");

/// whether a title's movies can be replaced.
pub fn supports(title_id_hex: &str) -> bool {
    TITLES.lines().filter(|line| !line.starts_with('#')).any(|line| line.split('\t').next().is_some_and(|id| id.eq_ignore_ascii_case(title_id_hex)))
}

/// where an import says how far it is, and hears that it should stop.
pub struct Progress<'a> {
    pub say: &'a dyn Fn(String),
    pub cancel: &'a AtomicBool,
}

impl Progress<'_> {
    fn say(&self, text: impl Into<String>) {
        (self.say)(text.into());
    }

    fn check(&self) -> Result<(), String> {
        match self.cancel.load(Ordering::Acquire) {
            true => Err("Cancelled.".into()),
            false => Ok(()),
        }
    }
}

/// the platform's H.264 encoder, writing a clip: no B-frames, and a key frame every second or so.
pub trait Encoder {
    /// takes a packed NV12 picture of size PICTURE.
    fn push(&mut self, nv12: &[u8]) -> Result<(), String>;
    /// ends the clip; how many pictures it has.
    fn finish(self: Box<Self>) -> Result<usize, String>;
}

/// makes an encoder that writes into a clip.
pub type OpenEncoder<'a> = &'a dyn Fn(ClipWriter) -> Result<Box<dyn Encoder>, String>;

/// every .moflex under the romfs movie/ folder, subfolders too: (path under movie/, entry), by path.
fn rom_movies(romfs: &RomFs) -> Result<Vec<(String, FileEntry)>, String> {
    let mut dir = romfs.root().map_err(|e| format!("The game's RomFS can't be read: {e}"))?;
    // the contents hang off a nameless folder under the root, as RomFs::lookup steps through
    if let Some((_, nameless)) = romfs.subdirs(&dir).into_iter().find(|(_, d)| d.name.is_empty()) {
        dir = nameless;
    }
    let (_, movie) = romfs.subdirs(&dir).into_iter().find(|(_, d)| d.name.eq_ignore_ascii_case("movie")).ok_or("The game has no movie folder.")?;
    let mut found = Vec::new();
    let mut folders = vec![(String::new(), movie)];
    while let Some((prefix, folder)) = folders.pop() {
        for (_, file) in romfs.files(&folder) {
            if file.name.to_ascii_lowercase().ends_with(".moflex") {
                found.push((format!("{prefix}{}", file.name), file));
            }
        }
        folders.extend(romfs.subdirs(&folder).into_iter().map(|(_, d)| (format!("{prefix}{}/", d.name), d)));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    if found.is_empty() {
        return Err("The game's movie folder has no movies.".into());
    }
    Ok(found)
}

/// the game's movies: their names and a thumbnail of every frame. each is decoded where it is in the game file.
fn game_movies(rom: &Path, progress: &Progress) -> Result<(Vec<String>, Vec<Vec<Thumb>>), String> {
    let title = zakuro_fs::Title::load(rom).map_err(|e| format!("The game file can't be read: {e}"))?;
    let romfs = title.romfs.as_ref().ok_or("The game has no RomFS.")?;
    let files = rom_movies(romfs)?;
    let names = movie_names(&files.iter().map(|f| f.0.clone()).collect::<Vec<_>>())?;
    let game = File::open(rom).map_err(|e| format!("The game file can't be read: {e}"))?;
    let size = game.metadata().map_err(|e| format!("The game file can't be read: {e}"))?.len();
    let mut movies = Vec::new();
    for (i, ((_, entry), name)) in files.iter().zip(&names).enumerate() {
        progress.say(format!("Reading the game's movies ({} of {})…", i + 1, names.len()));
        let start = romfs.file_data_offset(entry);
        // read to its end it would only seem a shorter movie
        if start.checked_add(entry.data_size).is_none_or(|end| end > size) {
            return Err("The game file is cut short.".into());
        }
        let movie = Source::part(&game, start, entry.data_size)?;
        let mut pictures = Pictures::open(&movie, 0.0, "scale=400:240:flags=area", 400, 240, Format::Rgb).map_err(|e| format!("The game's {name}: {e}"))?;
        let mut thumbs = Vec::new();
        while pictures.next()?.is_some() {
            progress.check()?;
            thumbs.push(thumb(&pictures.picture));
        }
        if thumbs.is_empty() {
            return Err(format!("The game's {name} has no pictures."));
        }
        movies.push(thumbs);
    }
    log::info!("HD movie import: the game has {} movies, {} frames", names.len(), movies.iter().map(Vec::len).sum::<usize>());
    Ok((names, movies))
}

/// the rectangle as FFmpeg's crop takes it: inside the frame, and of an even size.
fn crop_rect((x, y, width, height): (f64, f64, f64, f64), frame_width: usize, frame_height: usize) -> (usize, usize, usize, usize) {
    let even = |size: f64, frame: usize| ((size / 2.0).round() as usize).clamp(1, frame / 2) * 2;
    let width = even(width, frame_width);
    let height = even(height, frame_height);
    let x = (x.round() as usize).min(frame_width - width);
    let y = (y.round() as usize).min(frame_height - height);
    (x, y, width, height)
}

/// makes the HD movies of the game in `rom` from the player's `video` into the folder `out`. a summary, or what went
/// wrong, for the player.
pub fn import(rom: &Path, video: &File, out: &Path, encoder: OpenEncoder, progress: &Progress) -> Result<String, String> {
    let started = Instant::now();
    if let Some(why) = unavailable() {
        return Err(why);
    }
    progress.say("Reading your video…");
    let video = &Source::whole(video).map_err(|e| format!("The video can't be read: {e}"))?;
    let v = ffmpeg::info(video)?;
    log::info!("HD movie import: {}x{}, {} pictures a second{}, {:.0} s", v.width, v.height, v.fps, if v.interlaced { " (deinterlaced)" } else { "" }, v.seconds);
    let pre = if v.interlaced { "bwdif=mode=send_field," } else { "" };
    let (names, game) = game_movies(rom, progress)?;
    let located = search::locate(&names, &game, video, pre, &v, progress)?;
    if located.starts.iter().all(Option::is_none) {
        return Err("None of the game's movies were found in this video.".into());
    }
    progress.say("Measuring how the picture sits in your video…");
    let rect = search::refine(&game, video, pre, &v, &located, progress)?;
    let (x, y, width, height) = crop_rect(rect, v.width, v.height);
    let crop = format!("{pre}crop={width}:{height}:{x}:{y}");
    let small = format!("{crop},scale=400:240:flags=area");
    let large = format!("{crop},scale={}:{}:flags=lanczos", PICTURE.0, PICTURE.1);
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let mut index = Vec::new();
    let (mut total_hd, mut total_pairs, mut found) = (0usize, 0usize, 0usize);
    let mut worst = 1.0f64;
    for ((name, g), start) in names.iter().zip(&game).zip(&located.starts) {
        progress.check()?;
        let pairs = g.len().div_ceil(2);
        let thumbs: Vec<u8> = g.iter().flatten().map(|v| v.round().clamp(0.0, 255.0) as u8).collect();
        std::fs::write(out.join(format!("{name}.thumbs")), thumbs).map_err(|e| e.to_string())?;
        let mut hd = vec![false; pairs];
        if let Some(start) = *start {
            found += 1;
            progress.say(format!("Matching {name} ({found} found so far)…"));
            let first = (start - WINDOW).max(0.0);
            let lead = start - first;
            let count = ((lead + pairs as f64 / 30.0 + WINDOW) * v.fps).ceil() as usize;
            let mut pictures = Pictures::open(video, first, &small, 400, 240, Format::Rgb)?;
            let mut r = Vec::with_capacity(count);
            while r.len() < count && pictures.next()?.is_some() {
                progress.check()?;
                r.push(thumb(&pictures.picture));
            }
            drop(pictures);
            if !r.is_empty() {
                let source = walk(g, &r, lead, pairs, v.fps);
                let (matched, fit, median) = decide(g, &r, &source, pairs);
                hd = matched;
                let hd_count = hd.iter().filter(|h| **h).count();
                log::info!("HD movie import: {name} at {start:.2} s, brightness x{:.2}{:+.1}, median {median:.2}, HD {hd_count}/{pairs}", fit.0, fit.1);
                let base = out.join(name);
                let pictures = Pictures::open(video, first, &large, PICTURE.0, PICTURE.1, Format::Nv12)?;
                encode(name, pictures, &source, encoder(ClipWriter::create(&base)?)?, progress)?;
                progress.say(format!("Checking {name}…"));
                let right = check(&base.with_extension("h264"), g, &hd, fit, progress)?;
                log::info!("HD movie import: check {name}: {:.1}% of HD pairs at their own frame", right * 100.0);
                worst = worst.min(right);
                total_hd += hd_count;
                total_pairs += pairs;
            }
        }
        index.push(serde_json::json!({"name": name, "frames": g.len(), "hd": hd}));
    }
    // last, and by a rename, so that a folder with it is whole
    let json = serde_json::json!({"canvas": [CANVAS.0, CANVAS.1], "picture": [PICTURE.0, PICTURE.1], "thumb": [TW, TH], "movies": index});
    let part = out.join("movies.json.part");
    std::fs::write(&part, json.to_string()).and_then(|()| std::fs::rename(&part, out.join("movies.json"))).map_err(|e| e.to_string())?;
    Ok(format!(
        "{found} of {} movies found in your video; {total_hd} of {total_pairs} moments in HD ({:.1}%). Checked: at least {:.0}% of HD pictures are their own moment. Took {:.0} min.",
        names.len(),
        100.0 * total_hd as f64 / total_pairs.max(1) as f64,
        worst * 100.0,
        started.elapsed().as_secs_f64() / 60.0
    ))
}

/// encodes the video's picture chosen for each pair (`source`, never going back) into the movie's clip.
fn encode(name: &str, mut pictures: Pictures, source: &[usize], mut encoder: Box<dyn Encoder>, progress: &Progress) -> Result<(), String> {
    let pairs = source.len();
    let (mut wanted, mut at) = (0usize, 0usize);
    while wanted < pairs && pictures.next()?.is_some() {
        progress.check()?;
        while wanted < pairs && source[wanted] == at {
            encoder.push(&pictures.picture)?;
            wanted += 1;
            if wanted % 150 == 0 {
                progress.say(format!("Encoding {name}… {wanted} of {pairs} pictures"));
            }
        }
        at += 1;
    }
    // past the video's end, black: Y 16, U and V 128
    let mut black = vec![16u8; PICTURE.0 * PICTURE.1 * 3 / 2];
    black[PICTURE.0 * PICTURE.1..].fill(128);
    for _ in wanted..pairs {
        progress.check()?;
        encoder.push(&black)?;
    }
    match encoder.finish()? {
        written if written == pairs => Ok(()),
        written => Err(format!("{name}: the encoder gave {written} pictures for {pairs}")),
    }
}

/// decodes a clip back: the share of HD pairs whose picture is nearest its own pair's frame (or as near as the pairs
/// either side, as still pictures are).
fn check(clip: &Path, g: &[Thumb], hd: &[bool], fit: (f32, f32), progress: &Progress) -> Result<f64, String> {
    let opened = File::open(clip).map_err(|e| format!("{}: {e}", clip.display()))?;
    let mut pictures = Pictures::open(&Source::whole(&opened)?, 0.0, "scale=400:240:flags=area", 400, 240, Format::Rgb)?;
    let (mut count, mut right, mut checked) = (0usize, 0usize, 0usize);
    while pictures.next()?.is_some() {
        progress.check()?;
        let i = count;
        count += 1;
        if !hd.get(i).copied().unwrap_or(false) {
            continue;
        }
        let t = thumb(&pictures.picture).map(|v| (v * fit.0 + fit.1).clamp(0.0, 255.0));
        let d = |j: usize| distance(&t, &g[2 * j]);
        let near = [i.checked_sub(1), Some(i + 1).filter(|&j| 2 * j < g.len())].into_iter().flatten().map(d).fold(f32::INFINITY, f32::min);
        right += (d(i) <= near + 0.25) as usize;
        checked += 1;
    }
    if count != hd.len() {
        return Err(format!("{}: {count} pictures decoded back for {} pairs", clip.display(), hd.len()));
    }
    Ok(if checked == 0 { 1.0 } else { right as f64 / checked as f64 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_dimensions_and_offsets_stay_inside_the_video() {
        assert_eq!(crop_rect((0.0, 0.0, 1920.0 * 1.03, 1080.0 * 1.03), 1920, 1080), (0, 0, 1920, 1080));
        assert_eq!(crop_rect((-12.4, 5.6, 1925.0, 1082.0), 1920, 1080), (0, 0, 1920, 1080));
        assert_eq!(crop_rect((6.0, 7.0, 853.0, 481.0), 853, 481), (1, 1, 852, 480));
        assert_eq!(crop_rect((-10.0, 1000.0, 400.0, 240.0), 853, 481), (0, 241, 400, 240));
        assert_eq!(crop_rect((0.0, 0.0, 1.0, 1.0), 2, 2), (0, 0, 2, 2));
    }

    #[test]
    fn titles_are_read_from_the_profiles() {
        assert!(supports("00040000000A0500") && supports("000400000009f100"));
        assert!(!supports("0004000000030800") && !supports("") && !supports("# Titles whose own movies"));
        for line in TITLES.lines().filter(|line| !line.starts_with('#')) {
            let id = line.split('\t').next().unwrap();
            assert!(id.len() == 16 && u64::from_str_radix(id, 16).is_ok(), "{line}");
        }
    }
}
