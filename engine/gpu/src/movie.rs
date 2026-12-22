//! HD movies: the player's own HD copy of a title's pre-rendered movies, drawn
//! in place of the frames the title decodes and converts through y2r into a
//! texture, while those frames are on screen.
//!
//! The movies folder (a title's mods/<id>/movies) is made by an importer from
//! the player's own video and holds, for each movie the title has:
//! - `<name>.thumbs`, a 20x12 thumbnail of every frame the title converts,
//!   both eyes, 240 bytes each, which tells which movie and frame a texture is;
//! - `<name>/<pair>.png`, the HD picture shown for frames 2*pair and
//!   2*pair+1, the two eyes of a stereoscopic movie, absent where the
//!   player's video has no picture for it (a fade an uploader put in, say);
//! - `movies.json`, the movies in order with their sizes;
//! - or, in place of the PNGs, `<name>.h264` and `<name>.units`, the
//!   pictures as one video, decoded by the platform's decoder, see video.rs.
//!
//! A movie frame is a 512x256 RGB8 texture with the picture upright in its
//! top-left 400x240, as Fire Emblem Awakening converts them. The HD picture
//! is placed the same way in a canvas the same multiple of 512x256, so that
//! the title's own texture coordinates draw it as they drew the frame.
//!
//! Nothing here holds a title's movies: they come from the player.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError, RwLock};

use crate::pack::{Level, Picture};

mod video;
pub use video::{rgba, set_decoder, Decoder, Opener, Yuv};

/// the size of the texture a movie frame is converted into, and of the
/// picture in its top-left corner.
const TEXTURE: (u32, u32) = (512, 256);
const SHOWN: (usize, usize) = (400, 240);
/// thumbnails are the mean of 20x20 blocks of the picture's luma.
const BLOCK: usize = 20;
const THUMB: usize = (SHOWN.0 / BLOCK) * (SHOWN.1 / BLOCK);

/// how far a thumbnail may be from a frame's, in mean luma steps, to be it:
/// a frame matches its own at well under 1, the next frame along at 1 to 3.
const NEAR: f32 = 2.5;
/// as far again near the frame last matched, where nothing else is looked at.
const NEAR_LOCKED: f32 = 3.0;
/// thumbnails flatter than this, a fade's black or white, tell nothing.
const FLAT: f32 = 3.0;
/// pairs of frames tried around the last one matched, behind it and ahead.
const BEHIND: u32 = 3;
const AHEAD: u32 = 15;
/// how much farther than the nearest the pair locked or the next may be
/// and still be kept.
const KEEP: f32 = 0.5;
/// textures in a row that match nothing near the last frame before it is
/// looked for everywhere again.
const MISSES: u32 = 12;
/// HD pictures kept read, and how many ahead of the one drawn are read.
const KEPT: usize = 16;
const READ_AHEAD: u32 = 6;
/// the largest movies.json read; a real one is tens of KiB.
const MAX_INDEX_BYTES: u64 = 16 << 20;
/// the largest multiple of the movies' 400x240 the HD pictures may be,
/// 3200x1920: the importers make 4, and each picture kept is its size.
const MAX_SCALE: u32 = 8;
/// the longest movie name, see plain_name.
const MAX_NAME: usize = 64;

/// one HD picture, ready for the GPU, told apart by id: the picture alone,
/// which the renderer puts in the top-left of an image the size of canvas.
pub struct Frame {
    pub id: u64,
    pub picture: Arc<Picture>,
    pub canvas: (u32, u32),
}

struct Movie {
    name: String,
    /// thumbnails of each frame, THUMB values each.
    thumbs: Vec<u8>,
    /// whether each pair of frames has an HD picture.
    hd: Vec<bool>,
    /// the pictures as video, when there is one and a decoder for it.
    clip: Option<video::Clip>,
}

impl Movie {
    /// pairs of frames, the last one alone when there is an odd one out.
    fn pairs(&self) -> usize {
        (self.thumbs.len() / THUMB).div_ceil(2)
    }
}

pub struct Movies {
    dir: PathBuf,
    movies: Vec<Movie>,
    /// the canvas the picture goes in, and the picture's size.
    canvas: (u32, u32),
    picture: (u32, u32),
    state: Mutex<State>,
    /// pictures read, by movie and pair, and the reader thread's requests.
    read: Arc<Mutex<Read>>,
    reader: Mutex<Option<mpsc::Sender<(usize, u32)>>>,
    /// the thread decoding the video, when the pictures are video.
    player: video::Player,
    /// frames the title converted through y2r, see converted.
    conversions: AtomicU64,
}

