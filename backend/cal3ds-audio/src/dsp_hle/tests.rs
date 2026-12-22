// SPDX-License-Identifier: GPL-3.0-or-later
// The two tests of the pipes are ported from azahar-rf src/tests/audio_core/hle/hle.cpp. That one compares with the
// firmware; this one with what the firmware is known to answer.
//! Unit `audio-dsp-hle-core`: the DSP from its pipes and its memory, without a device.

use super::*;
use crate::dsp_memory::{Dsp32, Word, dsp_dirty, source_dirty};
use cal3ds_api::pacing::Pacing;
use cal3ds_api::regions::FCRAM_PADDR;
use cal3ds_api::settings::SinkType;

const SOUND: u32 = FCRAM_PADDR + 0x1000;
const LEVEL: i16 = 1000;
const INITIALIZE: u8 = 0;
const SHUTDOWN: u8 = 1;
const WAKE: u8 = 2;
const SLEEP: u8 = 3;

const AUDIO: DspEvent = DspEvent { kind: DspInterrupt::Pipe, pipe: DspPipe::Audio };
const BINARY: DspEvent = DspEvent { kind: DspInterrupt::Pipe, pipe: DspPipe::Binary };
const REGISTER: DspEvent = DspEvent { kind: DspInterrupt::Zero, pipe: DspPipe::Debug };

fn dsp() -> DspHle {
    let settings = Settings { output_type: SinkType::Null, ..Settings::default() };
    DspHle::new(GuestMemory::new(false).unwrap(), Output::new(&settings, Arc::new(Pacing::default())))
}
fn change(dsp: &mut DspHle, to: u8) {
    dsp.pipe_write(DspPipe::Audio, &[to, 0, 0, 0]);
}
fn events(dsp: &mut DspHle) -> Vec<DspEvent> {
    let mut events = Vec::new();
    dsp.take_events(&mut events);
    events
}
/// The application's side: writes to the region that the DSP reads next.
fn put<T: Pod>(dsp: &DspHle, offset: usize, value: T) {
    let inner = dsp.inner.lock();
    inner.write(inner.regions()[0] + offset, &[value]);
}
/// From the region that the DSP writes.
fn answer<T: Pod>(dsp: &DspHle, offset: usize) -> T {
    let inner = dsp.inner.lock();
    inner.read(inner.regions()[1] + offset)
}
fn last_frame(dsp: &DspHle) -> StereoFrame {
    answer(dsp, offset_of!(Region, final_samples))
}
fn ahead(dsp: &DspHle) -> Option<StereoFrame> {
    let mut frame = [[0; 2]; SAMPLES_PER_FRAME];
    dsp.inner.mix_ahead(&mut frame).then_some(frame)
}

/// A DSP that is on and plays `samples` samples of `LEVEL` on the left with source 3. Its first frame was silent.
fn playing(samples: u32) -> DspHle {
    let mut dsp = dsp();
    change(&mut dsp, INITIALIZE);
    dsp.pipe_read(DspPipe::Audio, 32);
    let data = vec![LEVEL; samples as usize];
    assert!(dsp.inner.lock().memory.write_phys(PAddr(SOUND), bytemuck::cast_slice(&data)));

    let mut source = SourceConfig::zeroed();
    source.dirty = Word::new(
        source_dirty::ENABLE | source_dirty::GAIN | source_dirty::EMBEDDED_BUFFER | source_dirty::INTERPOLATION,
    );
    source.enable = 1;
    source.interpolation_mode = 2;
    source.gain[0][0] = Word::from_float(1.0);
    source.physical_address = Dsp32::new(SOUND);
    source.length = Dsp32::new(samples);
    source.flags1 = 1 | 1 << 2;
    source.buffer_id = 77;
    put(&dsp, offset_of!(Region, source_config) + 3 * size_of::<SourceConfig>(), source);
    let mut config = DspConfig::zeroed();
    config.dirty = Word::new(dsp_dirty::MASTER_VOLUME);
    config.master_volume = Word::from_float(1.0);
    put(&dsp, offset_of!(Region, dsp_config), config);
    dsp.tick(1.0);
    events(&mut dsp);
    dsp
}

