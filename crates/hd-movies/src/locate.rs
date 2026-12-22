//! The arithmetic of finding a game's movies in a video: the 20x12 thumbnails' measures, the names of a title's
//! movies, where in the video each may start (candidates, everywhere) and which of those places it gets (claim).

pub const TW: usize = 20;
pub const TH: usize = 12;
pub const THUMB: usize = TW * TH;

pub type Thumb = [f32; THUMB];

/// pictures a second of the locating pass
pub const COARSE_FPS: f64 = 6.0;

pub fn mean(t: &[f32]) -> f32 {
    t.iter().sum::<f32>() / t.len() as f32
}

pub fn spread(t: &[f32]) -> f32 {
    let m = mean(t);
    (t.iter().map(|v| (v - m) * (v - m)).sum::<f32>() / t.len() as f32).sqrt()
}

/// a thumbnail with its mean and contrast taken out, none when flat.
pub fn normalized(t: &[f32]) -> Option<Thumb> {
    let (m, s) = (mean(t), spread(t));
    if s < 8.0 {
        return None;
    }
    let mut out = [0f32; THUMB];
    for (o, v) in out.iter_mut().zip(t) {
        *o = (v - m) / s;
    }
    Some(out)
}

pub fn distance(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).sum::<f32>() / a.len() as f32
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    if n % 2 == 1 {
        values[n / 2]
    } else {
        (values[n / 2 - 1] + values[n / 2]) / 2.0
    }
}

/// the names of a title's movies from their paths under its romfs movie/ folder: a movie in a subfolder is named
/// with an underscore (A/s07.moflex is A_s07). an error when two would have the same name.
pub fn movie_names(relative: &[String]) -> Result<Vec<String>, String> {
    let mut names: Vec<String> = Vec::with_capacity(relative.len());
    for path in relative {
        let stem = path.len().checked_sub(".moflex".len()).filter(|&at| path.is_char_boundary(at) && path[at..].eq_ignore_ascii_case(".moflex"));
        let Some(at) = stem else {
            return Err(format!("{path} is not a .moflex movie"));
        };
        let name = path[..at].replace('/', "_");
        if let Some(i) = names.iter().position(|n| *n == name) {
            return Err(format!("movie/{path} and movie/{} would both be {name}", relative[i]));
        }
        names.push(name);
    }
    Ok(names)
}

/// a place in the video where a movie may start.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub movie: usize,
    /// seconds into the video
    pub start: f64,
    /// how many of the movie's sampled frames say it starts there
    pub agree: usize,
    /// how far all of the movie's frames are from the video there (everywhere)
    pub score: f32,
}

/// a sampled frame's say counts once however many of its near pictures agree; the samples fit in a mask.
const MAX_SAMPLES: usize = 64;

/// every place where enough of a movie's sampled frames (frame index, normalized thumbnail) agree it starts, more
/// than one when a stretch of it is in the video twice (a version of it with a few scenes changed, another movie
/// reusing its footage). thumbs are the located pictures, normalized (flat ones far from everything), taken at
/// times seconds; game is the movie's every frame.
pub fn candidates(movie: usize, samples: &[(usize, Thumb)], thumbs: &[Thumb], times: &[f64], game: &[Thumb]) -> Vec<Candidate> {
    assert!(samples.len() <= MAX_SAMPLES, "{} samples, at most {MAX_SAMPLES}", samples.len());
    // every picture near enough to a sampled frame says where the movie would start; a sample can say it of
    // several places, when the same footage is in the video more than once
    let mut guesses: Vec<(f64, usize)> = Vec::new();
    for (k, (f, t)) in samples.iter().enumerate() {
        let d: Vec<f32> = thumbs.iter().map(|r| distance(r, t)).collect();
        let low = d.iter().copied().fold(f32::INFINITY, f32::min);
        for (at, &dd) in d.iter().enumerate() {
            if dd < 0.5 && dd <= low + 0.15 {
                guesses.push((times[at] - *f as f64 / 60.0, k));
            }
        }
    }
    let need = 5usize.max((0.4 * samples.len() as f64).ceil() as usize);
    let mut out = Vec::new();
    while !guesses.is_empty() {
        let votes = |g: f64| guesses.iter().filter(|o| (o.0 - g).abs() < 0.5).fold(0u64, |mask, o| mask | 1 << o.1).count_ones() as usize;
        let (count, guess) = guesses.iter().map(|g| (votes(g.0), g.0)).fold((0, 0.0), |best, v| if v.0 > best.0 { v } else { best });
        if count < need {
            break;
        }
        let start = median(guesses.iter().filter(|o| (o.0 - guess).abs() < 0.5).map(|o| o.0).collect());
        out.push(Candidate { movie, start, agree: count, score: everywhere(game, thumbs, times, start) });
        guesses.retain(|o| (o.0 - guess).abs() >= 1.0);
    }
    out
}