#[derive(Default)]
struct State {
    /// the movie and pair of frames last matched, once two matches agreed on it.
    locked: Option<(usize, u32)>,
    /// a match from looking everywhere, waiting for the next to agree.
    pending: Option<(usize, u32)>,
    misses: u32,
    /// conversions counted when the pair locked was last matched.
    matched_at: u64,
    /// the last textures asked about, the movie and pair each was and its
    /// picture, kept alive so their addresses are not those of new texels.
    seen: VecDeque<Seen>,
    /// movie textures drawn as an HD picture, those whose picture was not
    /// decoded yet, and those of pairs with none.
    shown: u64,
    late: u64,
    missed: u64,
    /// textures that matched nothing while a movie was locked, those too
    /// flat to match among them: each is drawn as the game's own frame.
    unmatched: u64,
    flat: u64,
    /// lookups while a movie is locked, those seen before included, and
    /// those answered with no HD picture: draws of the game's own frame.
    lookups: u64,
    own: u64,
    /// the movie and picture last drawn, and lookups drawn with it while
    /// their own picture was late.
    held: Option<(usize, Arc<Frame>)>,
    holds: u64,
}

#[derive(Clone)]
struct Seen {
    texels: Arc<[[u8; 4]]>,
    found: Option<(usize, u32)>,
    frame: Option<Arc<Frame>>,
}

#[derive(Default)]
struct Read {
    pictures: HashMap<(usize, u32), Arc<Frame>>,
    order: VecDeque<(usize, u32)>,
    asked: std::collections::HashSet<(usize, u32)>,
}

#[derive(serde::Deserialize)]
struct Index {
    canvas: (u32, u32),
    picture: (u32, u32),
    movies: Vec<IndexMovie>,
}

#[derive(serde::Deserialize)]
struct IndexMovie {
    name: String,
    frames: usize,
    hd: Vec<bool>,
}

static ACTIVE: RwLock<Option<Arc<Movies>>> = RwLock::new(None);

/// the movies drawn in place of a title's own from now on, or none.
pub fn set(movies: Option<Arc<Movies>>) {
    *ACTIVE.write().unwrap_or_else(PoisonError::into_inner) = movies;
}

/// counts a frame the title converted through y2r: the movie's clock, as
/// a movie's frames are each converted, while a texture the same as the
/// last (both eyes, a still) is one texture, looked up as one.
pub fn converted() {
    if let Some(movies) = ACTIVE.read().unwrap_or_else(PoisonError::into_inner).as_ref() {
        movies.converted();
    }
}

/// the HD picture for a texture, when it is a frame of a movie there is one for.
pub fn frame_for(texels: &Arc<[[u8; 4]]>, width: u32, height: u32) -> Option<Arc<Frame>> {
    if (width, height) != TEXTURE {
        return None;
    }
    let movies = ACTIVE.read().unwrap_or_else(PoisonError::into_inner).clone()?;
    movies.frame_for(texels)
}

