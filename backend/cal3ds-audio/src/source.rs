// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/audio_core/hle/source.{h,cpp}. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `audio-dsp-hle-voices`: DSP HLE shared memory layout, codecs, interpolation, filters and the 24 sources.
//!
//! One of the 24 voices: buffer queue, decoding, filters, and gain into the three mixes.

mod filters;
#[cfg(test)]
mod tests;

use crate::codec::{self, Interpolator, Samples};
use crate::dsp_memory::{Dsp32, SourceConfig, SourceStatus, Word, source_dirty as dirty};
use bytemuck::{CheckedBitPattern, NoUninit};
use cal3ds_api::dsp::{SAMPLES_PER_FRAME, StereoFrame};
use cal3ds_api::{PAddr, State, StateError, StateReader, StateWriter};
use cal3ds_mem::GuestMemory;
use filters::Filters;

/// Four channels of one frame.
pub type QuadFrame = [[i32; 4]; SAMPLES_PER_FRAME];

const SILENCE: StereoFrame = [[0; 2]; SAMPLES_PER_FRAME];
/// Frames for which a source that waited for more goes on waiting once the emulation runs again.
const FRAMES_TO_WAIT: u32 = 8;
/// Samples over which a source goes silent when it starts to wait, and comes back.
const WAIT_RAMP: usize = 32;
/// Buffers a source may begin in one frame. The C++ has no limit, and hangs when a looping buffer has no samples or
/// the rate is absurd. This is enough for a loop of one sample at 64 times the speed.
const MOST_BUFFERS_PER_FRAME: usize = 64 * SAMPLES_PER_FRAME;

/// What became of a voice that mixing ahead had to guess about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WaitOutcome {
    #[default]
    None,
    /// The game gave it more to play.
    WentOn,
    /// Nothing came: it played what it had left and ran out.
    Ended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, NoUninit, CheckedBitPattern)]
#[repr(u8)]
enum Format {
    Pcm8,
    Pcm16,
    Adpcm,
    Unknown,
}
impl Format {
    fn of_flags(flags: u16) -> Self {
        match flags >> 2 & 3 {
            0 => Self::Pcm8,
            1 => Self::Pcm16,
            2 => Self::Adpcm,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, NoUninit, CheckedBitPattern)]
#[repr(C)]
struct Buffer {
    physical_address: u32,
    /// In samples.
    length: u32,
    /// Where the first time through begins. Loops begin at 0.
    play_position: u32,
    /// y[n-1] and y[n-2], used if `adpcm_dirty`.
    adpcm_history: [i16; 2],
    id: u16,
    adpcm_dirty: bool,
    is_looping: bool,
    stereo: bool,
    format: Format,
    /// Not the embedded buffer.
    from_queue: bool,
    has_played: bool,
}
impl Buffer {
    /// The DSP's DMA drops the low bits, the way the firmware sets it up.
    fn start(&self) -> u32 {
        self.physical_address & !3
    }
    fn pcm16_bytes(&self) -> u32 {
        if self.stereo { 4 } else { 2 }
    }
}

/// The part of a voice that has a fixed size. The order of the fields leaves no gaps.
#[derive(Clone, Copy, Debug, PartialEq, NoUninit, CheckedBitPattern)]
#[repr(C)]
struct Voice {
    interpolator: Interpolator,
    rate: f32,
    filters: Filters,

    /// By mix and channel.
    gain: [[f32; 4]; 3],
    /// Where a ramp to `gain` begins, for the mixes in `ramping`.
    ramp_start: [[f32; 4]; 3],

    adpcm_coefficients: [i16; 16],
    adpcm_history: [i16; 2],

    current: Buffer,
    /// Samples of `current` that are used up.
    sample_number: u32,

