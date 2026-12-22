// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-frontend-surface`: Screen layouts, touch mapping, camera interface and image interface.
//!
//! Where the pictures of `cam` come from. `Host` delivers raw frames of a device or a still picture; this turns them
//! round and converts them. The other source is a blank one.
//!
//! The C++ has a registry that frontends put their cameras in. Here every camera that is not blank is the host's.

use cal3ds_api::host::Host;
use cal3ds_common::math::color::decode_rgb565;
use log::{error, warn};
use std::sync::Arc;

use crate::cam::{Effect, Flip, FrameRate, OutputFormat, Resolution};

pub trait Camera: Send {
    fn start(&mut self);
    fn stop(&mut self);
    /// The frames get exactly this width and height. The rest of the parameters may be ignored.
    fn set_resolution(&mut self, resolution: Resolution);
    fn set_flip(&mut self, flip: Flip);
    fn set_effect(&mut self, effect: Effect);
    fn set_format(&mut self, format: OutputFormat);
    fn set_frame_rate(&mut self, rate: FrameRate);
    /// One frame in the set size and format. Can block; `cam` calls it on a worker, between `start` and `stop`.
    fn frame(&mut self) -> Vec<u16>;
}

/// Opens camera `which` of the console (0 outer right, 1 inner, 2 outer left). `source` is the setting `name`: `blank`,
/// or `image` and `ndk`, which are the host's; it knows the `config` that goes with them. `flip` is the setting too;
/// what the game asks for comes on top of it.
pub fn open(host: &Arc<dyn Host>, which: u8, source: &str, flip: Flip) -> Box<dyn Camera> {
    let host = match source {
        "image" | "ndk" => Some(host.clone()),
        "blank" => None,
        _ => {
            error!("Unknown camera {source}");
            None
        }
    };
    if let Some(host) = &host {
        host.camera_in_use(which, true);
    }
    Box::new(FrontendCamera {
        host,
        which,
        width: 0,
        height: 0,
        base_flip: directions(flip),
        flip: directions(flip),
        format: OutputFormat::Yuv422,
    })
}

/// Whether to exchange left and right, and top and bottom.
fn directions(flip: Flip) -> [bool; 2] {
    [matches!(flip, Flip::Horizontal | Flip::Reverse), matches!(flip, Flip::Vertical | Flip::Reverse)]
}

struct FrontendCamera {
    /// `None` for a blank camera.
    host: Option<Arc<dyn Host>>,
    which: u8,
    width: u16,
    height: u16,
    base_flip: [bool; 2],
    flip: [bool; 2],
    format: OutputFormat,
}

impl Drop for FrontendCamera {
    fn drop(&mut self) {
        if let Some(host) = &self.host {
            host.camera_in_use(self.which, false);
        }
    }
}

impl Camera for FrontendCamera {
    fn start(&mut self) {}
    fn stop(&mut self) {}
    fn set_resolution(&mut self, resolution: Resolution) {
        (self.width, self.height) = (resolution.width, resolution.height);
    }
    fn set_flip(&mut self, flip: Flip) {
        let [horizontal, vertical] = directions(flip);
        self.flip = [self.base_flip[0] ^ horizontal, self.base_flip[1] ^ vertical];
    }
    fn set_effect(&mut self, effect: Effect) {
        if self.host.is_some() && effect != Effect::None {
            warn!("Unimplemented camera effect {effect:?}");
        }
    }
    fn set_format(&mut self, format: OutputFormat) {
        self.format = format;
    }
    fn set_frame_rate(&mut self, _: FrameRate) {}

    fn frame(&mut self) -> Vec<u16> {
        let size = usize::from(self.width) * usize::from(self.height);
        let picture = self.host.as_ref().and_then(|host| {
            let picture = host.camera(self.which, self.width.into(), self.height.into())?;
            if picture.len() != size {
                error!("The camera gave {} pixels instead of {size}", picture.len());
                return None;
            }
            Some(picture)
        });
        let Some(mut picture) = picture.filter(|_| size != 0) else {
            // No camera, or no picture from it: black. 0x8000 twice is two black pixels in YUV422.
            return vec![if self.format == OutputFormat::Rgb565 { 0 } else { 0x8000 }; size];
        };
        let [horizontal, vertical] = self.flip;
        // Both at once is the picture backwards.
        if vertical {
            picture.reverse();
        }
        if horizontal != vertical {
            picture.chunks_exact_mut(self.width.into()).for_each(<[u16]>::reverse);
        }
        if self.format == OutputFormat::Yuv422 {
            to_yuv422(&mut picture);
        }
        picture
    }
}

