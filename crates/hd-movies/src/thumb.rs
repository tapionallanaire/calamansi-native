//! Thumbnails of pictures, as zakuro_gpu::movie makes them of the game's textures: the mean luma of 20x20 blocks of
//! the 400x240 picture.

use crate::locate::{Thumb, TH, THUMB, TW};

fn luma(r: u8, g: u8, b: u8) -> u32 {
    (77 * r as u32 + 150 * g as u32 + 29 * b as u32) >> 8
}

/// the thumbnail of a 400x240 RGB picture, as zakuro_gpu::movie makes them of the game's textures.
pub fn thumb(rgb: &[u8]) -> Thumb {
    let mut sums = [0u32; THUMB];
    for y in 0..240 {
        let row = &rgb[y * 400 * 3..][..400 * 3];
        let base = y / 20 * TW;
        for (x, px) in row.chunks_exact(3).enumerate() {
            sums[base + x / 20] += luma(px[0], px[1], px[2]);
        }
    }
    sums.map(|s| s as f32 / 400.0)
}

/// a plane's summed-area table, for the means of rectangles of it.
pub struct Integral {
    width: usize,
    height: usize,
    sums: Vec<f64>,
}

impl Integral {
    pub fn new(plane: &[u8], width: usize, height: usize) -> Integral {
        let mut sums = vec![0f64; (width + 1) * (height + 1)];
        for y in 0..height {
            let mut row = 0f64;
            for x in 0..width {
                row += plane[y * width + x] as f64;
                sums[(y + 1) * (width + 1) + x + 1] = sums[y * (width + 1) + x + 1] + row;
            }
        }
        Integral { width, height, sums }
    }

    /// the 20x12 thumbnail of a rectangle, each cell the mean of its share.
    pub fn thumb(&self, x: f64, y: f64, w: f64, h: f64) -> Thumb {
        let xs: Vec<usize> = (0..=TW).map(|i| ((x + i as f64 * w / TW as f64).round().max(0.0) as usize).min(self.width)).collect();
        let ys: Vec<usize> = (0..=TH).map(|i| ((y + i as f64 * h / TH as f64).round().max(0.0) as usize).min(self.height)).collect();
        let s = |x: usize, y: usize| self.sums[y * (self.width + 1) + x];
        let mut out = [0f32; THUMB];
        for j in 0..TH {
            for i in 0..TW {
                let area = ((xs[i + 1] - xs[i]) * (ys[j + 1] - ys[j])).max(1) as f64;
                let sum = s(xs[i + 1], ys[j + 1]) - s(xs[i], ys[j + 1]) - s(xs[i + 1], ys[j]) + s(xs[i], ys[j]);
                out[j * TW + i] = (sum / area) as f32;
            }
        }
        out
    }
}

pub fn luma_plane(rgb: &[u8]) -> Vec<u8> {
    rgb.chunks_exact(3).map(|p| luma(p[0], p[1], p[2]) as u8).collect()
}
