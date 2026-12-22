// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/tests/audio_core/merryhime_3ds_audio/merry_audio/{merry_audio,service_fixture}.{h,cpp}, which
// is https://github.com/merryhime/3ds-audio. Copyright merryhime and Citra / Azahar Emulator Project contributors.
//! Unit `rf-delta-tests-audio`: what a program for the console does to get sound, on a DSP without a console around it.
//!
//! The test programs ran on hardware, so what they expect is what the firmware does. `dsp::DSP` and the kernel are left
//! out: an event is waited for by ticking the DSP until it raises the interrupt.

use bytemuck::Pod;
use cal3ds_api::dsp::{DspEvent, DspInterrupt, DspPipe, DspPort};
use cal3ds_api::pacing::Pacing;
use cal3ds_api::regions::{DSP_RAM_PADDR, FCRAM_PADDR};
use cal3ds_api::settings::{AudioEmulation, SinkType};
use cal3ds_api::{PAddr, Settings};
use cal3ds_audio::dsp_memory::{
    DspConfig, MixBuffers, SOURCES, SourceConfig, SourceStatus, Word, dsp_dirty, source_dirty,
};
use cal3ds_mem::GuestMemory;
use std::sync::Arc;

/// Data memory of the DSP, which it addresses in 16-bit words.
const DSP_DATA_PADDR: u32 = DSP_RAM_PADDR + 0x4_0000;
/// Half a minute of sound. The C++ waits forever.
const MOST_TICKS: usize = 6000;

/// Where the pipe says that a structure is, in its order.
#[derive(Clone, Copy)]
enum Structure {
    FrameCounter = 0,
    SourceConfigs = 1,
    SourceStatuses = 2,
    DspConfig = 4,
    Mix = 7,
}

pub fn open(memory: &Arc<GuestMemory>, kind: AudioEmulation) -> Box<dyn DspPort> {
    let settings = Settings { output_type: SinkType::Null, audio_emulation: kind, ..Settings::default() };
    cal3ds_audio::open(memory.clone(), &settings, Arc::new(Pacing::default()))
}

/// Ticks until there are `len` bytes to read, and takes them. With a thread of its own the DSP may be in the middle of its
/// answer, so the first byte is not enough, at which the C++ stops.
pub fn wait_for_reply(dsp: &mut dyn DspPort, pipe: DspPipe, len: usize) -> Vec<u8> {
    for _ in 0..MOST_TICKS {
        if dsp.pipe_readable(pipe) >= len {
            return dsp.pipe_read(pipe, len);
        }
        dsp.tick(1.0);
    }
    panic!("the DSP does not answer on {pipe:?}");
}

/// `AudioState` and the fixture of the C++. Both regions are used in turns: the program writes one while the DSP reads the
/// other.
pub struct Audio {
    memory: Arc<GuestMemory>,
    dsp: Box<dyn DspPort>,
    /// Physical addresses in both regions.
    structures: Vec<[u32; 2]>,
    frame_id: u16,
    allocated: u32,
}

impl Audio {
    /// `audioInit`. HLE takes any `firmware`.
    pub fn new(kind: AudioEmulation, firmware: &[u8]) -> Self {
        let memory = GuestMemory::new(false).unwrap();
        let dsp = open(&memory, kind);
        let mut audio = Self { memory, dsp, structures: Vec::new(), frame_id: 4, allocated: 0 };
        audio.dsp.unload_component(); // As programs do, with nothing loaded yet
        audio.dsp.load_component(firmware);
        audio.dsp.pipe_write(DspPipe::Audio, &[0; 4]); // Initialize
        audio.dsp.set_semaphore(0x4000); // There is data
        audio.wait_for_sync();

        assert_eq!(audio.dsp.pipe_read(DspPipe::Audio, 2), [15, 0], "is this the right version of the firmware?");
        let addresses = audio.dsp.pipe_read(DspPipe::Audio, 30);
        assert_eq!(addresses.len(), 30);
        let physical = |word: u32| DSP_DATA_PADDR + word * 2;
        audio.structures = addresses
            .as_chunks()
            .0
            .iter()
            .map(|word| u32::from(u16::from_le_bytes(*word)))
            .map(|word| [physical(word), physical(word | 0x1_0000)])
            .collect();

        audio.dsp.set_semaphore(0x4000);
        audio.write(audio.structures[Structure::FrameCounter as usize][0], &[audio.frame_id]);
        audio.frame_id += 1;
        audio.dsp.set_semaphore(0x2000);
        audio
    }

