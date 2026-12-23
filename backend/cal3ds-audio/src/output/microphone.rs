// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-output`: what the microphone of the console hears.

use cal3ds_api::Settings;
use cal3ds_api::host::Host;
use cal3ds_api::settings::InputType;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static LISTENS: AtomicBool = AtomicBool::new(false);

/// Whether a game samples the microphone of the device now, for an app that has to ask the user for it. Until it is
/// allowed the game hears silence, and from then on the microphone, a second later at most.
pub fn listens() -> bool {
    LISTENS.load(Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MicFormat {
    pub signed: bool,
    /// 8 or 16.
    pub bits: u8,
    pub rate: u32,
}

/// `mic:u` reads every 15 samples and takes what there is. A host that makes sound as it is asked for gives this many.
#[cfg(not(target_os = "android"))]
const SAMPLES_PER_READ: usize = 16;

const NOISE_8: [u8; 16] =
    [0xFC, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xF5, 0xFF, 0xFF, 0xFF, 0xFF, 0x8E, 0xFF];
const NOISE_16: [u8; 32] = [
    0x64, 0x61, 0x74, 0x61, 0x56, 0xD7, 0x00, 0x00, 0x48, 0xF7, 0x86, 0x05, 0x77, 0x1A, 0xF4, 0x1F, //
    0x28, 0x0F, 0x6B, 0xEB, 0x1C, 0xC0, 0xCB, 0x9D, 0x46, 0x90, 0xDF, 0x98, 0xEA, 0xAE, 0xB5, 0xC4,
];

/// What `mic:u` samples: the host's microphone, noise, or silence.
///
/// The microphone of an Android device is opened here while a game samples. It is silent for as long as the user does not
/// allow it. Elsewhere [`Host::microphone`] is asked.
pub struct Microphone {
    input: Input,
    /// Of the last `start`.
    format: MicFormat,
    sampling: bool,
}

enum Input {
    Null,
    Static,
    Device(Device),
}

impl Microphone {
    pub fn open(host: Arc<dyn Host>, settings: &Settings) -> Self {
        let input = match settings.input_type {
            InputType::Null => Input::Null,
            InputType::Static => Input::Static,
            InputType::Auto | InputType::Cubeb | InputType::OpenAl => Input::Device(Device::new(host)),
        };
        Self { input, format: MicFormat { signed: true, bits: 16, rate: 16360 }, sampling: false }
    }

    pub fn start(&mut self, format: MicFormat) {
        if let Input::Device(device) = &mut self.input {
            if self.sampling {
                return;
            }
            device.start(format.rate);
            LISTENS.store(true, Relaxed);
        }
        self.format = format;
        self.sampling = true;
    }

    pub fn stop(&mut self) {
        if let Input::Device(device) = &mut self.input {
            device.stop();
            LISTENS.store(false, Relaxed);
        }
        self.sampling = false;
    }

    pub fn is_sampling(&self) -> bool {
        self.sampling
    }

    pub fn set_rate(&mut self, rate: u32) {
        if let Input::Device(device) = &mut self.input
            && self.sampling
        {
            device.stop();
            device.start(rate);
            self.format.rate = rate;
        }
    }

    /// Samples since the last call, in the format asked for.
    pub fn read(&mut self) -> Vec<u8> {
        if !self.sampling {
            return Vec::new();
        }
        match &mut self.input {
            Input::Null => Vec::new(),
            Input::Static if self.format.bits == 8 => NOISE_8.to_vec(),
            Input::Static => NOISE_16.to_vec(),
            Input::Device(device) => encode(&device.read(self.format.rate), self.format),
        }
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The C++ gives signed samples to games that ask for unsigned ones, for want of a device that has them.
fn encode(samples: &[i16], format: MicFormat) -> Vec<u8> {
    let zero = if format.signed { 0 } else { 0x8000 };
    let samples = samples.iter().map(|&sample| sample as u16 ^ zero);
    if format.bits == 8 {
        samples.map(|sample| (sample >> 8) as u8).collect()
    } else {
        samples.flat_map(u16::to_le_bytes).collect()
    }
}

#[cfg(target_os = "android")]
use android::Device;
#[cfg(target_os = "android")]
mod android {
    use super::*;
    use crate::output::aaudio::Stream;
    use cal3ds_common::host::RingBuffer;

    #[derive(Default)]
    pub struct Device(Option<(Stream, Arc<RingBuffer<i16, 0x4000>>)>);

    impl Device {
        pub fn new(_: Arc<dyn Host>) -> Self {
            Self::default()
        }
        pub fn start(&mut self, rate: u32) {
            let heard = Arc::new(RingBuffer::new());
            self.0 = Some((Stream::input(rate, heard.clone()), heard));
        }
        pub fn stop(&mut self) {
            self.0 = None;
        }
        pub fn read(&mut self, _rate: u32) -> Vec<i16> {
            let Some((_, heard)) = &self.0 else { return Vec::new() };
            let mut samples = vec![0; heard.len()];
            let count = heard.pop(&mut samples);
            samples.truncate(count);
            samples
        }
    }
}

#[cfg(not(target_os = "android"))]
struct Device(Arc<dyn Host>);
#[cfg(not(target_os = "android"))]
impl Device {
    fn new(host: Arc<dyn Host>) -> Self {
        Self(host)
    }
    fn start(&mut self, _rate: u32) {}
    fn stop(&mut self) {}
    fn read(&mut self, rate: u32) -> Vec<i16> {
        let mut samples = [0; SAMPLES_PER_READ];
        let count = self.0.microphone(rate, &mut samples);
        samples[..count.min(SAMPLES_PER_READ)].to_vec()
    }
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;
    use cal3ds_api::host::{HostEvent, InputState};

    struct TestHost;
    impl Host for TestHost {
        fn input(&self) -> InputState {
            InputState::default()
        }
        fn event(&self, _: HostEvent) {}
        fn microphone(&self, rate: u32, out: &mut [i16]) -> usize {
            out[..4].copy_from_slice(&[0, -0x8000, 0x7FFF, rate as i16]);
            4
        }
    }

    fn microphone(input_type: InputType) -> Microphone {
        Microphone::open(Arc::new(TestHost), &Settings { input_type, ..Settings::default() })
    }

    #[test]
    fn device_gives_the_four_formats() {
        let mut mic = microphone(InputType::Auto);
        assert!(!mic.is_sampling());
        assert!(mic.read().is_empty());
        let mut hear = |signed, bits| {
            mic.start(MicFormat { signed, bits, rate: 0x1234 });
            assert!(mic.is_sampling());
            let samples = mic.read();
            mic.stop();
            samples
        };
        assert_eq!(hear(true, 16), [0, 0, 0, 0x80, 0xFF, 0x7F, 0x34, 0x12]);
        assert_eq!(hear(false, 16), [0, 0x80, 0, 0, 0xFF, 0xFF, 0x34, 0x92]);
        assert_eq!(hear(true, 8), [0, 0x80, 0x7F, 0x12]);
        assert_eq!(hear(false, 8), [0x80, 0, 0xFF, 0x92]);
        assert!(!mic.is_sampling());
    }

    #[test]
    fn device_changes_its_rate_and_ignores_a_second_start() {
        let mut mic = microphone(InputType::OpenAl);
        mic.set_rate(5);
        mic.start(MicFormat { signed: true, bits: 16, rate: 1 });
        mic.start(MicFormat { signed: true, bits: 8, rate: 2 });
        assert_eq!(mic.read()[6..], [1, 0]);
        mic.set_rate(3);
        assert_eq!(mic.read()[6..], [3, 0]);
    }

    #[test]
    fn noise_and_silence() {
        let mut mic = microphone(InputType::Static);
        mic.start(MicFormat { signed: false, bits: 8, rate: 8182 });
        assert_eq!(mic.read(), NOISE_8);
        mic.start(MicFormat { signed: true, bits: 16, rate: 8182 });
        assert_eq!(mic.read(), NOISE_16);
        let mut mic = microphone(InputType::Null);
        mic.start(MicFormat { signed: true, bits: 16, rate: 8182 });
        assert!(mic.is_sampling() && mic.read().is_empty());
    }
}
