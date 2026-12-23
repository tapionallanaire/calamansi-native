// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-output`: streams of AAudio, which stands for both cubeb and OpenAL of the C++.

use cal3ds_api::dsp::SAMPLE_RATE;
use cal3ds_common::host::RingBuffer;
use ndk::audio::{
    AudioCallbackResult, AudioDirection, AudioError, AudioFormat, AudioPerformanceMode, AudioStream,
    AudioStreamBuilder, AudioStreamState,
};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

enum Command {
    /// The stream of this number does not run any more, because headphones were plugged in for one.
    Lost(u64, AudioError),
    Close,
}

/// A running stream. A thread of its own opens it, so that no other waits for the device, and opens it again when the
/// system takes the device away.
pub struct Stream {
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl Stream {
    fn run(
        name: &'static str,
        configure: impl Fn(AudioStreamBuilder) -> AudioStreamBuilder + Send + 'static,
        least_buffer: i32,
    ) -> Self {
        let (commands, received) = channel();
        let lost = commands.clone();
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || keep_open(name, configure, least_buffer, &lost, &received))
            .inspect_err(|error| log::error!(target: "Audio", "{name}: no thread: {error}"))
            .ok();
        Self { commands, thread }
    }

    /// `fill` is called on a thread of the system that must not wait.
    pub fn output(fill: impl Fn(&mut [[i16; 2]]) + Clone + Send + 'static) -> Self {
        // cubeb asks for no less than 512 frames
        Self::run(
            "Audio output",
            move |builder| {
                let fill = fill.clone();
                builder
                    .direction(AudioDirection::Output)
                    .channel_count(2)
                    // The system resamples
                    .sample_rate(SAMPLE_RATE as i32)
                    .performance_mode(AudioPerformanceMode::LowLatency)
                    .data_callback(Box::new(move |_, data, frames| {
                        // SAFETY: the stream was opened with two 16-bit channels, and the buffer is ours until we return.
                        fill(unsafe { std::slice::from_raw_parts_mut(data.cast(), frames as usize) });
                        AudioCallbackResult::Continue
                    }))
            },
            512,
        )
    }

    /// Mono. What does not fit into `heard` is lost.
    pub fn input(rate: u32, heard: Arc<RingBuffer<i16, 0x4000>>) -> Self {
        Self::run(
            "Microphone",
            move |builder| {
                let heard = heard.clone();
                builder.direction(AudioDirection::Input).channel_count(1).sample_rate(rate as i32).data_callback(
                    Box::new(move |_, data, frames| {
                        // SAFETY: as above, with one channel.
                        heard.push(unsafe { std::slice::from_raw_parts(data.cast_const().cast(), frames as usize) });
                        AudioCallbackResult::Continue
                    }),
                )
            },
            0,
        )
    }
}

impl Drop for Stream {
    /// Returns once the callback cannot run any more.
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Close);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn keep_open(
    name: &str,
    configure: impl Fn(AudioStreamBuilder) -> AudioStreamBuilder,
    least_buffer: i32,
    lost: &Sender<Command>,
    commands: &Receiver<Command>,
) {
    let open = |number: u64| {
        let lost = lost.clone();
        let stream = configure(AudioStreamBuilder::new()?)
            .format(AudioFormat::PCM_I16)
            .error_callback(Box::new(move |_, error| drop(lost.send(Command::Lost(number, error)))))
            .open_stream()?;
        if least_buffer != 0 {
            // ndk 0.9 takes the size that the system answers with for an error. The size in use is in the log below.
            let _ = stream.set_buffer_size_in_frames(least_buffer.max(2 * stream.frames_per_burst()));
        }
        stream.request_start()?;
        Ok::<_, AudioError>(stream)
    };
    let mut reported = false;
    for number in 0.. {
        let stream = open(number);
        match &stream {
            Ok(stream) => {
                log::info!(target: "Audio", "{name}: {} Hz, {} frames of {} at once", stream.sample_rate(),
                    stream.buffer_size_in_frames(), stream.frames_per_burst());
                reported = false;
            }
            // The microphone is refused until the user allows it. Say so once.
            Err(error) if !reported => {
                log::error!(target: "Audio", "{name}: cannot open the device: {error}");
                reported = true;
            }
            Err(_) => {}
        }
        loop {
            let command = match &stream {
                Ok(_) => commands.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Err(_) => commands.recv_timeout(Duration::from_secs(1)),
            };
            match command {
                Ok(Command::Lost(which, error)) if which == number => {
                    log::warn!(target: "Audio", "{name}: lost the device: {error}");
                    break;
                }
                // Of a stream that is closed already
                Ok(Command::Lost(..)) => {}
                Err(RecvTimeoutError::Timeout) => break,
                Ok(Command::Close) | Err(RecvTimeoutError::Disconnected) => {
                    stream.map(close).ok();
                    return;
                }
            }
        }
        stream.map(close).ok();
    }
}

/// Stops first: some versions of Android crash when a stream is closed while its callback runs.
fn close(stream: AudioStream) {
    if stream.request_stop().is_ok() {
        let _ = stream.wait_for_state_change(AudioStreamState::Stopping, 200_000_000);
    }
}