    sync_count: u16,
    /// 0 when all has been played.
    current_id: u16,
    /// 0 while something is played.
    last_id: u16,
    /// Bit per mix.
    ramping: u8,
    /// Otherwise samples are held. Polyphase plays as linear, as in the C++.
    linear: bool,
    /// Of buffers that are still to come.
    stereo: bool,
    /// Of buffers that are still to come.
    format: Format,
    enabled: bool,
    /// `current_id` was changed since the last status.
    id_changed: bool,
    /// The game made `current` longer or shorter. `Playing::samples` has the right length, but the samples are read
    /// again before they are used.
    reread: bool,
    padding: [u8; 3],
}
impl Default for Voice {
    fn default() -> Self {
        Self {
            interpolator: Interpolator::default(),
            rate: 1.0,
            filters: Filters::default(),
            gain: [[0.0; 4]; 3],
            ramp_start: [[0.0; 4]; 3],
            adpcm_coefficients: [0; 16],
            adpcm_history: [0; 2],
            current: Buffer {
                physical_address: 0,
                length: 0,
                play_position: 0,
                adpcm_history: [0; 2],
                id: 0,
                adpcm_dirty: false,
                is_looping: false,
                stereo: false,
                format: Format::Adpcm,
                from_queue: false,
                has_played: false,
            },
            sample_number: 0,
            sync_count: 0,
            current_id: 0,
            last_id: 0,
            ramping: 0,
            linear: true,
            stereo: false,
            format: Format::Adpcm,
            enabled: false,
            id_changed: false,
            reread: false,
            padding: [0; 3],
        }
    }
}

#[derive(Clone, Default)]
struct Playing {
    voice: Voice,
    /// The lowest id is played first, and of equal ones the oldest.
    queue: Vec<Buffer>,
    /// Decoded samples of `voice.current` from `sample_number` on.
    samples: Samples,
}

pub struct Source {
    index: usize,
    playing: Playing,
    frame: StereoFrame,
    /// Both as they were when the DSP went to sleep.
    asleep: Option<Box<(Playing, StereoFrame)>>,
    /// Frames for which it still waits for more from the game rather than use up the last of what it has, see
    /// [`Self::tick_ahead`].
    frames_to_wait: u32,
    /// The last frame was one it waited in.
    waiting: bool,
    outcome: WaitOutcome,
}
impl Source {
    pub fn new(index: usize) -> Self {
        Self {
            index,
            playing: Playing::default(),
            frame: SILENCE,
            asleep: None,
            frames_to_wait: 0,
            waiting: false,
            outcome: WaitOutcome::None,
        }
    }
    pub fn reset(&mut self) {
        self.playing = Playing::default();
        self.frame = SILENCE;
        self.frames_to_wait = 0;
        self.waiting = false;
    }
    pub fn sleep(&mut self) {
        self.asleep = Some(Box::new((self.playing.clone(), self.frame)));
    }
    /// Goes back to what [`Self::sleep`] kept, or to the state after a reset if there was no sleep.
    pub fn wake(&mut self) {
        (self.playing, self.frame) = self.asleep.take().map_or((Playing::default(), SILENCE), |kept| *kept);
    }