/// how far a movie's textured eye-0 frames are, on average, from the located pictures nearest their moment when
/// it starts at start (each at most 2, a frame outside the video 2): where two versions of a movie differ in only a
/// few scenes, those scenes are what tells them apart, so every frame counts, not a median.
pub fn everywhere(game: &[Thumb], thumbs: &[Thumb], times: &[f64], start: f64) -> f32 {
    let frames: Vec<(usize, Thumb)> = (0..game.len()).step_by(2).filter(|&f| spread(&game[f]) > 20.0).filter_map(|f| normalized(&game[f]).map(|n| (f, n))).collect();
    if frames.is_empty() {
        return 2.0;
    }
    let total: f32 = frames
        .iter()
        .map(|(f, n)| {
            let t = start + *f as f64 / 60.0;
            // the pictures either side of the frame's moment, when the video has them
            let after = times.partition_point(|&x| x <= t);
            [after.checked_sub(1), Some(after)]
                .into_iter()
                .flatten()
                .filter(|&i| i < thumbs.len() && (times[i] - t).abs() < 1.0 / COARSE_FPS + 1e-6)
                .map(|i| distance(&thumbs[i], n))
                .fold(2.0f32, f32::min)
        })
        .sum();
    total / frames.len() as f32
}

/// what claim hands out.
pub struct Claimed {
    /// each movie's start, seconds; none when it has no place
    pub starts: Vec<Option<f64>>,
    /// places passed over: movie, start, and the movie holding it
    pub passed: Vec<(usize, f64, usize)>,
}

