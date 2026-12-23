// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-dumping`: Video and audio dumping.
//!
//! Two threads encode, one per stream, so that neither holds up the other. The caller only waits when it is more than
//! one picture ahead of the encoder. What encodes depends on the host:
//! - `mediacodec`: the encoders of Android, which come with the system.
//! - `ffmpeg`: elsewhere, the program FFmpeg if the user has it. The C++ is linked with its libraries, but the layout of
//!   their structures changes with every major version, and what people have installed is the program.
//!
//! Pictures arrive at the rate of the console, 59.83 Hz, and become a video of exactly 60 Hz. Sound arrives at 32728 Hz
//! and is resampled where the encoder does not take that.

#[cfg(any(target_os = "android", test))]
mod convert;
#[cfg(not(target_os = "android"))]
mod ffmpeg;
#[cfg(any(target_os = "android", test))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))] // Its tests give it a system of their own.
mod mediacodec;
#[cfg(test)]
mod tests;

#[cfg(not(target_os = "android"))]
use ffmpeg as platform;
#[cfg(target_os = "android")]
use mediacodec as platform;

use cal3ds_api::gpu::Screenshot;
use cal3ds_api::settings::VideoEncoderSettings;
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::thread::{Builder, JoinHandle};

/// Of a video when the settings name none, as in the C++ frontend.
const VIDEO_BITRATE: u64 = 2_500_000;
const AUDIO_BITRATE: u64 = 64_000;
/// The video has a key frame at least this often, in pictures.
const KEY_FRAME_INTERVAL: u32 = 12;
const FRAME_RATE: u32 = 60;

type Samples = Vec<[i16; 2]>;

/// The picture or the sound of a recording. An error ends it, and what was recorded until then is kept.
trait Stream<T>: Send {
    fn process(&mut self, data: T) -> Result<(), String>;
    /// There is no more. Returns when all of it is encoded.
    fn flush(&mut self) -> Result<(), String>;
}

/// What a recording is made with.
struct Streams {
    /// Every picture it gets has the size of the first one.
    video: Box<dyn Stream<Screenshot>>,
    audio: Box<dyn Stream<Samples>>,
    /// Completes the file, after both streams have ended.
    close: Box<dyn FnOnce() -> Result<(), String> + Send>,
}

struct Running {
    video: SyncSender<Screenshot>,
    audio: Sender<Samples>,
    threads: [JoinHandle<()>; 2],
    close: Box<dyn FnOnce() -> Result<(), String> + Send>,
}

pub struct Dumper {
    /// `None` once it has ended.
    running: Option<Running>,
    /// Of the first picture.
    size: Option<(u32, u32)>,
}

impl Dumper {
    /// Encoders there are for a setting: name and description. Empty if there is nothing to record with.
    pub fn encoders(audio: bool) -> Vec<(String, String)> {
        platform::encoders(audio)
    }

    /// Fails if the encoders do not work with these settings. The size is only for finding that out: the video gets the
    /// size of its first picture, because a window can have another one than what is recorded.
    pub fn start(path: &Path, settings: &VideoEncoderSettings, width: u32, height: u32) -> Result<Self, String> {
        let streams = platform::start(path, settings, width, height)?;
        log::info!("Dumping frames to {}", path.display());
        Self::run(streams)
    }

    fn run(streams: Streams) -> Result<Self, String> {
        // One picture waits while the one before it is encoded. Sound is small and never waits.
        let (video, pictures) = sync_channel(1);
        let (audio, samples) = channel();
        let threads = [
            spawn("Video encoder", streams.video, pictures).map_err(|error| error.to_string())?,
            spawn("Audio encoder", streams.audio, samples).map_err(|error| error.to_string())?,
        ];
        Ok(Self { running: Some(Running { video, audio, threads, close: streams.close }), size: None })
    }

    pub fn video(&mut self, frame: Screenshot) {
        let size = (frame.width, frame.height);
        if frame.rgba.is_empty() || frame.rgba.len() != size.0 as usize * size.1 as usize * 4 {
            log::error!("Frame dropped: no picture of {}x{}", size.0, size.1);
        } else if *self.size.get_or_insert(size) != size {
            log::error!("Frame dropped: resolution does not match");
        } else if let Some(running) = &self.running {
            // Fails only after a panic of the thread, which was reported.
            let _ = running.video.send(frame);
        }
    }

    /// Stereo samples at 32728 Hz.
    pub fn audio(&mut self, samples: &[[i16; 2]]) {
        if let Some(running) = self.running.as_ref().filter(|_| !samples.is_empty()) {
            let _ = running.audio.send(samples.to_vec());
        }
    }

    /// Writes the rest and closes the file.
    pub fn finish(self) {
        // `drop` does it, so that a recording survives whatever ends the session.
    }
}

impl Drop for Dumper {
    fn drop(&mut self) {
        let Some(Running { video, audio, threads, close }) = self.running.take() else { return };
        log::info!("Ending frame dumping");
        // A thread ends when its queue is empty and has no sender.
        drop((video, audio));
        for thread in threads {
            if thread.join().is_err() {
                log::error!("An encoder thread panicked");
            }
        }
        if let Err(error) = close() {
            log::error!("The recording is not complete: {error}");
        }
    }
}

fn spawn<T: Send + 'static>(
    name: &'static str,
    mut stream: Box<dyn Stream<T>>,
    queue: Receiver<T>,
) -> std::io::Result<JoinHandle<()>> {
    Builder::new().name(name.into()).spawn(move || {
        let result = queue.iter().try_for_each(|data| stream.process(data));
        if let Err(error) = result.and_then(|()| stream.flush()) {
            log::error!("{name}: {error}");
        }
        // After an error the game goes on, and what it sends is thrown away.
        queue.iter().for_each(drop);
    })
}