    /// `linearAlloc`: the physical address of `samples` in FCRAM.
    pub fn alloc(&mut self, samples: &[i16]) -> u32 {
        let address = FCRAM_PADDR + self.allocated;
        self.write(address, samples);
        self.allocated += size_of_val(samples) as u32;
        address
    }

    pub fn wait_for_sync(&mut self) {
        const AUDIO: DspEvent = DspEvent { kind: DspInterrupt::Pipe, pipe: DspPipe::Audio };
        let mut events = Vec::new();
        for _ in 0..MOST_TICKS {
            self.dsp.take_events(&mut events);
            if events.contains(&AUDIO) {
                return;
            }
            self.dsp.tick(1.0);
        }
        panic!("no interrupt of the audio pipe");
    }
    /// The region of this frame is written. The other one is next.
    pub fn notify_dsp(&mut self) {
        self.write(self.address(Structure::FrameCounter), &[self.frame_id]);
        self.frame_id += 1;
        self.dsp.set_semaphore(0x2000);
    }

    /// A region is written by the program after it was read, so there is only one at a time.
    fn address(&self, structure: Structure) -> u32 {
        self.structures[structure as usize][usize::from(self.frame_id % 2)]
    }
    fn write<T: Pod>(&self, address: u32, data: &[T]) {
        assert!(self.memory.write_phys(PAddr(address), bytemuck::cast_slice(data)));
    }
    fn read<T: Pod>(&self, address: u32) -> T {
        self.memory.phys(PAddr(address), size_of::<T>() as u32).unwrap().read(0).unwrap()
    }
    fn edit<T: Pod>(&self, address: u32, change: impl FnOnce(&mut T)) {
        let mut value = self.read(address);
        change(&mut value);
        self.write(address, &[value]);
    }

    /// Changes the configuration of source `index`, and marks what is in `dirty` as new.
    pub fn edit_source(&self, index: usize, dirty: u32, change: impl FnOnce(&mut SourceConfig)) {
        let address = self.address(Structure::SourceConfigs) + (index * size_of::<SourceConfig>()) as u32;
        self.edit(address, |config: &mut SourceConfig| {
            change(config);
            config.dirty = Word::new(config.dirty.get() | dirty);
        });
    }
    pub fn edit_dsp(&self, dirty: u32, change: impl FnOnce(&mut DspConfig)) {
        self.edit(self.address(Structure::DspConfig), |config: &mut DspConfig| {
            change(config);
            config.dirty = Word::new(config.dirty.get() | dirty);
        });
    }
    /// Of source 0.
    pub fn status(&self) -> SourceStatus {
        self.read(self.address(Structure::SourceStatuses))
    }
    /// The front left channel of the first auxiliary bus.
    pub fn mix1_left(&self) -> [i32; 160] {
        let mix: MixBuffers = self.read(self.address(Structure::Mix));
        mix[0][0].map(|sample| sample.get() as i32)
    }

    /// `initSharedMem`: all sources off, without filters, and heard on the left and right of the first mix.
    pub fn init_shared_memory(&self) {
        let one = Word::from_float(1.0);
        let off = Word::from_float(0.0);
        for index in 0..SOURCES {
            use source_dirty::*;
            let gains = GAIN | GAIN << 1 | GAIN << 2;
            let dirty = ENABLE | INTERPOLATION | RATE_MULTIPLIER | FILTERS_ENABLED | gains | SYNC_COUNT | RESET;
            self.edit_source(index, dirty, |config| {
                config.enable = 0;
                config.interpolation_mode = 2; // None
                config.rate_multiplier = one;
                config.filters_enabled = 0;
                config.gain = [[one, one, off, off], [off; 4], [off; 4]];
                config.sync_count = 1;
            });
        }
        use dsp_dirty::*;
        let returns = AUX_RETURN_VOLUME | AUX_RETURN_VOLUME << 1;
        self.edit_dsp(MASTER_VOLUME | returns | OUTPUT_FORMAT | CLIPPING_MODE | HEADPHONES_CONNECTED, |config| {
            config.master_volume = one;
            config.aux_return_volume = [off; 2];
            config.output_format = 1; // Stereo
            config.clipping_mode = 0;
            config.headphones_connected = 0;
        });
    }
}

/// `audioExit`
impl Drop for Audio {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.dsp.pipe_write(DspPipe::Audio, &[1, 0, 0, 0]); // Shut down
            self.dsp.unload_component();
        }
    }
}
