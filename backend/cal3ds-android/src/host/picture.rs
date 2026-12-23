// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/android/app/src/main/jni/camera. Copyright Citra / Azahar Emulator Project contributors. The
// steps of `scale` are those of libyuv (BSD 3-Clause), which the C++ calls.
//! Unit `rf-delta-host-devices`: from the picture of a camera or of the user to the pixels a game asks for.

use cal3ds_api::host::OutputFormat;

/// A frame of a device's camera in `YUV_420_888`, which stands for several layouts: the chroma planes may be interleaved.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    /// Y, U and V. The last row of a plane ends with its last pixel.
    pub planes: [Vec<u8>; 3],
    pub row_stride: [usize; 3],
    /// Bytes from one value to the next in U and V.
    pub chroma_step: usize,
}

/// Bytes of one channel, without gaps.
struct Plane {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

impl Plane {
    fn new(width: usize, height: usize, at: impl Fn(usize, usize) -> u8) -> Self {
        let data = (0..height).flat_map(|y| (0..width).map(move |x| (x, y))).map(|(x, y)| at(x, y)).collect();
        Self { width, height, data }
    }
    fn at(&self, x: usize, y: usize) -> u8 {
        self.data[y * self.width + x]
    }
    /// Clockwise.
    fn rotated(self, degrees: u32) -> Self {
        let (width, height) = (self.width, self.height);
        match degrees {
            90 => Self::new(height, width, |x, y| self.at(y, height - 1 - x)),
            180 => Self::new(width, height, |x, y| self.at(width - 1 - x, height - 1 - y)),
            270 => Self::new(height, width, |x, y| self.at(width - 1 - y, x)),
            _ => self,
        }
    }
    /// The part of `size` at `from`, made `to` large with the bilinear filter of libyuv.
    fn scaled(&self, from: [usize; 2], size: [usize; 2], to: [usize; 2]) -> Vec<u8> {
        let steps = [0, 1].map(|axis| steps(size[axis], to[axis]));
        let mut out = Vec::with_capacity(to[0] * to[1]);
        let mut row = vec![0; size[0]];
        for &(y, part) in &steps[1] {
            let part = part >> 8;
            let line = |y: usize| &self.data[(from[1] + y) * self.width + from[0]..][..size[0]];
            let (upper, lower) = (line(y), line((y + 1).min(size[1] - 1)));
            for ((out, a), b) in row.iter_mut().zip(upper).zip(lower) {
                *out = ((u32::from(*a) * (256 - part) + u32::from(*b) * part + 128) >> 8) as u8;
            }
            out.extend(steps[0].iter().map(|&(x, part)| {
                let part = part >> 9;
                let (a, b) = (u32::from(row[x]), u32::from(row[(x + 1).min(size[0] - 1)]));
                ((a * (128 - part) + b * part + 64) >> 7) as u8
            }));
        }
        out
    }
}

/// Where each pixel of the result lies on one axis: the pixel before it, and the way to the next in 1/65536.
fn steps(from: usize, to: usize) -> Vec<(usize, u32)> {
    let (size, count) = (from as u64, to as u64);
    let (first, step) = if to <= from {
        let step = (size << 16) / count;
        (step / 2 - 0x8000, step) // From centre to centre.
    } else if from > 1 {
        (0, ((size << 16) - 0x1_0001) / (count - 1)) // The last pixel just once.
    } else {
        (0, 0)
    };
    let last = (size - 1) << 16;
    (0..count).map(|i| (first + i * step).min(last)).map(|at| ((at >> 16) as usize, (at & 0xFFFF) as u32)).collect()
}

/// Cuts off what does not have the shape of the result, and scales the rest. The top left corner and the size.
fn crop([width, height]: [usize; 2], to: [usize; 2]) -> ([usize; 2], [usize; 2]) {
    let size =
        if to[0] * height > to[1] * width { [width, width * to[1] / to[0]] } else { [height * to[0] / to[1], height] }
            .map(|side| side.max(1));
    ([(width - size[0]) / 2, (height - size[1]) / 2], size)
}

fn rgb565(r: u8, g: u8, b: u8) -> u16 {
    u16::from(r >> 3) << 11 | u16::from(g >> 2) << 5 | u16::from(b >> 3)
}

/// A picture without gaps from the pixel at each place: Y, and U on the left of two pixels or V on the right.
fn yuv422(y: u8, u: u8, v: u8, x: usize) -> u16 {
    u16::from(y) | u16::from(if x.is_multiple_of(2) { u } else { v }) << 8
}

/// The degrees that turn the picture of a camera upright. `rotation` is the turn of the display in quarters, which is
/// opposite to that of the device.
pub fn upright(sensor: i32, front: bool, rotation: u8) -> u32 {
    let turn = i32::from(rotation & 3);
    (sensor + if front { turn } else { 4 - turn } * 90).rem_euclid(360) as u32
}

impl Frame {
    /// Turned by `degrees` clockwise, cut to the shape of the result and scaled. `None` for a frame without pixels.
    ///
    /// Android's frames use all of a byte (JFIF), and YUV goes to the game as it is. For RGB565 the C++ reads it in the
    /// narrow range of video, which gives a picture with more contrast than the camera's; this does not.
    pub fn convert(&self, degrees: u32, width: usize, height: usize, format: OutputFormat) -> Option<Vec<u16>> {
        // One value of chroma for two by two pixels.
        let chroma_size = [self.width / 2, self.height / 2];
        if chroma_size.contains(&0) || width == 0 || height == 0 {
            return None;
        }
        let plane = |index: usize, [width, height]: [usize; 2], step: usize| {
            let (data, stride) = (&self.planes[index], self.row_stride[index]);
            Plane::new(width, height, |x, y| data.get(y * stride + x * step).copied().unwrap_or(0)).rotated(degrees)
        };
        let luma = plane(0, [self.width, self.height], 1);
        let chroma = [1, 2].map(|index| plane(index, chroma_size, self.chroma_step));

        let (from, size) = crop([luma.width, luma.height], [width, height]);
        let luma = luma.scaled(from, size, [width, height]);
        let small = [width.div_ceil(2), height.div_ceil(2)];
        let chroma = chroma.map(|plane| {
            let size = [size[0].div_ceil(2).min(plane.width), size[1].div_ceil(2).min(plane.height)];
            let from = [(from[0] / 2).min(plane.width - size[0]), (from[1] / 2).min(plane.height - size[1])];
            plane.scaled(from, size, small)
        });
        let pixel = |(i, &y): (usize, &u8)| {
            let at = i / width / 2 * small[0] + i % width / 2;
            if format == OutputFormat::Yuv422 {
                return yuv422(y, chroma[0][at], chroma[1][at], i % width);
            }
            let (y, u, v) = (i32::from(y), i32::from(chroma[0][at]) - 128, i32::from(chroma[1][at]) - 128);
            // ITU-R BT.601 in 1/65536, rounded.
            let byte = |colour: i32| (y + ((colour + 0x8000) >> 16)).clamp(0, 255) as u8;
            rgb565(byte(91881 * v), byte(-22554 * u - 46802 * v), byte(116130 * u))
        };
        Some(luma.iter().enumerate().map(pixel).collect())
    }
}

/// The picture that the user chose, in red, green and blue.
pub struct Picture([Plane; 3]);

impl Picture {
    /// `None` if there are not enough bytes for the size.
    pub fn from_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<Self> {
        let (width, height) = (width as usize, height as usize);
        let bytes = width.checked_mul(height)?.checked_mul(4)?;
        if bytes == 0 || rgba.len() < bytes {
            return None;
        }
        Some(Self([0, 1, 2].map(|channel| Plane::new(width, height, |x, y| rgba[(y * width + x) * 4 + channel]))))
    }