#[test]
fn initialising_tells_where_the_structures_are() {
    let mut dsp = dsp();
    assert_eq!((dsp.recv(0), dsp.pipe_readable(DspPipe::Audio)), (1, 0));
    change(&mut dsp, INITIALIZE);
    assert_eq!((dsp.recv(0), dsp.recv_ready(0)), (0, true));
    assert_eq!(events(&mut dsp), [AUDIO]);
    assert_eq!(dsp.pipe_readable(DspPipe::Audio), 32);
    assert_eq!(dsp.pipe_read(DspPipe::Audio, 2), [15, 0]);
    // More than there is gives what is there, more than 16 bits can say gives nothing.
    assert_eq!(dsp.pipe_read(DspPipe::Audio, 0x1_0000), []);
    let addresses: Vec<u16> = bytemuck::pod_collect_to_vec(&dsp.pipe_read(DspPipe::Audio, 0xFFFF));
    assert_eq!(
        addresses,
        [
            0xBFFF, 0x9E92, 0x8680, 0xA792, 0x9430, 0x8400, 0x8540, 0x9492, 0x8710, 0x8410, 0xA912, 0xAA12, 0xAAD2,
            0xAC52, 0xAC5C
        ]
    );
    assert_eq!(dsp.pipe_readable(DspPipe::Audio), 0);

    change(&mut dsp, SHUTDOWN);
    assert_eq!((dsp.recv(0), events(&mut dsp)), (1, vec![]));
    assert_eq!((dsp.tick(1.0), events(&mut dsp)), (1310720, vec![]));
}

#[test]
fn the_binary_pipe_answers_pokemon_x() {
    let mut dsp = dsp();
    let request: [u32; 8] = [1, 3, 1, u32::MAX, 1, 0, 1, 0x20];
    dsp.pipe_write(DspPipe::Binary, bytemuck::cast_slice(&request));
    assert_eq!(events(&mut dsp), [BINARY]);
    let reply: Vec<u32> = bytemuck::pod_collect_to_vec(&dsp.pipe_read(DspPipe::Binary, 32));
    assert_eq!(reply, [1, 0, 1, u32::MAX, 1, 0, 1, 0x20]);

    // A wrong size or codec gets no reply at all.
    dsp.pipe_write(DspPipe::Binary, &[1; 31]);
    dsp.pipe_write(DspPipe::Binary, &[2; 32]);
    dsp.pipe_write(DspPipe::Audio, &[INITIALIZE]);
    dsp.pipe_write(DspPipe::Dma, &[0; 4]);
    assert_eq!((events(&mut dsp), dsp.pipe_readable(DspPipe::Binary), dsp.recv(0)), (vec![], 0, 1));
}

#[test]
fn a_frame_goes_through_shared_memory() {
    let mut dsp = playing(1000);
    dsp.tick(1.0);
    assert_eq!(events(&mut dsp), [AUDIO]);
    assert_eq!(last_frame(&dsp)[2..], [[LEVEL, 0]; SAMPLES_PER_FRAME - 2]);
    let statuses: [SourceStatus; SOURCES] = answer(&dsp, offset_of!(Region, source_status));
    assert_eq!((statuses[3].is_enabled, statuses[3].current_buffer_id, statuses[4].is_enabled), (1, 77, 0));
    // What the application had marked is taken.
    let read = dsp.inner.lock().regions()[0];
    let source: SourceConfig =
        dsp.inner.lock().read(read + offset_of!(Region, source_config) + 3 * size_of::<SourceConfig>());
    let config: DspConfig = dsp.inner.lock().read(read + offset_of!(Region, dsp_config));
    assert_eq!((source.dirty.get(), source.buffer_id, config.dirty.get()), (0, 77, 0));
}

#[test]
fn the_dsp_reads_the_region_that_is_ahead() {
    let dsp = dsp();
    let [first, second] = REGIONS;
    for (a, b, read) in [
        (0, 0, second),
        (1, 0, first),
        (1, 2, second),
        (0xFFFF, 0, second),
        (0xFFFF, 0xFFFE, first),
        (0, 0xFFFF, first),
        (0xFFFE, 0xFFFF, second),
        // As in the C++, which asks about the first one first
        (0xFFFF, 0xFFFF, second),
    ] {
        let inner = dsp.inner.lock();
        inner.write(first + offset_of!(Region, frame_counter), &[a as u16]);
        inner.write(second + offset_of!(Region, frame_counter), &[b as u16]);
        assert_eq!(inner.regions(), [read, first + second - read], "{a:#X} {b:#X}");
    }
}

#[test]
fn a_bus_comes_back_from_the_application_a_frame_later() {
    let mut dsp = playing(1000);
    let mut config = DspConfig::zeroed();
    config.dirty = Word::new(dsp_dirty::AUX_BUS_ENABLE << 1 | dsp_dirty::AUX_RETURN_VOLUME << 1);
    config.aux_bus_enable[1] = 1;
    config.aux_return_volume[1] = Word::from_float(1.0);
    put(&dsp, offset_of!(Region, dsp_config), config);
    let mut sent = MixBuffers::zeroed();
    sent[1][1].fill(Word::new(50));
    put(&dsp, offset_of!(Region, mix), sent);
    let marker = [[[Word::new(5); 160]; 4]; 2];
    {
        let inner = dsp.inner.lock();
        inner.write(inner.regions()[1] + offset_of!(Region, mix), &[marker]);
    }
    dsp.tick(1.0);
    assert_eq!(last_frame(&dsp)[9], [LEVEL, 50]);
    let returned: MixBuffers = answer(&dsp, offset_of!(Region, mix));
    // The bus that does not go that way is left as it was.
    assert_eq!((returned[0], returned[1]), (marker[0], MixBuffers::zeroed()[1]));
}