impl Movies {
    /// the movies in dir, none when there are none or they can't be read.
    pub fn open(dir: &Path) -> Option<Movies> {
        let index_path = dir.join("movies.json");
        let size = std::fs::metadata(&index_path).ok()?.len();
        if size > MAX_INDEX_BYTES {
            log::warn!("HD movies: {} is {size} bytes, more than {MAX_INDEX_BYTES}", index_path.display());
            return None;
        }
        let text = std::fs::read_to_string(&index_path).ok()?;
        let index: Index = match serde_json::from_str(&text) {
            Ok(index) => index,
            Err(error) => {
                log::warn!("HD movies: {} is not readable, {error}", dir.join("movies.json").display());
                return None;
            }
        };
        let scale = index.picture.0 / SHOWN.0 as u32;
        if scale == 0 || scale > MAX_SCALE || index.picture != (SHOWN.0 as u32 * scale, SHOWN.1 as u32 * scale) || index.canvas != (TEXTURE.0 * scale, TEXTURE.1 * scale) {
            log::warn!("HD movies: pictures of {:?} in {:?} are not a multiple of the frames", index.picture, index.canvas);
            return None;
        }
        let mut movies = Vec::new();
        for movie in index.movies {
            // the name is joined to dir to find the movie's files: one that
            // isn't a plain name could reach outside it
            if !plain_name(&movie.name) {
                log::warn!("HD movies: {:?} is not a movie name ({MAX_NAME} letters, digits, _ or - at most), it is left out", movie.name);
                continue;
            }
            let thumbs_path = dir.join(format!("{}.thumbs", movie.name));
            let thumbs_len = std::fs::metadata(&thumbs_path).map_or(0, |file| file.len());
            if movie.frames.checked_mul(THUMB).is_none_or(|wanted| wanted as u64 != thumbs_len) {
                log::warn!("HD movies: {} has {thumbs_len} bytes of thumbnails for {} frames", movie.name, movie.frames);
                return None;
            }
            let thumbs = std::fs::read(&thumbs_path).unwrap_or_default();
            if thumbs.len() as u64 != thumbs_len {
                log::warn!("HD movies: {} is not readable whole", thumbs_path.display());
                return None;
            }
            let mut hd = movie.hd;
            let clip = match video::decoder().map(|_| video::Clip::open(dir, &movie.name, movie.frames.div_ceil(2), index.picture)) {
                Some(Ok(clip)) => clip,
                Some(Err(error)) => {
                    log::warn!("HD movies: {} plays as the game's own, {error}", movie.name);
                    hd.fill(false);
                    None
                }
                None => None,
            };
            if let Some(clip) = &clip {
                // a video of part of the movie: the rest has no HD picture
                hd.iter_mut().skip(clip.len()).for_each(|hd| *hd = false);
            }
            movies.push(Movie { name: movie.name, thumbs, hd, clip });
        }
        let pictures: usize = movies.iter().map(|movie| movie.hd.iter().filter(|hd| **hd).count()).sum();
        let videos = movies.iter().filter(|movie| movie.clip.is_some()).count();
        log::info!("HD movies: {} movies ({videos} as video), {pictures} pictures of {:?}, from {}", movies.len(), index.picture, dir.display());
        Some(Movies {
            dir: dir.to_owned(),
            movies,
            canvas: index.canvas,
            picture: index.picture,
            state: Mutex::default(),
            read: Arc::default(),
            reader: Mutex::new(None),
            player: video::Player::default(),
            conversions: AtomicU64::new(0),
        })
    }

    fn converted(&self) {
        self.conversions.fetch_add(1, Ordering::Relaxed);
    }