    /// Stretched to the size, as the C++ app does, whatever its shape is.
    pub fn convert(&self, width: usize, height: usize, format: OutputFormat) -> Option<Vec<u16>> {
        if width == 0 || height == 0 {
            return None;
        }
        let [r, g, b] = [0, 1, 2].map(|channel| {
            let mut halved: Option<Plane> = None;
            loop {
                let plane = halved.as_ref().unwrap_or(&self.0[channel]);
                if plane.width < width * 2 || plane.height < height * 2 {
                    break plane.scaled([0, 0], [plane.width, plane.height], [width, height]);
                }
                // The filter looks at four pixels only, so a large picture is halved first.
                halved = Some(Plane::new(plane.width / 2, plane.height / 2, |x, y| {
                    let square = [(0, 0), (1, 0), (0, 1), (1, 1)];
                    let sum: u32 = square.iter().map(|(i, j)| u32::from(plane.at(x * 2 + i, y * 2 + j))).sum();
                    ((sum + 2) / 4) as u8
                }));
            }
        });
        if format == OutputFormat::Rgb565 {
            return Some(r.iter().zip(&g).zip(&b).map(|((&r, &g), &b)| rgb565(r, g, b)).collect());
        }
        // ITU-R BT.601 in 1/65536, rounded, in the full range of a byte.
        let yuv = |i: usize| {
            let [r, g, b] = [r[i], g[i], b[i]].map(i32::from);
            [
                19595 * r + 38470 * g + 7471 * b + 0x8000,
                -11059 * r - 21709 * g + 32768 * b + 0x80_8000,
                32768 * r - 27439 * g - 5329 * b + 0x80_8000,
            ]
            .map(|value| value >> 16)
        };
        let pixel = |i: usize| {
            // Two pixels of a row share the mean of their colours.
            let x = i % width;
            let other = if x.is_multiple_of(2) { (x + 1).min(width - 1) } else { x - 1 };
            let (own, other) = (yuv(i), yuv(i - x + other));
            let byte = |value: i32| value.clamp(0, 255) as u8;
            yuv422(byte(own[0]), byte((own[1] + other[1]) / 2), byte((own[2] + other[2]) / 2), x)
        };
        Some((0..width * height).map(pixel).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::host::OutputFormat::{Rgb565, Yuv422};

    /// A frame with the value of `at` for each plane, in one of the layouts that phones have.
    fn frame(width: usize, height: usize, chroma_step: usize, at: impl Fn(usize, usize, usize) -> u8) -> Frame {
        let plane = |index: usize| {
            let (width, height, step) =
                if index == 0 { (width, height, 1) } else { (width / 2, height / 2, chroma_step) };
            let stride = width * step + 6;
            let mut data = vec![0xEE; stride * (height - 1) + (width - 1) * step + 1];
            for (x, y) in (0..height).flat_map(|y| (0..width).map(move |x| (x, y))) {
                data[y * stride + x * step] = at(index, x, y);
            }
            (data, stride)
        };
        let [y, u, v] = [plane(0), plane(1), plane(2)];
        Frame { width, height, planes: [y.0, u.0, v.0], row_stride: [y.1, u.1, v.1], chroma_step }
    }
    fn numbers(width: usize, height: usize) -> Plane {
        Plane::new(width, height, |x, y| (y * width + x) as u8)
    }

    #[test]
    fn upright_in_each_turn() {
        // A camera on the back of a phone, usually built in at 90 degrees, one on the front at 270.
        assert_eq!([0, 1, 2, 3].map(|turn| upright(90, false, turn)), [90, 0, 270, 180]);
        assert_eq!([0, 1, 2, 3].map(|turn| upright(270, true, turn)), [270, 0, 90, 180]);
    }

    #[test]
    fn turns_are_clockwise() {
        let turned = |degrees| numbers(3, 2).rotated(degrees);
        assert_eq!(turned(0).data, [0, 1, 2, 3, 4, 5]);
        assert_eq!(turned(90).data, [3, 0, 4, 1, 5, 2]);
        assert_eq!(turned(180).data, [5, 4, 3, 2, 1, 0]);
        assert_eq!(turned(270).data, [2, 5, 1, 4, 0, 3]);
        assert_eq!((turned(90).width, turned(270).height), (2, 3));
    }

    #[test]
    fn what_does_not_fit_is_cut_off_on_both_sides() {
        assert_eq!(crop([1280, 720], [640, 480]), ([160, 0], [960, 720]));
        assert_eq!(crop([720, 1280], [640, 480]), ([0, 370], [720, 540]));
        assert_eq!(crop([640, 480], [320, 240]), ([0, 0], [640, 480]));
        assert_eq!(crop([4, 4], [1000, 1]), ([0, 1], [4, 1]));
    }

    #[test]
    fn scaling() {
        let row = |data: &[u8], to| {
            Plane { width: data.len(), height: 1, data: data.to_vec() }.scaled([0, 0], [data.len(), 1], [to, 1])
        };
        assert_eq!(row(&[1, 2, 3, 4], 4), [1, 2, 3, 4]);
        assert_eq!(row(&[10, 20, 30, 50], 2), [15, 40]); // The mean of two.
        assert_eq!(row(&[0, 30, 60, 90, 120, 150], 2), [30, 120]); // The middle of three.
        assert_eq!(row(&[0, 100], 5), [0, 24, 49, 74, 99]); // From end to end, the ends once. Its steps are a little short.
        assert_eq!(row(&[7], 3), [7, 7, 7]);
        // Two by two, of a part in the middle.
        assert_eq!(numbers(4, 4).scaled([1, 1], [2, 2], [1, 1]), [8]); // 5, 6, 9 and 10 are 7.5.
    }

    #[test]
    fn colours_of_a_camera() {
        // Black, white, grey, skin, sky and leaf, in both layouts. A game that takes YUV gets it as it is.
        for (index, yuv) in
            [[0, 128, 128], [255, 128, 128], [100, 128, 128], [180, 110, 150], [150, 170, 100], [90, 100, 110]]
                .into_iter()
                .enumerate()
        {
            let frame = frame(8, 8, 1 + index % 2, |plane, _, _| yuv[plane]);
            let [y, u, v] = yuv.map(u16::from);
            assert_eq!(frame.convert(0, 4, 2, Yuv422).unwrap(), [y | u << 8, y | v << 8].repeat(4));
        }
        let red = frame(4, 4, 2, |plane, _, _| [76, 85, 255][plane]).convert(0, 2, 2, Rgb565).unwrap();
        assert_eq!(red, [0xF800; 4]);
    }

    #[test]
    fn colours_of_a_picture_in_yuv() {
        let (black, white, red, green, blue) = ([0; 3], [255; 3], [255, 0, 0], [0, 255, 0], [0, 0, 255]);
        let pixels = [black, white, red, red, green, green, blue, blue];
        let rgba: Vec<u8> = pixels.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect();
        let picture = Picture::from_rgba(4, 2, &rgba).unwrap().convert(4, 2, Yuv422).unwrap();
        let bytes: Vec<u8> = picture.iter().flat_map(|pixel| pixel.to_le_bytes()).collect();
        // Y U Y V, as BT.601 has them for the full range.
        assert_eq!(bytes[..4], [0, 128, 255, 128]);
        assert_eq!(bytes[4..8], [76, 85, 76, 255]);
        assert_eq!(bytes[8..12], [150, 44, 150, 21]);
        assert_eq!(bytes[12..], [29, 255, 29, 107]);
    }

    #[test]
    fn a_camera_on_its_side() {
        // Bright on the left of the sensor, which is up once the picture is turned by 90 degrees.
        let frame = frame(16, 8, 2, |plane, x, _| match plane {
            0 => u8::from(x < 8) * 255,
            _ => 128,
        });
        let picture = frame.convert(90, 8, 16, Rgb565).unwrap();
        assert!(picture[..56].iter().all(|&pixel| pixel == 0xFFFF) && picture[72..].iter().all(|&pixel| pixel == 0));
        assert_eq!(frame.convert(0, 0, 4, Rgb565), None);
        assert_eq!(Frame::default().convert(0, 4, 4, Rgb565), None);
        // Planes that are too short are dark, and no reason to stop.
        assert_eq!(Frame { planes: Default::default(), ..frame }.convert(0, 4, 2, Rgb565).unwrap().len(), 8);
    }

    #[test]
    fn a_picture_of_the_user() {
        let rgba = [0xFF, 0, 0, 0, 0, 0xFF, 0, 9, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 1];
        let picture = Picture::from_rgba(2, 2, &rgba).unwrap();
        assert_eq!(picture.convert(2, 2, Rgb565).unwrap(), [0xF800, 0x07E0, 0x001F, 0xFFFF]);
        assert_eq!(picture.convert(2, 0, Rgb565), None);
        assert!(Picture::from_rgba(2, 3, &rgba).is_none() && Picture::from_rgba(0, 2, &rgba).is_none());
        assert!(Picture::from_rgba(u32::MAX, u32::MAX, &rgba).is_none());
        // A fine pattern becomes grey when it gets smaller, not black or white.
        let checks: Vec<u8> = (0..64 * 64).flat_map(|i| [((i + i / 64) % 2 * 255) as u8; 4]).collect();
        let small = Picture::from_rgba(64, 64, &checks).unwrap().convert(4, 4, Rgb565).unwrap();
        assert_eq!(small, [rgb565(128, 128, 128); 16]);
    }
}