    /// Reads `config`, clears its dirty bits, and makes a frame.
    pub fn tick(&mut self, memory: &GuestMemory, config: &mut SourceConfig, coefficients: &[i16; 16]) -> SourceStatus {
        self.take_config(config, coefficients);
        if self.playing.voice.reread {
            // At once, as in the C++: the source may be off or wait, and the game may write to the buffer meanwhile.
            self.playing.refresh(memory);
        }
        if self.playing.voice.enabled {
            let would_run_out = (self.frames_to_wait != 0 || self.waiting) && self.would_run_out();
            if self.frames_to_wait != 0 && would_run_out {
                // The game has only just been told how far this source got.
                self.frames_to_wait -= 1;
                self.wait_frame();
            } else {
                if self.waiting {
                    self.outcome = if would_run_out { WaitOutcome::Ended } else { WaitOutcome::WentOn };
                }
                self.frames_to_wait = 0;
                self.generate_frame(memory);
            }
        }
        self.status()
    }
    /// Takes the configuration but makes no frame, because the device has more than enough waiting.
    pub fn tick_without_frame(&mut self, config: &mut SourceConfig, coefficients: &[i16; 16]) -> SourceStatus {
        self.take_config(config, coefficients);
        self.status()
    }
    /// A frame with the configuration of the last one, which the game was not asked for yet: the emulation is held
    /// up, and the device would go without sound.
    ///
    /// The game could not hand over more in the meantime. So a source that would use up the last of what it has stays
    /// where it is and is silent, rather than be reported as having run out. It keeps waiting for a few frames once
    /// the emulation runs again, which is when a stream gets its next block. A sound that was at its end anyway ends
    /// that little later.
    pub fn tick_ahead(&mut self, memory: &GuestMemory) {
        if !self.playing.voice.enabled {
            return;
        }
        if self.would_run_out() {
            self.frames_to_wait = FRAMES_TO_WAIT;
            self.wait_frame();
        } else {
            self.generate_frame(memory);
        }
    }