#[test]
fn sleep_takes_until_the_next_frame_and_two_more() {
    let mut dsp = playing(1000);
    change(&mut dsp, SLEEP);
    let waiting = |dsp: &mut DspHle| (dsp.recv_ready(0), dsp.recv(0));
    assert_eq!((waiting(&mut dsp), events(&mut dsp)), ((false, 1), vec![]));
    assert_eq!(dsp.pipe_readable(DspPipe::Audio), 0);

    dsp.tick(1.0);
    assert_eq!((waiting(&mut dsp), events(&mut dsp)), ((false, 1), vec![AUDIO]));
    assert_eq!(dsp.pipe_read(DspPipe::Audio, 2), [15, 0]);
    dsp.tick(1.0);
    assert_eq!((waiting(&mut dsp), events(&mut dsp)), ((false, 1), vec![]));
    dsp.tick(1.0);
    assert_eq!((waiting(&mut dsp), events(&mut dsp)), ((true, 1), vec![REGISTER]));
    dsp.tick(1.0);
    assert_eq!(events(&mut dsp), []);

    // Another command does not wait for it.
    change(&mut dsp, WAKE);
    change(&mut dsp, SLEEP);
    events(&mut dsp);
    change(&mut dsp, WAKE);
    assert_eq!((waiting(&mut dsp), events(&mut dsp)), ((true, 0), vec![AUDIO, AUDIO]));
    assert_eq!(dsp.pipe_readable(DspPipe::Audio), 32);
}

#[test]
fn waking_goes_on_where_it_stopped() {
    let mut dsp = playing(1000);
    dsp.tick(1.0);
    change(&mut dsp, SLEEP);
    dsp.tick(1.0);
    dsp.inner.lock().write(0, &vec![0xAAu8; DSP_RAM_SIZE as usize]);
    change(&mut dsp, WAKE);
    assert_eq!(last_frame(&dsp)[9], [LEVEL, 0]);
    dsp.tick(1.0);
    assert_eq!(last_frame(&dsp)[9], [LEVEL, 0]);
    let statuses: [SourceStatus; SOURCES] = answer(&dsp, offset_of!(Region, source_status));
    assert_eq!(statuses[3].buffer_position.get().div_ceil(SAMPLES_PER_FRAME as u32), 2);

    // Without a sleep there is nothing to go on with.
    change(&mut dsp, WAKE);
    dsp.tick(1.0);
    assert_eq!(last_frame(&dsp), [[0; 2]; SAMPLES_PER_FRAME]);
}

#[test]
fn a_late_game_slows_the_next_frame_down_only_for_real_time_sound() {
    let mut dsp = dsp();
    assert_eq!(
        [1.0, 2.0, 0.5, 0.0, f64::NAN].map(|scale| dsp.tick(scale)),
        [1310720, 655360, 2621440, 131072000, 131072000]
    );
    let settings =
        |enable_realtime_audio| Settings { output_type: SinkType::Null, enable_realtime_audio, ..Settings::default() };
    dsp.apply_settings(&settings(false));
    assert_eq!(dsp.tick(2.0), 1310720);
    dsp.apply_settings(&settings(true));
    assert_eq!(dsp.tick(2.0), 655360);
}

#[test]
fn frames_mixed_ahead_fade_and_end() {
    let mut dsp = playing(200 * SAMPLES_PER_FRAME as u32);
    let mut levels = Vec::new();
    while let Some(frame) = ahead(&dsp) {
        levels.push(frame[SAMPLES_PER_FRAME - 1][0]);
    }
    assert_eq!(levels.len(), 100);
    assert_eq!(levels[..70], [LEVEL; 70]);
    let faded = |left: i32| (left * i32::from(LEVEL) / 30) as i16;
    for (n, &level) in levels[70..].iter().enumerate() {
        assert!(level.abs_diff(faded(29 - n as i32)) <= 1, "{n} {level}");
    }
    // It comes back in four frames, but for what is rounded off, and frames may be mixed ahead again.
    let mut gains: Vec<i16> = Vec::new();
    for _ in 0..5 {
        let frame = dsp.inner.lock().tick(false).unwrap();
        gains.push(frame[SAMPLES_PER_FRAME - 1][0]);
    }
    assert!(gains.iter().zip([250, 500, 750, 1000]).all(|(gain, expected)| gain.abs_diff(expected) <= 1), "{gains:?}");
    assert_eq!(gains[4], LEVEL);
    assert!(ahead(&dsp).is_some());
    change(&mut dsp, SHUTDOWN);
    assert!(ahead(&dsp).is_none());
}

