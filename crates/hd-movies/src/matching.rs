//! Matching one movie, once it is located: which of the video's pictures is each pair of the game's frames (walk),
//! and which pairs the video really has (decide).

use crate::locate::{distance, mean, spread, Thumb, THUMB};

/// seconds searched either side of where a movie's picture should be
pub const WINDOW: f64 = 1.5;

/// the video picture for each pair: the cheapest path through how far each pair is from each picture within WINDOW
/// seconds of where it should be (lead seconds in, then 30 pairs a second), never backwards, each picture of
/// change costing a little; pictures compared by shape alone, so the video's levels don't move it.
pub fn walk(g: &[Thumb], r: &[Thumb], lead: f64, pairs: usize, fps: f64) -> Vec<usize> {
    let span = (WINDOW * fps).round() as i64;
    let shifts: Vec<i64> = (-span..=span).collect();
    let n = shifts.len();
    let expected: Vec<i64> = (0..pairs).map(|k| (lead * fps + k as f64 * fps / 30.0).round() as i64).collect();
    let last = r.len() as i64 - 1;
    let shapes: Vec<(Thumb, f32)> = r.iter().map(|t| shape(t)).collect();
    let mut cost = vec![0f32; pairs * n];
    for k in 0..pairs {
        let game = &g[2 * k];
        let (gs, spread_g) = shape(game);
        let row = &mut cost[k * n..(k + 1) * n];
        for (c, s) in row.iter_mut().zip(&shifts) {
            let at = (expected[k] + s).clamp(0, last) as usize;
            *c = distance(&shapes[at].0, &gs) * spread_g.max(1.0);
        }
        // a flat picture (a fade's black or white) says nothing about timing
        if spread(game) < 3.0 {
            let low = row.iter().copied().fold(f32::INFINITY, f32::min);
            row.fill(low);
        }
    }
    let reach = 6.max((3.0 * fps / 30.0).ceil() as i64);
    let mut total: Vec<f32> = cost[..n].to_vec();
    let mut back = vec![0i16; pairs * n];
    for k in 1..pairs {
        let advance = expected[k] - expected[k - 1];
        let mut best = vec![f32::INFINITY; n];
        for step in -advance..=reach {
            for s in 0..n as i64 {
                let from = s - step;
                if from < 0 || from >= n as i64 {
                    continue;
                }
                let came = total[from as usize] + 0.3 * step.abs() as f32;
                if came < best[s as usize] {
                    best[s as usize] = came;
                    back[k * n + s as usize] = step as i16;
                }
            }
        }
        for s in 0..n {
            total[s] = best[s] + cost[k * n + s];
        }
    }
    let mut s = total.iter().enumerate().min_by(|a, b| a.1.total_cmp(b.1)).map(|(i, _)| i as i64).unwrap_or(0);
    let mut chosen = vec![0i64; pairs];
    for k in (0..pairs).rev() {
        chosen[k] = s;
        s -= back[k * n + s as usize] as i64;
    }
    let mut source = Vec::with_capacity(pairs);
    let mut highest = 0usize;
    for k in 0..pairs {
        let at = (expected[k] + shifts[chosen[k] as usize]).clamp(0, last) as usize;
        highest = highest.max(at);
        source.push(highest);
    }
    source
}

/// a thumbnail's shape: mean and contrast taken out, and the contrast.
fn shape(t: &[f32]) -> (Thumb, f32) {
    let (m, s) = (mean(t), spread(t));
    let mut out = [0f32; THUMB];
    for (o, v) in out.iter_mut().zip(t) {
        *o = (v - m) / s.max(1.0);
    }
    (out, s)
}

/// least squares y = a x + b over pairs of samples.
fn line(points: impl Iterator<Item = (f32, f32)>) -> Option<(f32, f32)> {
    let (mut n, mut sx, mut sy, mut sxx, mut sxy) = (0f64, 0f64, 0f64, 0f64, 0f64);
    for (x, y) in points {
        let (x, y) = (x as f64, y as f64);
        n += 1.0;
        sx += x;
        sy += y;
        sxx += x * x;
        sxy += x * y;
    }
    let d = n * sxx - sx * sx;
    (n > 2.0 && d.abs() > 1e-9).then(|| (((n * sxy - sx * sy) / d) as f32, ((sy * sxx - sx * sxy) / d) as f32))
}

