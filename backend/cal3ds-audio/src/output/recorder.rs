// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-output`: keeps what is handed to the device for a while, to look at it afterwards.
//!
//! In a profiling build on Android, setting `debug.azahar.record_audio` to a new value records the next twelve seconds
//! into `audio-<value>.raw` in the folder of the app: 16-bit stereo at 32728 Hz.

use cal3ds_api::dsp::SAMPLE_RATE;
use cal3ds_common::logging::PROFILING;
use cal3ds_common::logging::diagnostics::{files_dir, property};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering::*};

const FRAMES: usize = 12 * SAMPLE_RATE as usize;

const IDLE: u8 = 0;
const RECORDING: u8 = 1;
const FULL: u8 = 2;

#[derive(Default)]
pub struct Recorder {
    state: AtomicU8,
    /// Has room for all from the start of a recording. The two threads never use it in the same state.
    frames: Mutex<Vec<[i16; 2]>>,
    pushes: AtomicU32,
    /// What the property held last. `None` at first: that is an old request.
    request: Mutex<Option<String>>,
}

impl Recorder {
    /// Emulation thread, after each frame.
    pub fn poll(&self) {
        if PROFILING && self.pushes.fetch_add(1, Relaxed) % 64 == 63 {
            self.look(property("debug.azahar.record_audio").unwrap_or_default());
        }
    }

    fn look(&self, value: String) {
        let mut request = self.request.lock();
        if self.state.load(Acquire) == FULL {
            save(request.as_deref().unwrap_or_default(), &std::mem::take(&mut *self.frames.lock()));
            self.state.store(IDLE, Release);
        }
        match &*request {
            None => *request = Some(value),
            Some(last) if value.is_empty() || *last == value || self.state.load(Acquire) != IDLE => {}
            Some(_) => {
                *request = Some(value);
                *self.frames.lock() = Vec::with_capacity(FRAMES);
                self.state.store(RECORDING, Release);
            }
        }
    }

    /// Audio thread, with what goes to the device.
    pub fn write(&self, out: &[[i16; 2]]) {
        if self.state.load(Acquire) != RECORDING {
            return;
        }
        let mut frames = self.frames.lock();
        let room = FRAMES - frames.len();
        frames.extend_from_slice(&out[..out.len().min(room)]);
        if frames.len() == FRAMES {
            self.state.store(FULL, Release);
        }
    }
}

fn save(request: &str, frames: &[[i16; 2]]) {
    let Some(path) = files_dir().map(|dir| dir.join(format!("audio-{request}.raw"))) else { return };
    match std::fs::write(&path, bytemuck::cast_slice(frames)) {
        Ok(()) => log::info!(target: "Audio", "Recorded the audio output to {}", path.display()),
        Err(error) => log::warn!(target: "Audio", "Cannot write {}: {error}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_twelve_seconds_at_a_new_request() {
        let recorder = Recorder::default();
        recorder.look("old".into());
        recorder.write(&[[1; 2]; 160]);
        assert!(recorder.frames.lock().is_empty());
        recorder.look("new".into());
        let room = recorder.frames.lock().capacity();
        for i in 0..FRAMES / 160 + 5 {
            recorder.write(&[[i as i16; 2]; 160]);
        }
        let frames = std::mem::take(&mut *recorder.frames.lock());
        assert_eq!((frames.len(), frames.capacity(), frames[320]), (FRAMES, room, [2; 2]));
        assert_eq!(recorder.state.load(Relaxed), FULL);
        recorder.look("new".into());
        assert_eq!(recorder.state.load(Relaxed), IDLE);
    }
}