#[test]
fn a_frame_that_is_left_out_is_still_answered() {
    let dsp = playing(1000);
    dsp.inner.lock().tick(false);
    let position = |dsp: &DspHle| {
        answer::<[SourceStatus; SOURCES]>(dsp, offset_of!(Region, source_status))[3].buffer_position.get()
    };
    let before = position(&dsp);
    put(&dsp, offset_of!(Region, dsp_config), DspConfig { dirty: Word::new(1), ..DspConfig::zeroed() });
    assert!(dsp.inner.lock().tick(true).is_none());
    assert_eq!(position(&dsp), before);
    let read = dsp.inner.lock().regions()[0];
    assert_eq!(dsp.inner.lock().read::<DspConfig>(read + offset_of!(Region, dsp_config)).dirty.get(), 0);
    dsp.inner.lock().tick(false);
    assert_eq!(position(&dsp), before + SAMPLES_PER_FRAME as u32);
}

#[test]
fn a_state_goes_on_where_it_was_taken() {
    for mode in [StateMode::SaveState, StateMode::RunAhead] {
        let mut dsp = playing(2000);
        dsp.tick(1.0);
        change(&mut dsp, SLEEP);
        dsp.tick(1.0);
        let mut asleep = Vec::new();
        dsp.save(&mut StateWriter::new(&mut asleep, mode));
        change(&mut dsp, WAKE);
        dsp.tick(1.0);
        let mut state = Vec::new();
        dsp.save(&mut StateWriter::new(&mut state, mode));
        dsp.tick(1.0);
        let expected = last_frame(&dsp);
        assert_eq!(expected[9], [LEVEL, 0]);

        change(&mut dsp, SLEEP);
        dsp.load(&mut StateReader::new(&state, mode)).unwrap();
        assert_eq!((dsp.recv_ready(0), dsp.recv(0), events(&mut dsp)), (true, 0, vec![]));
        assert_eq!(dsp.pipe_readable(DspPipe::Audio), 32);
        dsp.tick(1.0);
        assert_eq!(last_frame(&dsp), expected);

        // One that was taken two frames before the register is ready
        dsp.load(&mut StateReader::new(&asleep, mode)).unwrap();
        events(&mut dsp);
        dsp.tick(1.0);
        dsp.tick(1.0);
        assert_eq!(events(&mut dsp), [REGISTER]);
        change(&mut dsp, WAKE);
        dsp.tick(1.0);
        assert_eq!(last_frame(&dsp)[9], [LEVEL, 0]);

        // A bad one leaves it off.
        assert!(dsp.load(&mut StateReader::new(&state[..state.len() / 2], mode)).is_err());
        assert_eq!(dsp.recv(0), 1);
    }
}

#[test]
fn the_decoder_starts_over_after_a_save_state_only() {
    let stream = include_bytes!("../aac/fixtures/mono.aac");
    let mut dsp = dsp();
    assert!(dsp.inner.lock().memory.write_phys(PAddr(SOUND), stream));
    let decode = |dsp: &mut DspHle| {
        let target = SOUND + 0x1000;
        let request: [u32; 8] = [1 | 1 << 16, 0, SOUND, 320, target, target, 0, 0];
        dsp.pipe_write(DspPipe::Binary, bytemuck::cast_slice(&request));
        bytemuck::pod_collect_to_vec::<u8, u32>(&dsp.pipe_read(DspPipe::Binary, 32))[7]
    };
    assert_eq!([decode(&mut dsp), decode(&mut dsp)], [0, 1024]);
    for (mode, samples) in [(StateMode::RunAhead, 1024), (StateMode::SaveState, 0)] {
        let mut state = Vec::new();
        dsp.save(&mut StateWriter::new(&mut state, mode));
        dsp.load(&mut StateReader::new(&state, mode)).unwrap();
        assert_eq!(decode(&mut dsp), samples);
    }
    change(&mut dsp, INITIALIZE);
    assert_eq!(decode(&mut dsp), 0);
}

#[test]
fn the_firmware_is_only_looked_at() {
    let mut dsp = dsp();
    for len in [0, 0x37C, 0x37D] {
        dsp.load_component(&vec![1; len]);
    }
    dsp.unload_component();
    dsp.set_semaphore(0x4000);
    assert_eq!(events(&mut dsp), []);
}