    /// Adds the frame to `out` with the gains of mix number `mix`.
    pub fn mix_into(&mut self, mix: usize, out: &mut QuadFrame) {
        let voice = &mut self.playing.voice;
        let ramping = voice.ramping & 1 << mix != 0;
        voice.ramping &= !(1 << mix);
        if !voice.enabled {
            return;
        }
        let gain = voice.gain[mix];
        // Stereo becomes quadraphonic: left to 0 and 2, right to 1 and 3.
        let scaled = |gain: f32, sample: i16| (gain * f32::from(sample)) as i32;
        if ramping {
            let start = voice.ramp_start[mix];
            let scale = 1.0 / (SAMPLES_PER_FRAME - 1) as f32;
            for (n, (out, sample)) in out.iter_mut().zip(&self.frame).enumerate() {
                let progress = n as f32 * scale;
                for channel in 0..4 {
                    let gain = start[channel] + (gain[channel] - start[channel]) * progress;
                    out[channel] = out[channel].wrapping_add(scaled(gain, sample[channel & 1]));
                }
            }
            return;
        }
        // Most mixes get nothing of a source: the two for effects in a game that has none, the rear channels of
        // anything in stereo. A gain of 0 adds nothing, so those are left alone, and the loop that remains is plain
        // enough to be done several samples at a time.
        for side in [0, 2] {
            let [left, right] = [gain[side], gain[side + 1]];
            if left != 0.0 || right != 0.0 {
                for (out, sample) in out.iter_mut().zip(&self.frame) {
                    out[side] = out[side].wrapping_add(scaled(left, sample[0]));
                    out[side + 1] = out[side + 1].wrapping_add(scaled(right, sample[1]));
                }
            }
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.playing.voice.enabled
    }
    /// It waited in the last frame for more from the game.
    pub fn is_waiting(&self) -> bool {
        self.playing.voice.enabled && self.waiting
    }
    /// Frames it can still fill. `None` if it is off or has more queued.
    pub fn frames_left(&self) -> Option<u32> {
        let Playing { voice, queue, samples } = &self.playing;
        (voice.enabled && queue.is_empty())
            .then(|| (samples.len() as f32 / (voice.rate * SAMPLES_PER_FRAME as f32)) as u32)
    }
    /// The outcome of a wait that ended since this was last asked.
    pub fn take_wait_outcome(&mut self) -> WaitOutcome {
        std::mem::take(&mut self.outcome)
    }

    /// Whether making a frame now would use up all there is to play.
    fn would_run_out(&self) -> bool {
        let Playing { voice, queue, samples } = &self.playing;
        // What the interpolation takes in for a frame, and the samples it keeps back.
        let needed = ((voice.rate * SAMPLES_PER_FRAME as f32) as usize).saturating_add(4);
        // A buffer that loops is in the queue while it plays.
        queue.is_empty() && samples.len() < needed
    }
    /// Silence, reached from where the last frame ended.
    fn wait_frame(&mut self) {
        let last = self.frame[SAMPLES_PER_FRAME - 1];
        self.frame = SILENCE;
        if !self.waiting {
            for (n, sample) in self.frame[..WAIT_RAMP].iter_mut().enumerate() {
                *sample = last.map(|s| weighted(s, WAIT_RAMP - n));
            }
        }
        self.waiting = true;
    }

    fn take_config(&mut self, config: &mut SourceConfig, coefficients: &[i16; 16]) {
        let flags = std::mem::take(&mut config.dirty).get();
        if flags == 0 {
            return;
        }
        let is_dirty = |bit: u32| flags & bit != 0;

        if is_dirty(dirty::RESET) {
            self.reset();
        }
        let Playing { voice, queue, samples } = &mut self.playing;
        if is_dirty(dirty::PARTIAL_RESET) {
            queue.clear();
        }
        if is_dirty(dirty::ENABLE) {
            voice.enabled = config.enable != 0;
        }
        if is_dirty(dirty::SYNC_COUNT) {
            voice.sync_count = config.sync_count;
        }
        if is_dirty(dirty::RATE_MULTIPLIER) {
            voice.rate = config.rate_multiplier.float();
            // Written so that NaN counts as invalid too. The firmware makes garbage of such a rate.
            if !(voice.rate > 0.0) {
                log::error!("source {} was given an invalid rate multiplier: {}", self.index, voice.rate);
                voice.rate = 1.0;
            }
        }
        if is_dirty(dirty::ADPCM_COEFFICIENTS) {
            voice.adpcm_coefficients = *coefficients;
        }
        for mix in 0..3 {
            if is_dirty(dirty::GAIN << mix) {
                voice.ramp_start[mix] = voice.gain[mix];
                voice.ramping |= 1 << mix;
                voice.gain[mix] = config.gain[mix].map(Word::float);
            }
        }
        if is_dirty(dirty::FILTERS_ENABLED) {
            voice.filters.enable(config.filters_enabled);
        }
        if is_dirty(dirty::SIMPLE_FILTER) {
            voice.filters.set_simple(config.simple_filter);
        }
        if is_dirty(dirty::BIQUAD_FILTER) {
            voice.filters.set_biquad(config.biquad_filter);
        }
        if is_dirty(dirty::INTERPOLATION) {
            // The C++ hangs on a mode that does not exist. Here it plays as linear.
            voice.linear = config.interpolation_mode != 2;
            if config.interpolation_mode > 2 {
                log::error!("source {}: unknown interpolation mode {}", self.index, config.interpolation_mode);
            }
        }
        if is_dirty(dirty::FORMAT | dirty::EMBEDDED_BUFFER) {
            voice.format = Format::of_flags(config.flags1);
        }
        if is_dirty(dirty::MONO_OR_STEREO | dirty::EMBEDDED_BUFFER) {
            voice.stereo = config.flags1 & 3 == 2;
        }
        let is_looping = config.flags2 & 2 != 0;
        if is_dirty(dirty::PARTIAL_EMBEDDED_BUFFER) {
            voice.resize_current(samples, config.length.get(), is_looping);
        }

        let (stereo, format) = (voice.stereo, voice.format);
        let mut enqueue = |buffer: Buffer| {
            // Luigi's Mansion: Dark Moon gives lengths that went below 0, which would take up all the memory of the
            // host. It is not known what the game reads from the DSP to get there, so they are not played.
            if (buffer.length as i32) < 0 {
                log::error!("skipped a buffer of source {} with a bad length: {buffer:X?}", self.index);
            } else {
                queue.push(buffer);
            }
        };
        if is_dirty(dirty::EMBEDDED_BUFFER) {
            enqueue(Buffer {
                physical_address: config.physical_address.get(),
                length: config.length.get(),
                // Without its dirty bit it counts as 0.
                play_position: if is_dirty(dirty::PLAY_POSITION) { config.play_position.get() } else { 0 },
                adpcm_history: config.adpcm_yn.map(|y| y as i16),
                id: config.buffer_id,
                adpcm_dirty: config.flags2 & 1 != 0,
                is_looping,
                stereo,
                format,
                from_queue: false,
                has_played: false,
            });
        }
        if is_dirty(dirty::LOOP_RELATED) && config.loop_related.get() != 0 {
            log::warn!("source {}: unhandled complex loop {:#010X}", self.index, config.loop_related.get());
        }
        if is_dirty(dirty::BUFFER_QUEUE) {
            let new = std::mem::take(&mut config.buffers_dirty);
            for (_, buffer) in config.buffers.iter().enumerate().filter(|(i, _)| new >> i & 1 != 0) {
                enqueue(Buffer {
                    physical_address: buffer.physical_address.get(),
                    length: buffer.length.get(),
                    play_position: 0,
                    adpcm_history: buffer.adpcm_yn.map(|y| y as i16),
                    id: buffer.buffer_id,
                    adpcm_dirty: buffer.adpcm_dirty != 0,
                    is_looping: buffer.is_looping != 0,
                    stereo,
                    format,
                    from_queue: true,
                    has_played: false,
                });
            }
        }
    }

    fn generate_frame(&mut self, memory: &GuestMemory) {
        self.frame = SILENCE;
        self.playing.refresh(memory);

        if self.playing.samples.is_empty() {
            // The frame in which a sound begins is silent.
            if !self.playing.dequeue(memory, self.index) {
                let voice = &mut self.playing.voice;
                voice.enabled = false;
                voice.id_changed = true;
                voice.last_id = std::mem::take(&mut voice.current_id);
                self.waiting = false;
            }
            return;
        }

        let mut filled = 0;
        let mut begun = 0;
        while filled < SAMPLES_PER_FRAME {
            if self.playing.samples.is_empty() {
                if begun == MOST_BUFFERS_PER_FRAME || !self.playing.dequeue(memory, self.index) {
                    break;
                }
                begun += 1;
            }
            let Playing { voice, samples, .. } = &mut self.playing;
            let before = samples.len();
            voice.interpolator.run(samples, voice.rate, voice.linear, &mut self.frame, &mut filled);
            // What was really used up. Made from the rate instead, it would drift.
            voice.sample_number = voice.sample_number.wrapping_add((before - samples.len()) as u32);
        }
        self.playing.voice.filters.process(&mut self.frame);

        if self.waiting {
            // Back from a frame it waited in.
            self.waiting = false;
            for (n, sample) in self.frame[..WAIT_RAMP].iter_mut().enumerate() {
                *sample = sample.map(|s| weighted(s, n));
            }
        }
    }

    /// Games depend on `current_buffer_id` and its dirty flag to keep sound and picture together.
    fn status(&mut self) -> SourceStatus {
        let voice = &mut self.playing.voice;
        SourceStatus {
            is_enabled: voice.enabled.into(),
            current_buffer_id_dirty: std::mem::take(&mut voice.id_changed).into(),
            sync_count: voice.sync_count,
            buffer_position: Dsp32::new(voice.sample_number),
            current_buffer_id: voice.current_id,
            last_buffer_id: voice.last_id,
        }
    }
}

/// `sample` times `weight` out of [`WAIT_RAMP`], rounded towards 0.
fn weighted(sample: i16, weight: usize) -> i16 {
    (i32::from(sample) * weight as i32 / WAIT_RAMP as i32) as i16
}

impl Voice {
    /// The game changes the length of what plays now, and with it `is_looping`. It also sets the id, probably so that
    /// the firmware can check that it is the same buffer. The address in the configuration may be invalid; the one of
    /// the buffer counts.
    fn resize_current(&mut self, samples: &mut Samples, length: u32, is_looping: bool) {
        if self.current.physical_address == 0 {
            return; // Nothing was played yet.
        }
        // No game is known that does it with the other formats, and it is not known what the ADPCM history would be.
        if self.format != Format::Pcm16 || (length as i32) < 0 {
            log::error!("cannot change the length of a {:?} buffer to {length:#X}", self.format);
            return;
        }
        self.current = Buffer { length, stereo: self.stereo, format: self.format, is_looping, ..self.current };
        // Tomodachi Life makes the buffer shorter when the player skips a dialogue. What the firmware does then is
        // not known. Starting again is what the C++ does.
        if length < self.sample_number {
            self.sample_number = 0;
        }
        // The samples come later, because a tick without a frame has no memory to read them from. No region of memory
        // has more than this.
        let most = cal3ds_api::regions::FCRAM_N3DS_SIZE / self.current.pcm16_bytes();
        samples.resize((length - self.sample_number).min(most) as usize, [0; 2]);
        self.reread = true;
    }
}

impl Playing {
    /// Reads samples again that the game may have changed since they were decoded: a looping PCM16 buffer is written
    /// while it plays. `sample_number` is exact, so memory and samples stay in step.
    ///
    /// The C++ reads all that is left each time. This stops at what the next frame can use; the rest is read in the
    /// frames that use it.
    fn refresh(&mut self, memory: &GuestMemory) {
        let Self { voice, samples, .. } = self;
        let current = &voice.current;
        let reread = std::mem::take(&mut voice.reread);
        let loops = current.is_looping && current.format == Format::Pcm16 && current.physical_address != 0;
        if samples.is_empty() || !(reread || loops) {
            return;
        }
        let count = if reread { samples.len() } else { voice.interpolator.reach(voice.rate, SAMPLES_PER_FRAME) };
        let count = count.min(samples.len());

        let size = current.pcm16_bytes();
        let address = PAddr(current.start().wrapping_add(voice.sample_number.wrapping_mul(size)));
        let bytes = (count as u32 * size).min(memory.phys_len_from(address));
        let Some(source) = memory.phys(address, bytes) else {
            // All that is left lies past the end of memory. Kept, it would be silence for as long as the length says.
            samples.clear();
            return;
        };
        for (n, sample) in samples.iter_mut().take(count).enumerate() {
            let read = if current.stereo {
                source.read::<[i16; 2]>(n * 4)
            } else {
                source.read::<i16>(n * 2).map(|sample| [sample; 2])
            };
            let Some(read) = read else {
                // The buffer goes on where memory ends.
                samples.truncate(n);
                return;
            };
            *sample = read;
        }
    }