/// one place per movie, and one movie per stretch of video: the best-matching candidates first (lengths in
/// seconds); a movie whose place another movie already holds more than half of takes its next place, or none.
pub fn claim(candidates: &[Candidate], lengths: &[f64]) -> Claimed {
    let mut order: Vec<&Candidate> = candidates.iter().collect();
    order.sort_by(|a, b| a.score.total_cmp(&b.score));
    let mut starts = vec![None; lengths.len()];
    let mut held: Vec<(usize, f64, f64)> = Vec::new();
    let mut passed = Vec::new();
    for c in order {
        if starts[c.movie].is_some() {
            continue;
        }
        let (a0, a1) = (c.start, c.start + lengths[c.movie]);
        let clash = held.iter().find(|&&(_, b0, b1)| a1.min(b1) - a0.max(b0) > 0.5 * (a1 - a0).min(b1 - b0));
        if let Some(&(other, _, _)) = clash {
            passed.push((c.movie, c.start, other));
            continue;
        }
        starts[c.movie] = Some(c.start);
        held.push((c.movie, a0, a1));
    }
    Claimed { starts, passed }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a textured thumbnail that differs from seed to seed.
    fn picture(seed: u32) -> Thumb {
        let mut out = [0f32; THUMB];
        let mut x = seed.wrapping_mul(2_654_435_761).wrapping_add(12345);
        for v in out.iter_mut() {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *v = (x % 200) as f32 + 20.0;
        }
        out
    }

    /// a game movie of seconds length, 60 frames a second, a new picture every 1/6 s from base on.
    fn movie(base: u32, seconds: f64) -> Vec<Thumb> {
        (0..(seconds * 60.0) as usize).map(|f| picture(base + (f / 10) as u32)).collect()
    }

    /// what the locating pass sees of a video holding these movies end to end from these starts: a normalized
    /// picture every 1/6 s, black (far from everything) where there is no movie.
    fn video(parts: &[(&[Thumb], f64)], seconds: f64) -> (Vec<Thumb>, Vec<f64>) {
        let times: Vec<f64> = (0..(seconds * 6.0) as usize).map(|i| i as f64 / 6.0).collect();
        let thumbs = times
            .iter()
            .map(|&t| {
                parts
                    .iter()
                    .find_map(|(g, start)| {
                        let f = ((t - start) * 60.0).round();
                        (f >= 0.0 && (f as usize) < g.len()).then(|| normalized(&g[f as usize]).unwrap())
                    })
                    .unwrap_or([99.0; THUMB])
            })
            .collect();
        (thumbs, times)
    }

    fn samples(g: &[Thumb]) -> Vec<(usize, Thumb)> {
        let eye: Vec<usize> = (0..g.len()).step_by(2).collect();
        (0..30).map(|i| eye[i * (eye.len() - 1) / 29]).map(|f| (f, normalized(&g[f]).unwrap())).collect()
    }

    #[test]
    fn names_flatten_subfolders() {
        let paths = ["A/s07.moflex", "s01.moflex", "B/s13_F.MOFLEX"].map(String::from);
        assert_eq!(movie_names(&paths).unwrap(), ["A_s07", "s01", "B_s13_F"]);
    }

    #[test]
    fn names_refuse_a_clash_and_other_files() {
        let clash = ["A/s07.moflex", "A_s07.moflex"].map(String::from);
        assert!(movie_names(&clash).unwrap_err().contains("A_s07"));
        assert!(movie_names(&["readme.txt".to_string()]).is_err());
    }

    #[test]
    fn a_movie_is_found_where_it_starts() {
        let g = movie(1000, 20.0);
        let (thumbs, times) = video(&[(&g, 33.0)], 80.0);
        let found = candidates(0, &samples(&g), &thumbs, &times, &g);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!((found[0].start - 33.0).abs() < 0.1, "{found:?}");
        assert!(found[0].score < 0.01, "{found:?}");
    }

    #[test]
    fn footage_in_the_video_twice_gives_two_places() {
        let g = movie(1000, 20.0);
        let (thumbs, times) = video(&[(&g, 5.0), (&g, 40.0)], 80.0);
        let mut starts: Vec<f64> = candidates(0, &samples(&g), &thumbs, &times, &g).iter().map(|c| c.start).collect();
        starts.sort_by(f64::total_cmp);
        assert_eq!(starts.len(), 2, "{starts:?}");
        assert!((starts[0] - 5.0).abs() < 0.1 && (starts[1] - 40.0).abs() < 0.1, "{starts:?}");
    }

    #[test]
    fn versions_that_differ_in_a_scene_each_get_their_own_place() {
        // s04 and s04_F share all but their last seconds; the video holds s04 then s04_F
        let plain = movie(1000, 20.0);
        let mut other = plain.clone();
        for (f, t) in other.iter_mut().enumerate().skip(16 * 60) {
            *t = picture(9000 + (f / 10) as u32);
        }
        let (thumbs, times) = video(&[(&plain, 10.0), (&other, 31.0)], 60.0);
        let game = [plain, other];
        let found: Vec<Candidate> = game.iter().enumerate().flat_map(|(m, g)| candidates(m, &samples(g), &thumbs, &times, g)).collect();
        // each version's footage is at both places: only the frames that differ tell them apart
        assert_eq!(found.len(), 4, "{found:?}");
        let starts = claim(&found, &[20.0, 20.0]).starts;
        assert!((starts[0].unwrap() - 10.0).abs() < 0.1, "{starts:?} {found:?}");
        assert!((starts[1].unwrap() - 31.0).abs() < 0.1, "{starts:?} {found:?}");
    }

    #[test]
    fn claim_gives_a_stretch_to_the_better_match_and_the_other_its_next_place() {
        let c = |movie, start, score| Candidate { movie, start, agree: 30, score };
        let Claimed { starts, passed } = claim(&[c(0, 10.0, 0.3), c(1, 10.5, 0.1), c(0, 50.0, 0.4), c(2, 100.0, 0.2)], &[20.0, 20.0, 5.0]);
        assert_eq!(starts, [Some(50.0), Some(10.5), Some(100.0)]);
        assert_eq!(passed, [(0, 10.0, 1)]);
    }

    #[test]
    fn everywhere_counts_frames_outside_the_video() {
        let g = movie(1000, 10.0);
        let (thumbs, times) = video(&[(&g, 0.0)], 5.0);
        let half = everywhere(&g, &thumbs, &times, 0.0);
        assert!((half - 1.0).abs() < 0.05, "{half}");
    }
}