/// whether each pair has an HD picture, and the brightness fit: the video's picture is the game's when, its
/// brightness fitted over the whole movie or over the second around the pair, it is about as near as the rest.
pub fn decide(g: &[Thumb], r: &[Thumb], source: &[usize], pairs: usize) -> (Vec<bool>, (f32, f32), f32) {
    let textured: Vec<usize> = (0..pairs).filter(|&k| spread(&g[2 * k]) > 20.0).collect();
    let mut fit = (1.0, 0.0);
    if textured.len() > 20 {
        if let Some((a, b)) = line(textured.iter().flat_map(|&k| r[source[k]].iter().copied().zip(g[2 * k].iter().copied()))) {
            if a > 0.6 && a < 1.6 {
                fit = (a, b);
            }
        }
    }
    let far = |a: f32, b: f32, k: usize| r[source[k]].iter().zip(&g[2 * k]).map(|(x, y)| ((x * a + b).clamp(0.0, 255.0) - y).abs()).sum::<f32>() / THUMB as f32;
    let mut mad: Vec<f32> = (0..pairs).map(|k| far(fit.0, fit.1, k)).collect();
    for k in 0..pairs {
        let ks = k.saturating_sub(15)..(k + 16).min(pairs);
        let points = ks.clone().flat_map(|j| r[source[j]].iter().copied().zip(g[2 * j].iter().copied()));
        let (xs, ys): (Vec<f32>, Vec<f32>) = ks.clone().flat_map(|j| r[source[j]].iter().copied().zip(g[2 * j].iter().copied())).unzip();
        if spread(&xs) < 3.0 || spread(&ys) < 3.0 {
            continue;
        }
        if let Some((a, b)) = line(points) {
            if a > 0.7 && a < 1.4 && b.abs() < 40.0 {
                mad[k] = mad[k].min(far(a, b, k));
            }
        }
    }
    let mut sorted = mad.clone();
    sorted.sort_by(f32::total_cmp);
    let median = sorted[sorted.len() / 2];
    let mut hd: Vec<bool> = mad.iter().map(|&m| m < 6f32.max(2.5 * median)).collect();
    // a gap of a few pairs between HD ones would flash the game's own picture: draw HD through it
    let mut i = 0;
    while i < hd.len() {
        if hd[i] {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < hd.len() && !hd[j] {
            j += 1;
        }
        if i > 0 && j < hd.len() && j - i <= 3 {
            hd[i..j].fill(true);
        }
        i = j;
    }
    (hd, fit, median)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a textured picture that moves a little with time, and is never again as it was.
    fn picture(at: f32) -> Thumb {
        std::array::from_fn(|i| {
            let (x, y) = ((i % 20) as f32, (i / 20) as f32);
            128.0 + 50.0 * (x * 0.7 + y * 1.3 + at * 0.4).sin() + 50.0 * (x * 0.4 - y * 0.9 + at * 0.05).sin()
        })
    }

    #[test]
    fn pairs_find_their_pictures_and_other_footage_stays_the_games() {
        // 20 s of pairs of frames, two eyes each; the video is the same at 30 a second, brighter, from half a second in,
        // with something else over pairs 60 to 79
        let pairs = 600;
        let game: Vec<Thumb> = (0..2 * pairs).map(|f| picture((f / 2) as f32)).collect();
        let video: Vec<Thumb> = (0..pairs + 60)
            .map(|p| match p as i32 - 15 {
                k if (60..80).contains(&k) => std::array::from_fn(|i| if (i * 7 + p) % 3 == 0 { 250.0 } else { 5.0 }),
                k => picture(k as f32).map(|v| v * 1.1 + 5.0),
            })
            .collect();
        let source = walk(&game, &video, 0.5, pairs, 30.0);
        assert!(source.windows(2).all(|two| two[0] <= two[1]), "never back");
        assert!((0..50).chain(90..pairs).all(|k| source[k] == k + 15), "{source:?}");
        let (hd, ..) = decide(&game, &video, &source, pairs);
        assert!(hd[..55].iter().chain(&hd[85..]).all(|&h| h), "{hd:?}");
        assert!(hd[64..76].iter().all(|&h| !h), "{hd:?}");
    }
}
