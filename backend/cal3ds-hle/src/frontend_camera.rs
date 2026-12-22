// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-frontend-surface`: Screen layouts, touch mapping, camera interface and image interface.
//!
//! Where the pictures of `cam` come from. `Host` delivers raw frames of a device; this converts them. The other
//! sources are a still picture and a blank one.

use cal3ds_api::host::Host;
use std::sync::Arc;

use crate::cam::{Effect, Flip, FrameRate, OutputFormat, Resolution};

pub trait Camera: Send {
    fn start(&mut self);
    fn stop(&mut self);
    fn set_resolution(&mut self, resolution: Resolution);
    fn set_flip(&mut self, flip: Flip);
    fn set_effect(&mut self, effect: Effect);
    fn set_format(&mut self, format: OutputFormat);
    fn set_frame_rate(&mut self, rate: FrameRate);
    /// One frame in the set size and format. Can block; `cam` calls it on a worker.
    fn frame(&mut self) -> Vec<u16>;
}

/// `source` and `config` are the camera settings: `blank`, `image` with a path, or a device of the host.
pub fn open(host: &Arc<dyn Host>, source: &str, config: &str, flip: Flip) -> Box<dyn Camera> {
    todo!("applets-misc-frontend-surface")
}
