//! a small painter for the built-in Mii parts' textures: shapes given as a
//! distance from their edge, drawn with soft edges onto a picture.

use super::container::{Format, Texture, Wrap};

/// a picture being painted, rows from the top, each texel red, green, blue
/// and opacity.
pub struct Canvas {
    width: usize,
    height: usize,
    texels: Vec<[f32; 4]>,
}

impl Canvas {
    /// a clear picture.
    pub fn new(width: usize, height: usize) -> Self {
        Self { width, height, texels: vec![[0.0; 4]; width * height] }
    }

    /// paints a shape over what is there. `distance` is how far a point is
    /// outside the shape in texels, negative inside, x from the left and y
    /// from the top.
    pub fn draw(&mut self, color: [f32; 4], distance: impl Fn(f32, f32) -> f32) {
        for (index, texel) in self.texels.iter_mut().enumerate() {
            let (x, y) = ((index % self.width) as f32 + 0.5, (index / self.width) as f32 + 0.5);
            let cover = (0.5 - distance(x, y)).clamp(0.0, 1.0);
            for (channel, value) in texel.iter_mut().zip(color) {
                *channel += (value - *channel) * cover;
            }
        }
    }

    pub fn texture(self, format: Format, wrap: [Wrap; 2]) -> Texture {
        Texture { width: self.width, height: self.height, format, wrap, texels: self.texels }
    }
}

/// an ellipse around a point, with its half width and half height.
pub fn ellipse(center: [f32; 2], radii: [f32; 2]) -> impl Fn(f32, f32) -> f32 {
    move |x, y| {
        let (dx, dy) = ((x - center[0]) / radii[0], (y - center[1]) / radii[1]);
        ((dx * dx + dy * dy).sqrt() - 1.0) * radii[0].min(radii[1])
    }
}

/// a line through points, this wide at each of them.
pub fn stroke(points: Vec<([f32; 2], f32)>) -> impl Fn(f32, f32) -> f32 {
    move |x, y| {
        points
            .windows(2)
            .map(|pair| {
                let (([ax, ay], a_width), ([bx, by], b_width)) = (pair[0], pair[1]);
                let (dx, dy) = (bx - ax, by - ay);
                let along = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                let (px, py) = (ax + dx * along - x, ay + dy * along - y);
                (px * px + py * py).sqrt() - 0.5 * (a_width + (b_width - a_width) * along)
            })
            .fold(f32::MAX, f32::min)
    }
}