    /// Takes the next buffer from the queue and decodes it. `false` if there is none.
    fn dequeue(&mut self, memory: &GuestMemory, index: usize) -> bool {
        debug_assert!(self.samples.is_empty());
        let Some((next, _)) = self.queue.iter().enumerate().min_by_key(|(_, buffer)| buffer.id) else { return false };
        let mut buffer = self.queue.remove(next);
        let voice = &mut self.voice;
        voice.reread = false;
        if buffer.adpcm_dirty {
            voice.adpcm_history = buffer.adpcm_history;
        }

        let (length, channels) = (buffer.length as usize, if buffer.stereo { 2 } else { 1 });
        let bytes = match buffer.format {
            Format::Pcm8 => length * channels,
            Format::Pcm16 => length * channels * 2,
            Format::Adpcm => codec::adpcm_bytes(length),
            Format::Unknown => 0,
        };
        // The C++ reads on where memory ends. Here the sound is over.
        let bytes = bytes.min(memory.phys_len_from(PAddr(buffer.start())) as usize);
        let Some(source) = memory.phys(PAddr(buffer.start()), bytes as u32) else {
            log::warn!("source {index} has a buffer at an invalid address: {buffer:X?}");
            return true;
        };
        let mut data = vec![0; bytes];
        source.copy_to(0, &mut data);
        self.samples = match buffer.format {
            Format::Pcm8 => codec::decode_pcm8(&data, channels, length),
            Format::Pcm16 => codec::decode_pcm16(&data, channels, length),
            Format::Adpcm => codec::decode_adpcm(&data, length, &voice.adpcm_coefficients, &mut voice.adpcm_history),
            Format::Unknown => {
                log::error!("source {index} has a buffer of an unknown format");
                Samples::new()
            }
        };

        // The first time through starts at the play position, which may lie past the end. Loops start at 0.
        let skipped = if buffer.has_played { 0 } else { self.samples.len().min(buffer.play_position as usize) };
        self.samples.drain(..skipped);
        voice.sample_number = skipped as u32;
        voice.current = buffer;
        voice.current_id = buffer.id;
        voice.last_id = 0;
        voice.id_changed = buffer.from_queue && !buffer.has_played;
        if buffer.is_looping {
            buffer.has_played = true;
            self.queue.push(buffer);
        }
        true
    }
}

impl State for Playing {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.bytes(bytemuck::bytes_of(&self.voice));
        w.pod(&(self.queue.len() as u32));
        w.bytes(bytemuck::cast_slice(&self.queue));
        w.pod(&(self.samples.len() as u32));
        let (front, back) = self.samples.as_slices();
        w.bytes(bytemuck::cast_slice(front));
        w.bytes(bytemuck::cast_slice(back));
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        self.voice = checked(r)?;
        if !(self.voice.rate > 0.0) {
            return Err(StateError::Invalid("a sound source has no rate"));
        }
        self.queue.clear();
        for _ in 0..r.pod::<u32>()? {
            self.queue.push(checked(r)?);
        }
        let samples = r.pod::<u32>()? as usize;
        let samples = r.bytes(samples.checked_mul(4).ok_or(StateError::Truncated)?)?;
        self.samples.clear();
        self.samples.extend(samples.chunks_exact(4).map(bytemuck::pod_read_unaligned::<[i16; 2]>));
        Ok(())
    }
}
fn checked<T: CheckedBitPattern>(r: &mut StateReader<'_>) -> Result<T, StateError> {
    bytemuck::checked::try_pod_read_unaligned(r.bytes(size_of::<T>())?)
        .map_err(|_| StateError::Invalid("a sound source has a value that does not exist"))
}

/// Everything, for both modes. The save states of the C++ leave out the ADPCM history, interpolation, filters and the
/// last id, so that a sound clicks when it goes on. An idle voice is saved whole too: rolling back one that was just
/// switched on must not lose what the game had set up before.
impl State for Source {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"DSPv", 1, |w| {
            self.playing.save(w);
            w.pod(&self.frames_to_wait);
            w.flag(self.waiting);
            if self.playing.voice.enabled || self.waiting {
                w.pod(&self.frame);
            } else {
                // A voice that is off is not mixed. Only a wait may still start from its last sample.
                w.pod(&self.frame[SAMPLES_PER_FRAME - 1]);
            }
            w.flag(self.asleep.is_some());
            if let Some((playing, frame)) = self.asleep.as_deref() {
                playing.save(w);
                w.pod(frame);
            }
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"DSPv", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            self.playing.load(r)?;
            self.frames_to_wait = r.pod()?;
            self.waiting = r.flag()?;
            if self.playing.voice.enabled || self.waiting {
                self.frame = r.pod()?;
            } else {
                self.frame = SILENCE;
                self.frame[SAMPLES_PER_FRAME - 1] = r.pod()?;
            }
            self.asleep = None;
            if r.flag()? {
                let mut playing = Playing::default();
                playing.load(r)?;
                self.asleep = Some(Box::new((playing, r.pod()?)));
            }
            Ok(())
        })
    }
}