    fn frame_for(self: &Arc<Self>, texels: &Arc<[[u8; 4]]>) -> Option<Arc<Frame>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = state.seen.iter().position(|seen| Arc::ptr_eq(&seen.texels, texels)) {
            let Seen { found, frame, .. } = state.seen[at].clone();
            // a picture late when the texture was first drawn is asked for
            // again while it is the pair on screen, so that the texture is
            // the game's own frame for that one draw alone, not all of them
            let frame = match (frame, found) {
                (None, Some((movie, pair))) if state.locked == found && self.has_picture(movie, pair) => {
                    let frame = self.picture(movie, pair);
                    state.seen[at].frame = frame.clone();
                    frame
                }
                (frame, _) => frame,
            };
            return self.drawn(&mut state, found, frame);
        }
        let was_locked = state.locked.is_some();
        let found = self.identify(&mut state, texels);
        let frame = found.and_then(|(movie, pair)| self.picture(movie, pair));
        match (found, frame.is_some()) {
            (Some(_), true) => state.shown += 1,
            (Some((movie, pair)), false) if self.has_picture(movie, pair) => state.late += 1,
            (Some(_), false) => state.missed += 1,
            (None, _) if was_locked => state.unmatched += 1,
            (None, _) => {}
        }
        if found.is_some() && (state.shown + state.missed + state.late) % 300 == 299 {
            let (seeks, failed) = self.player.seeks();
            log::info!(
                "HD movies: {} textures drawn as HD pictures, {} late, {} with none, {} unmatched while playing ({} flat); {} of {} lookups while playing drawn as the game's own, {} held the last picture; {} conversions; {seeks} seeks{}",
                state.shown,
                state.late,
                state.missed,
                state.unmatched,
                state.flat,
                state.own,
                state.lookups,
                state.holds,
                self.conversions.load(Ordering::Relaxed),
                if failed { ", the video stopped" } else { "" }
            );
        }
        if state.seen.len() == 4 {
            state.seen.pop_front();
        }
        state.seen.push_back(Seen { texels: texels.clone(), found, frame: frame.clone() });
        self.drawn(&mut state, found, frame)
    }

    /// what a texture found to be a pair is drawn with: its picture, or,
    /// while it is late, the last picture drawn of the same movie, held as
    /// a video player holds its last picture when the next is not decoded
    /// yet, rather than the game's own frame for a draw or two between HD
    /// ones. counted for the stats.
    fn drawn(&self, state: &mut State, found: Option<(usize, u32)>, frame: Option<Arc<Frame>>) -> Option<Arc<Frame>> {
        let frame = match (frame, found) {
            (Some(frame), Some((movie, _))) => {
                state.held = Some((movie, frame.clone()));
                Some(frame)
            }
            // only while the movie is still locked: a picture of an earlier
            // play of it is no stand-in for this one
            (None, Some((movie, pair))) if self.has_picture(movie, pair) => match &state.held {
                Some((held_movie, held)) if *held_movie == movie && state.locked.is_some_and(|(locked, _)| locked == movie) => {
                    state.holds += 1;
                    Some(held.clone())
                }
                _ => None,
            },
            (frame, _) => frame,
        };
        if state.locked.is_some() {
            state.lookups += 1;
            state.own += frame.is_none() as u64;
        }
        frame
    }

    /// which movie and pair of frames the texture is, once sure. the movie
    /// goes on a pair every two conversions (see converted), so the pair the
    /// clock says it is now is kept whenever it is about as near as the
    /// nearest: stills, pans and fades have runs of pairs near enough alike
    /// that nearest alone would wander back and forth through them.
    fn identify(&self, state: &mut State, texels: &[[u8; 4]]) -> Option<(usize, u32)> {
        let Some(thumb) = thumbnail(texels) else {
            if state.locked.is_some() {
                state.flat += 1;
            }
            return None;
        };
        if let Some((movie, at)) = state.locked {
            let pairs = self.movies[movie].pairs();
            let from = at.saturating_sub(BEHIND) as usize;
            // the movie went on a pair every two frames converted since the
            // last match, through textures that matched nothing, were flat,
            // or were the same texture as the last (a still, both eyes)
            let now = self.conversions.load(Ordering::Relaxed);
            let gone = (now.saturating_sub(state.matched_at) / 2).min(pairs as u64) as usize;
            let to = (at as usize + AHEAD as usize + gone + 1).min(pairs);
            let nearest = self.nearest(&thumb, movie, from..to);
            // where the clock says the movie is, or the pair after, as the
            // texture may be drawn before or after its frame's other eye
            let expected = at as usize + gone;
            let predicted = self.nearest(&thumb, movie, expected.min(pairs)..(expected + 2).min(pairs));
            // and never back, when staying is about as near
            let stay = self.nearest(&thumb, movie, at as usize..(at as usize + 1).min(pairs));
            let chosen = match (nearest, predicted, stay) {
                (Some(best), Some(next), _) if next.1 <= best.1 + KEEP => Some(next),
                (Some(best), _, Some(stay)) if best.0 < at && stay.1 <= best.1 + KEEP => Some(stay),
                (best, ..) => best,
            };
            match chosen {
                Some((found, distance)) if distance < NEAR_LOCKED => {
                    log::debug!("HD movies: {} pair {found} after {at}, at {distance:.2}", self.movies[movie].name);
                    state.locked = Some((movie, found));
                    (state.misses, state.matched_at) = (0, now);
                    return Some((movie, found));
                }
                missed => {
                    log::debug!("HD movies: {} after pair {at}, nearest {missed:?}", self.movies[movie].name);
                    state.misses += 1;
                    if state.misses < MISSES {
                        return None;
                    }
                    log::info!("HD movies: lost {} at pair {at} ({} pictures drawn, {} not)", self.movies[movie].name, state.shown, state.missed);
                    state.locked = None;
                    state.misses = 0;
                    state.held = None;
                }
            }
        }
        // everywhere, two matches in a row agreeing before it counts
        let (movie, found, distance) = (0..self.movies.len())
            .filter_map(|movie| {
                let pairs = self.movies[movie].pairs();
                self.nearest(&thumb, movie, 0..pairs).map(|(found, distance)| (movie, found, distance))
            })
            .min_by(|a, b| a.2.total_cmp(&b.2))?;
        log::debug!("HD movies: nearest everywhere {} pair {found} at {distance:.2}", self.movies[movie].name);
        if distance >= NEAR {
            state.pending = None;
            return None;
        }
        let agrees = state.pending.is_some_and(|(was, at)| was == movie && (at..=at + AHEAD).contains(&found));
        state.pending = Some((movie, found));
        if !agrees {
            return None;
        }
        log::info!("HD movies: playing {} from pair {found}", self.movies[movie].name);
        state.locked = Some((movie, found));
        state.pending = None;
        state.held = None;
        state.matched_at = self.conversions.load(Ordering::Relaxed);
        Some((movie, found))
    }

    /// the pair of movie in range nearest the thumbnail, by its nearer eye,
    /// and how near.
    fn nearest(&self, thumb: &[f32; THUMB], movie: usize, pairs: std::ops::Range<usize>) -> Option<(u32, f32)> {
        let thumbs = &self.movies[movie].thumbs;
        let frames = thumbs.len() / THUMB;
        let distance = |frame: usize| {
            let stored = &thumbs[frame * THUMB..(frame + 1) * THUMB];
            stored.iter().zip(thumb).map(|(&a, &b)| (a as f32 - b).abs()).sum::<f32>() / THUMB as f32
        };
        pairs
            .map(|pair| {
                let eyes = (2 * pair..(2 * pair + 2).min(frames)).map(distance);
                (pair as u32, eyes.fold(f32::INFINITY, f32::min))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
    }

    /// whether a pair of frames has an HD picture.
    fn has_picture(&self, movie: usize, pair: u32) -> bool {
        self.movies[movie].hd.get(pair as usize).copied().unwrap_or(false)
    }

    /// the HD picture of a pair of frames, read now if the reader has not
    /// read it yet, and those after it asked for.
    fn picture(self: &Arc<Self>, movie: usize, pair: u32) -> Option<Arc<Frame>> {
        let has = |pair: u32| self.has_picture(movie, pair);
        if self.movies[movie].clip.is_some() {
            return has(pair).then(|| self.player.frame(self, movie, pair)).flatten();
        }
        for ahead in 1..=READ_AHEAD {
            if has(pair + ahead) {
                self.ask(movie, pair + ahead);
            }
        }
        if !has(pair) {
            return None;
        }
        if let Some(frame) = self.read.lock().unwrap_or_else(PoisonError::into_inner).pictures.get(&(movie, pair)) {
            return Some(frame.clone());
        }
        let frame = Arc::new(self.load(movie, pair)?);
        keep(&mut self.read.lock().unwrap_or_else(PoisonError::into_inner), (movie, pair), frame.clone());
        Some(frame)
    }

    /// has the reader thread read a picture, starting the thread the first time.
    fn ask(self: &Arc<Self>, movie: usize, pair: u32) {
        {
            let mut read = self.read.lock().unwrap_or_else(PoisonError::into_inner);
            if read.pictures.contains_key(&(movie, pair)) || !read.asked.insert((movie, pair)) {
                return;
            }
        }
        let mut reader = self.reader.lock().unwrap_or_else(PoisonError::into_inner);
        if reader.is_none() {
            let (send, receive) = mpsc::channel::<(usize, u32)>();
            let movies = Arc::downgrade(self);
            let spawned = std::thread::Builder::new().name("HD movies".into()).spawn(move || {
                while let Ok((movie, pair)) = receive.recv() {
                    let Some(movies) = movies.upgrade() else { return };
                    let frame = movies.load(movie, pair).map(Arc::new);
                    let mut read = movies.read.lock().unwrap_or_else(PoisonError::into_inner);
                    read.asked.remove(&(movie, pair));
                    if let Some(frame) = frame {
                        keep(&mut read, (movie, pair), frame);
                    }
                }
            });
            match spawned {
                Ok(_) => *reader = Some(send),
                Err(error) => log::warn!("HD movies: no thread to read pictures on, {error}"),
            }
        }
        if let Some(send) = reader.as_ref() {
            let _ = send.send((movie, pair));
        }
    }

    /// reads a picture.
    fn load(&self, movie: usize, pair: u32) -> Option<Frame> {
        let path = self.dir.join(&self.movies[movie].name).join(format!("{pair:06}.png"));
        let texels = match read_png(&path, self.picture) {
            Ok(texels) => texels,
            Err(error) => {
                log::warn!("HD movies: {} is not readable, {error}", path.display());
                return None;
            }
        };
        let (width, height) = self.picture;
        let picture = Picture { width, height, texels, levels: vec![Level { offset: 0, width, height }] };
        Some(Frame { id: 1 << 63 | (movie as u64) << 32 | pair as u64, picture: Arc::new(picture), canvas: self.canvas })
    }
}

fn keep(read: &mut Read, key: (usize, u32), frame: Arc<Frame>) {
    if read.pictures.insert(key, frame).is_none() {
        read.order.push_back(key);
    }
    while read.order.len() > KEPT {
        if let Some(old) = read.order.pop_front() {
            read.pictures.remove(&old);
        }
    }
}

/// the thumbnail of the picture in a movie frame's texture, none when it is
/// too flat to tell frames apart by.
fn thumbnail(texels: &[[u8; 4]]) -> Option<[f32; THUMB]> {
    let columns = SHOWN.0 / BLOCK;
    let mut thumb = [0f32; THUMB];
    let mut sums = [0u32; THUMB];
    for y in 0..SHOWN.1 {
        let line = &texels[y * TEXTURE.0 as usize..][..SHOWN.0];
        let base = y / BLOCK * columns;
        for (x, texel) in line.iter().enumerate() {
            sums[base + x / BLOCK] += (77 * texel[0] as u32 + 150 * texel[1] as u32 + 29 * texel[2] as u32) >> 8;
        }
    }
    for (value, sum) in thumb.iter_mut().zip(sums) {
        *value = sum as f32 / (BLOCK * BLOCK) as f32;
    }
    let mean = thumb.iter().sum::<f32>() / THUMB as f32;
    let spread = (thumb.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / THUMB as f32).sqrt();
    (spread >= FLAT).then_some(thumb)
}

/// a movie name: 1 to MAX_NAME ASCII letters, digits, _ or -, so that it is
/// one plain file name on every system (no separator, dot, drive or stream).
fn plain_name(name: &str) -> bool {
    (1..=MAX_NAME).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// a PNG of a size as RGBA8 rows from the top, refused before it is
/// decoded when it is another size.
fn read_png(path: &Path, size: (u32, u32)) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let found = (reader.info().width, reader.info().height);
    if found != size {
        return Err(format!("it is {found:?}, not {size:?}"));
    }
    let mut buffer = vec![0; reader.output_buffer_size().ok_or("too large")?];
    let info = reader.next_frame(&mut buffer).map_err(|e| e.to_string())?;
    let (width, height) = (info.width, info.height);
    let pixels = (width * height) as usize;
    let rgba = match info.color_type {
        png::ColorType::Rgba => buffer[..pixels * 4].to_vec(),
        png::ColorType::Rgb => buffer[..pixels * 3].chunks_exact(3).flat_map(|c| [c[0], c[1], c[2], 0xFF]).collect(),
        png::ColorType::Grayscale => buffer[..pixels].iter().flat_map(|&g| [g, g, g, 0xFF]).collect(),
        other => return Err(format!("{other:?} pictures are not read")),
    };
    Ok(rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texture(shade: impl Fn(usize, usize) -> u8) -> Vec<[u8; 4]> {
        (0..TEXTURE.1 as usize).flat_map(|y| (0..TEXTURE.0 as usize).map(move |x| (x, y))).map(|(x, y)| { let v = shade(x, y); [v, v, v, 0xFF] }).collect()
    }

    #[test]
    fn thumbnails_average_the_shown_corner() {
        // the texels past 400x240 are not the picture
        let thumb = thumbnail(&texture(|x, y| if x >= 400 || y >= 240 { 255 } else { (x / 20 * 10) as u8 })).unwrap();
        assert_eq!(thumb[0], 0.0);
        assert_eq!(thumb[19], 190.0);
        assert_eq!(thumb[20], 0.0);
    }

    #[test]
    fn movie_names_are_plain_file_names() {
        for good in ["MovieOP", "Movie01", "A_s07", "s01", "02d", "a-b"] {
            assert!(plain_name(good), "{good}");
        }
        let long = "M".repeat(MAX_NAME + 1);
        for bad in ["", "..", ".", "../x", "a/b", r"a\b", "C:x", "C:", "a.b", "x\0", "Mov ie", "é", long.as_str()] {
            assert!(!plain_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn manifests_reaching_outside_or_claiming_too_much_are_refused() {
        let dir = std::env::temp_dir().join(format!("zakuro-movie-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let open = |movies: serde_json::Value, picture: (u32, u32)| {
            let canvas = (picture.0 / 400 * 512, picture.1 / 240 * 256);
            let index = serde_json::json!({"canvas": canvas, "picture": picture, "movies": movies});
            std::fs::write(dir.join("movies.json"), index.to_string()).unwrap();
            Movies::open(&dir).map(|movies| movies.movies.iter().map(|movie| movie.name.clone()).collect::<Vec<_>>())
        };
        std::fs::write(dir.join("M.thumbs"), vec![0u8; 2 * THUMB]).unwrap();
        let movie = |name: &str, frames: usize| serde_json::json!({"name": name, "frames": frames, "hd": [true]});
        assert_eq!(open(serde_json::json!([movie("M", 2)]), (400, 240)), Some(vec!["M".to_string()]));
        // a name that walks out of the folder is left out, the rest kept
        assert_eq!(open(serde_json::json!([movie("../M", 2), movie("M", 2)]), (400, 240)), Some(vec!["M".to_string()]));
        // a frame count whose thumbnails' size overflows
        assert!(open(serde_json::json!([movie("M", usize::MAX / 2)]), (400, 240)).is_none());
        // pictures larger than MAX_SCALE times the movie's
        let s = MAX_SCALE + 1;
        assert!(open(serde_json::json!([movie("M", 2)]), (400 * s, 240 * s)).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// a movie texture whose thumbnail is thumb: each 20x20 block one grey.
    pub(super) fn texture_of(thumb: &[u8]) -> Arc<[[u8; 4]]> {
        let columns = SHOWN.0 / BLOCK;
        texture(|x, y| if x >= SHOWN.0 || y >= SHOWN.1 { 0 } else { thumb[y / BLOCK * columns + x / BLOCK] }).into()
    }

    /// a movie of a pair for each of shades, both eyes alike, in a folder of
    /// its own: with an HD picture for every pair, as a clip of units that
    /// each hold their own index (see video.rs's tests), or with none, when
    /// what is matched is all that is looked at.
    pub(super) fn movie_of(name: &str, shades: &[Vec<u8>], hd: bool) -> (PathBuf, Arc<Movies>) {
        let dir = std::env::temp_dir().join(format!("zakuro-movie-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let thumbs: Vec<u8> = shades.iter().flat_map(|shade| [shade.clone(), shade.clone()]).flatten().collect();
        std::fs::write(dir.join("M.thumbs"), thumbs).unwrap();
        let index = serde_json::json!({"canvas": [512, 256], "picture": [400, 240], "movies": [{"name": "M", "frames": 2 * shades.len(), "hd": vec![hd; shades.len()]}]});
        std::fs::write(dir.join("movies.json"), index.to_string()).unwrap();
        if hd {
            let pairs = shades.len() as u64;
            std::fs::write(dir.join("M.h264"), (0..pairs as u32).flat_map(|i| i.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
            let words: Vec<u8> = (0..=pairs).flat_map(|i| (i * 4 << 1 | (i % 30 == 0 && i < pairs) as u64).to_le_bytes()).collect();
            std::fs::write(dir.join("M.units"), words).unwrap();
        }
        (dir.clone(), Arc::new(Movies::open(&dir).unwrap()))
    }

    /// a picture unlike any other, a little noise in each block.
    pub(super) fn shot(seed: u32) -> Vec<u8> {
        (0..THUMB as u32).map(|i| (seed.wrapping_mul(2654435761).wrapping_add(i.wrapping_mul(40503)) >> 7) as u8 % 200 + 20).collect()
    }

    #[test]
    fn a_long_still_does_not_lose_the_movie_at_the_next_cut() {
        // a movie whose pairs 40 to 79 are one still picture, longer than the
        // window looked in, then a cut, as Echoes' TitleLoop at 384 to 413
        let shades: Vec<Vec<u8>> = (0..120).map(|pair| shot(if (40..80).contains(&pair) { 40 } else { pair })).collect();
        let (dir, movies) = movie_of("still", &shades, false);
        // the game converts a frame each pair; a frame that is the same bytes
        // as the last is the same texture, as the texture cache hands it out
        let mut last: Option<(usize, Arc<[[u8; 4]]>)> = None;
        let mut lost_after_lock = Vec::new();
        for pair in 0..shades.len() {
            let texels = match &last {
                Some((was, texels)) if shades[*was] == shades[pair] => texels.clone(),
                _ => texture_of(&shades[pair]),
            };
            last = Some((pair, texels.clone()));
            for _eye in 0..2 {
                movies.converted();
                movies.frame_for(&texels);
            }
            let locked = movies.state.lock().unwrap().locked;
            // through the still any of its pairs is the right picture
            if pair >= 2 && locked.is_none_or(|(_, at)| shades[at as usize] != shades[pair]) {
                lost_after_lock.push((pair, locked));
            }
        }
        assert!(lost_after_lock.is_empty(), "pairs not tracked once locked: {lost_after_lock:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_slow_fade_is_followed_by_the_clock_not_back_and_forth() {
        // pairs 10 to 69 a slow fade, each a 0.2 step from the last, drawn
        // with noise larger than the step, as the game's decode is not the
        // importer's: the nearest pair wanders, the movie does not
        let fade = |pair: usize| shot(7).iter().map(|&v| v.saturating_add((pair.clamp(10, 70) - 10) as u8 / 5)).collect::<Vec<u8>>();
        let shades: Vec<Vec<u8>> = (0..100).map(|pair| if pair < 10 { shot(pair as u32 + 100) } else { fade(pair) }).collect();
        let (dir, movies) = movie_of("fade", &shades, false);
        let mut was = 0;
        for (pair, shade) in shades.iter().enumerate() {
            let noisy: Vec<u8> = shade.iter().enumerate().map(|(i, &v)| v.wrapping_add((((i * 31 + pair * 17) % 5) as u8).wrapping_sub(2))).collect();
            let texels = texture_of(&noisy);
            for _eye in 0..2 {
                movies.converted();
            }
            movies.frame_for(&texels);
            let Some((_, at)) = movies.state.lock().unwrap().locked else { continue };
            assert!(at >= was, "pair {pair}: stepped back from {was} to {at}");
            assert!((at as i64 - pair as i64).abs() <= 2, "pair {pair}: tracked at {at}");
            was = at;
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_late_picture_is_drawn_as_the_last_one_of_its_movie() {
        let shades: Vec<Vec<u8>> = (0..10).map(shot).collect();
        let (dir, movies) = movie_of("hold", &shades, true);
        let frame = |pair: u64| {
            let picture = Picture { width: 1, height: 1, texels: vec![0; 4], levels: vec![Level { offset: 0, width: 1, height: 1 }] };
            Some(Arc::new(Frame { id: pair, picture: Arc::new(picture), canvas: (1, 1) }))
        };
        let id = |frame: Option<Arc<Frame>>| frame.map(|frame| frame.id);
        let mut state = State { locked: Some((0, 3)), ..State::default() };
        // late with nothing drawn before: the game's own frame
        assert_eq!(id(movies.drawn(&mut state, Some((0, 3)), None)), None);
        assert_eq!(id(movies.drawn(&mut state, Some((0, 4)), frame(4))), Some(4));
        // late: the last picture drawn, until its own comes
        assert_eq!(id(movies.drawn(&mut state, Some((0, 5)), None)), Some(4));
        assert_eq!(id(movies.drawn(&mut state, Some((0, 5)), frame(5))), Some(5));
        assert_eq!(state.holds, 1);
        // once the movie is no longer locked, nothing is held over
        state.locked = None;
        assert_eq!(id(movies.drawn(&mut state, Some((0, 6)), None)), None);
        // nor is anything drawn for a texture that is no movie frame
        assert_eq!(id(movies.drawn(&mut state, None, None)), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn flat_pictures_have_no_thumbnail() {
        assert!(thumbnail(&texture(|_, _| 0)).is_none());
        assert!(thumbnail(&texture(|_, _| 250)).is_none());
    }
}