/// Two pixels of RGB565 to Y, U, Y, V in memory, in place. ITU-R BT.601 in the full range of a byte, which `y2r` turns
/// back; the frames of a phone's camera have that range too.
fn to_yuv422(picture: &mut [u16]) {
    for pair in picture.as_chunks_mut::<2>().0 {
        let yuv = [pair[0], pair[1]].map(|pixel| {
            let [r, g, b, _] = decode_rgb565(pixel).map(i32::from);
            // In 1/65536, rounded.
            [
                19595 * r + 38470 * g + 7471 * b + 0x8000,
                -11059 * r - 21709 * g + 32768 * b + 0x80_8000,
                32768 * r - 27439 * g - 5329 * b + 0x80_8000,
            ]
            .map(|value| value >> 16)
        });
        let byte = |value: i32| value.clamp(0, 255) as u16;
        // The colour of a pair is the mean of both.
        let [u, v] = [1, 2].map(|i| byte((yuv[0][i] + yuv[1][i]) / 2));
        pair[0] = byte(yuv[0][0]) | u << 8;
        pair[1] = byte(yuv[1][0]) | v << 8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::host::{HostEvent, InputState};

    /// Pixels 1, 2, 3... of the size asked for, or a fixed picture.
    struct Device(Option<Vec<u16>>);
    impl Host for Device {
        fn input(&self) -> InputState {
            InputState::default()
        }
        fn event(&self, _: HostEvent) {}
        fn camera(&self, which: u8, width: u32, height: u32) -> Option<Vec<u16>> {
            match which {
                0 => Some((1..=(width * height) as u16).collect()),
                1 => self.0.clone(),
                _ => None,
            }
        }
    }
    fn camera(which: u8, source: &str, flip: Flip, picture: Option<Vec<u16>>, size: (u16, u16)) -> Box<dyn Camera> {
        let host: Arc<dyn Host> = Arc::new(Device(picture));
        let mut camera = open(&host, which, source, flip);
        let (width, height) = size;
        camera.set_resolution(Resolution { width, height, crop_from: (0, 0), crop_to: (width - 1, height - 1) });
        camera.set_format(OutputFormat::Rgb565);
        camera
    }

    #[test]
    fn the_host_hears_which_cameras_are_in_use() {
        #[derive(Default)]
        struct Listener(std::sync::Mutex<Vec<(u8, bool)>>);
        impl Host for Listener {
            fn input(&self) -> InputState {
                InputState::default()
            }
            fn event(&self, _: HostEvent) {}
            fn camera_in_use(&self, which: u8, in_use: bool) {
                self.0.lock().unwrap().push((which, in_use));
            }
        }
        let listener = Arc::new(Listener::default());
        let host: Arc<dyn Host> = listener.clone();
        let camera = open(&host, 1, "image", Flip::None);
        // The new one before the old one goes, so a host that counts keeps its picture.
        let next = open(&host, 1, "image", Flip::Vertical);
        drop(camera);
        drop(open(&host, 0, "blank", Flip::None));
        drop(next);
        assert_eq!(*listener.0.lock().unwrap(), [(1, true), (1, true), (1, false), (1, false)]);
    }

    #[test]
    fn without_a_picture_frames_are_black() {
        // Blank, unknown, no picture from the host, one of the wrong size.
        for (which, source) in [(0, "blank"), (0, "qt"), (2, "ndk"), (1, "image")] {
            let mut camera = camera(which, source, Flip::None, Some(vec![1; 5]), (4, 2));
            assert_eq!(camera.frame(), [0; 8]);
            camera.set_format(OutputFormat::Yuv422);
            assert_eq!(camera.frame(), [0x8000; 8]);
        }
    }

    #[test]
    fn the_flip_of_the_game_comes_on_top_of_the_setting() {
        let straight = [1, 2, 3, 4, 5, 6];
        let mirrored = [3, 2, 1, 6, 5, 4];
        let upside_down = [4, 5, 6, 1, 2, 3];
        let both = [6, 5, 4, 3, 2, 1];
        for (setting, game, expected) in [
            (Flip::None, Flip::None, straight),
            (Flip::None, Flip::Horizontal, mirrored),
            (Flip::None, Flip::Vertical, upside_down),
            (Flip::None, Flip::Reverse, both),
            (Flip::Horizontal, Flip::None, mirrored),
            (Flip::Horizontal, Flip::Horizontal, straight),
            (Flip::Vertical, Flip::Reverse, mirrored),
            (Flip::Reverse, Flip::Reverse, straight),
        ] {
            let mut camera = camera(0, "ndk", setting, None, (3, 2));
            // The setting alone counts until the game asks for something.
            assert_eq!(camera.frame()[0], [1, 3, 4, 6][setting as usize]);
            // Not on top of the last one.
            camera.set_flip(Flip::Vertical);
            camera.set_flip(game);
            assert_eq!(camera.frame(), expected, "{setting:?} {game:?}");
        }
    }

    #[test]
    fn colours_in_yuv() {
        let (black, white, red, green, blue) = (0, 0xFFFF, 0xF800, 0x07E0, 0x001F);
        let picture = vec![black, white, red, red, green, green, blue, blue];
        let mut camera = camera(1, "ndk", Flip::None, Some(picture), (4, 2));
        camera.set_format(OutputFormat::Yuv422);
        let bytes: Vec<u8> = camera.frame().iter().flat_map(|pixel| pixel.to_le_bytes()).collect();
        // Y U Y V, as BT.601 has them for the full range.
        assert_eq!(bytes[..4], [0, 128, 255, 128]);
        assert_eq!(bytes[4..8], [76, 85, 76, 255]);
        assert_eq!(bytes[8..12], [150, 44, 150, 21]);
        assert_eq!(bytes[12..], [29, 255, 29, 107]);
    }
}
