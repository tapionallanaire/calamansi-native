// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-csnd`: a program that sends command lists. The C++ has no tests for this service.

use super::*;
use crate::services::testing::Rig;
use crate::sm::HostStateTransfer;
use cal3ds_api::dsp::{DspEvent, DspPipe, DspPort, Record};
use cal3ds_api::regions::FCRAM_PADDR;
use cal3ds_api::{Settings, StateMode};
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{COMMAND_WORDS, copy_handles, header};
use cal3ds_kernel::timing::{cycles_to_ns, ns_to_cycles};
use parking_lot::Mutex;
use std::sync::Arc;

type Frames = Arc<Mutex<Vec<StereoFrame>>>;
/// Keeps what it gets from CSND.
struct Recorder(Frames);
#[rustfmt::skip]
impl State for Recorder {
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> { Ok(()) }
}
#[rustfmt::skip]
impl DspPort for Recorder {
    fn load_component(&mut self, _: &[u8]) {}
    fn unload_component(&mut self) {}
    fn recv_ready(&self, _: u32) -> bool { false }
    fn recv(&mut self, _: u32) -> u16 { 0 }
    fn set_semaphore(&mut self, _: u16) {}
    fn pipe_read(&mut self, _: DspPipe, _: usize) -> Vec<u8> { Vec::new() }
    fn pipe_readable(&self, _: DspPipe) -> usize { 0 }
    fn pipe_write(&mut self, _: DspPipe, _: &[u8]) {}
    fn tick(&mut self, _: f64) -> i64 { 0 }
    fn take_events(&mut self, _: &mut Vec<DspEvent>) {}
    fn output_csnd_frame(&mut self, frame: &StereoFrame) { self.0.lock().push(*frame) }
    fn set_run_ahead(&mut self, _: bool, _: u32) {}
    fn allow_mix_ahead(&mut self, _: bool) {}
    fn set_recording(&mut self, _: Option<Record>) {}
    fn apply_settings(&mut self, _: &Settings) {}
}

const MASTER: u32 = 0x800;
const CHANNELS: u32 = 0x900;
const CAPTURES: u32 = 0xB00;
const SOUND: PAddr = PAddr(FCRAM_PADDR + 0x200_0000);
const FRAME_NS: i64 = 4_900_000;
/// Cycles of an output sample.
const SAMPLE: i64 = 8192;
/// A step of the channel per output sample.
const PERIOD: u32 = 2048;
const FULL: u32 = 0x4000_8000;

const PCM16: u32 = 1 << 12;
const LOOP: u32 = 1 << 10;
const ONE_SHOT: u32 = 2 << 10;
const PLAY: u32 = 1 << 14;

struct Bench {
    rig: Rig,
    session: KRef,
    frames: Frames,
}
impl Bench {
    /// Without a client.
    fn idle() -> (Rig, Frames) {
        let mut rig = Rig::new();
        let frames = Frames::default();
        rig.m.dsp = Box::new(Recorder(frames.clone()));
        install::<CsndSnd>(&mut rig.m);
        (rig, frames)
    }
    /// With all channels.
    fn new() -> Self {
        let (rig, frames) = Self::idle();
        Self::connect(rig, frames)
    }
    fn connect(mut rig: Rig, frames: Frames) -> Self {
        let session = rig.connect("csnd:SND").unwrap();
        let mut bench = Self { rig, session, frames };
        let reply = bench.initialize();
        assert_eq!(reply[..3], [header(1, 1, 3), 0, copy_handles(2)]);
        assert_eq!(bench.call(5, &[])[..3], [header(5, 2, 0), 0, CLIENT_CHANNELS]);
        bench
    }
    fn initialize(&mut self) -> [u32; COMMAND_WORDS] {
        self.call(1, &[0x1001, MASTER, CHANNELS, CAPTURES, 0xC00])
    }
    fn call(&mut self, id: u16, args: &[u32]) -> [u32; COMMAND_WORDS] {
        let command = [&[header(id, args.len() as u32, 0)], args].concat();
        self.rig.call(&self.session, &command)
    }
    fn csnd<R>(&mut self, f: impl FnOnce(&mut CsndSnd) -> R) -> R {
        self.rig.m.with::<CsndSnd, _>(|csnd, _| f(csnd)).unwrap()
    }
    fn memory(&mut self) -> ObjId {
        let session = self.server();
        self.csnd(|csnd| csnd.clients[&session].shared.as_ref().unwrap().memory.id())
    }
    fn server(&self) -> ObjId {
        self.rig.m.kernel.get::<cal3ds_kernel::ipc::ClientSession>(self.session.id()).unwrap().server.unwrap()
    }
    fn write(&mut self, offset: u32, words: &[u32]) {
        let memory = self.memory();
        self.rig.m.kernel.write_shared(memory, offset, bytemuck::cast_slice(words));
    }
    fn read<const N: usize>(&mut self, offset: u32) -> [u32; N] {
        let (memory, mut out) = (self.memory(), [0; N]);
        self.rig.m.kernel.read_shared(memory, offset, bytemuck::cast_slice_mut(&mut out));
        out
    }
    /// Writes a list and has it carried out.
    fn run(&mut self, commands: &[(u16, &[u32])]) {
        for (index, (id, params)) in commands.iter().enumerate() {
            let at = index as u32 * COMMAND_SIZE;
            let next = if index + 1 == commands.len() { LIST_END } else { at + COMMAND_SIZE };
            let mut words = [0; 8];
            words[0] = next | u32::from(*id) << 16;
            words[2..2 + params.len()].copy_from_slice(params);
            self.write(at, &words);
        }
        assert_eq!(self.call(3, &[0])[..2], [header(3, 1, 0), 0]);
        assert_eq!(self.read::<2>(0)[1], 1, "the list is not finished");
    }
    fn sound(&self, samples: &[i16]) -> u32 {
        assert!(self.rig.m.mem.write_phys(SOUND, bytemuck::cast_slice(samples)));
        samples.len() as u32 * 2
    }
    /// Channel 8 plays a loop of a constant, loud on the left and half as loud on the right.
    fn drone(&mut self) {
        let size = self.sound(&[0x4000; 16]);
        self.run(&[(0xE, &[8 | PCM16 | LOOP | PLAY | PERIOD << 16, FULL, 0, SOUND.0, SOUND.0, size])]);
    }
    fn wait(&mut self, ns: i64) {
        self.rig.reply_after(ns);
    }
    fn ticks(&self) -> i64 {
        self.rig.m.timing.ticks_of(0)
    }
    fn samples(&self) -> Vec<[i16; 2]> {
        self.frames.lock().concat()
    }
}

#[test]
fn a_sound_starts_where_the_command_comes_and_its_state_is_seen() {
    let mut b = Bench::new();
    // `Initialize` starts the first frame, and nothing else has a start of its own.
    let start = b.csnd(|csnd| csnd.frame_start);
    let size = b.sound(&[1000, -2000, 3000, -4000]);
    b.wait(1_000_000);
    let first = ((b.ticks() - start) / SAMPLE) as usize;
    assert!(first > 30);
    b.write(CHANNELS, &[!0; 6]);
    b.run(&[
        (0xE, &[9 | PCM16 | ONE_SHOT | PLAY | PERIOD << 16, FULL, 0, SOUND.0, SOUND.0, size]),
        (0x200, &[]),
        (0x300, &[]),
    ]);
    assert_eq!(b.read::<2>(MASTER), [CLIENT_CHANNELS, 0]);
    // Channel 8, then 9, which runs. Padding stays.
    let padded = |active: u32| [0xFFFF_FF00 | active, 0xFF00_0000, 0];
    assert_eq!(b.read::<3>(CHANNELS), padded(0));
    assert_eq!(b.read::<3>(CHANNELS + 0xC), padded(1));

    b.wait(FRAME_NS);
    let samples = b.samples();
    assert_eq!(samples[..first], vec![[0; 2]; first]);
    assert_eq!(samples[first..first + 5], [[1000, 500], [-2000, -1000], [3000, 1500], [-4000, -2000], [0, 0]]);
    b.run(&[(0x300, &[])]);
    assert_eq!(b.read::<3>(CHANNELS + 0xC), padded(0));
}

/// Against the times and volumes that follow from the rule: 819 less at each step, until the tick after it is below 0.
#[test]
fn a_paused_channel_fades_out() {
    let mut b = Bench::new();
    let start = b.csnd(|csnd| csnd.frame_start);
    b.drone();
    b.wait(2 * FRAME_NS);
    let pause = b.ticks();
    b.run(&[(1, &[8, 0])]);
    b.wait(17_100_000);
    assert!(b.csnd(|csnd| csnd.is_running(8)));
    b.wait(300_000);
    assert!(b.csnd(|csnd| !csnd.is_running(8) && csnd.started == 0 && csnd.fading == 0 && !csnd.fade_scheduled));
    // It is only paused, so frames are made.
    assert!(b.csnd(|csnd| csnd.hw.is_busy()));
    b.wait(2 * FRAME_NS);

    let (short, long) = (us_to_cycles(200), us_to_cycles(1066));
    let step_times: Vec<i64> = (0..44).map(|k| pause + k / 4 * (3 * short + long) + k % 4 * short - start).collect();
    let samples = b.samples();
    let from = ((pause - start) / SAMPLE) as usize - 100;
    for (index, sample) in samples.iter().enumerate().skip(from) {
        // Steps before this sample was made.
        let steps = step_times.iter().filter(|time| **time / SAMPLE <= index as i64).count() as i32;
        let volume = (0x8000 - 819 * steps).max(0);
        let right = 0x4000 - 409 * steps;
        assert_eq!(*sample, [volume / 2, right.max(0) / 2].map(|v| v as i16), "sample {index}, {steps} steps");
    }
}

#[test]
fn a_volume_moves_to_its_target_and_play_takes_it_at_once() {
    let mut b = Bench::new();
    b.drone();
    b.run(&[(9, &[8, 0x4027_7000])]);
    let volume = b.csnd(|csnd| csnd.volumes[8]);
    assert_eq!(volume.step, [(0x7000 - 0x8000) / 40, 0]);
    // The right one is too close for a step.
    assert_eq!(volume.current[1], 0x4027);
    b.wait(20_000_000);
    assert_eq!(b.csnd(|csnd| csnd.volumes[8].current), [0x7000, 0x4027]);
    assert!(b.csnd(|csnd| csnd.started == 1 << 8 && csnd.fading == 0 && csnd.is_running(8)));

    // Stopped: silent, off, and without what the C++ clears.
    b.run(&[(5, &[8, 1]), (0, &[8, 0])]);
    b.wait(20_000_000);
    assert_eq!(b.csnd(|csnd| (csnd.hw.cnt(8), csnd.started)), ((PCM16 | LOOP) as u16, 0));
    b.run(&[(1, &[8, 1])]);
    assert_eq!(b.csnd(|csnd| csnd.volumes[8].current), [0x7000, 0x4027]);
}

#[test]
fn registers() {
    let mut b = Bench::new();
    let cnt = |b: &mut Bench| b.csnd(|csnd| csnd.hw.cnt(10));
    b.run(&[(2, &[10, 2]), (4, &[10, 1]), (6, &[10, 5]), (5, &[10, 5])]);
    assert_eq!(cnt(&mut b), 2 << 12 | 1 << 10 | cnt::LINEAR | cnt::HOLD);
    // Not masked: 6 << 10 reaches into the format.
    b.run(&[(2, &[10, 0]), (4, &[10, 0x106]), (5, &[10, 0]), (6, &[10, 0])]);
    assert_eq!(cnt(&mut b), 6 << 10);
    // While the channel is busy only `hold` changes.
    b.run(&[(0, &[10, 1]), (2, &[10, 3]), (4, &[10, 3]), (6, &[10, 1]), (5, &[10, 1])]);
    assert_eq!(cnt(&mut b), 6 << 10 | cnt::ENABLE | cnt::HOLD);
    // Not running, so it stops at once.
    b.run(&[(0, &[10, 0])]);
    assert_eq!(cnt(&mut b), 6 << 10);

    b.run(&[(0xB, &[10, 0xFFFF_1234, 0x7105]), (0xC, &[10, 0x5678, 3])]);
    let states = |b: &mut Bench| b.csnd(|csnd| [false, true].map(|at_loop| csnd.hw.adpcm(10, at_loop)));
    assert_eq!(states(&mut b), [0x5_1234, 0x8003_5678]);
    b.run(&[(0xD, &[10, 0])]);
    assert_eq!(states(&mut b)[1], 0x3_5678);
    b.run(&[(0xD, &[10, 9])]);
    assert_eq!(states(&mut b)[1], 0x8003_5678);
    // Of the whole channel: ADPCM keeps the states, other formats clear them.
    b.run(&[(0xE, &[10 | 2 << 12 | 1 << 6])]);
    assert_eq!((states(&mut b)[1], cnt(&mut b)), (0x8003_5678, 2 << 12 | cnt::LINEAR));
    b.run(&[(0xE, &[10 | PCM16])]);
    assert_eq!(states(&mut b), [0, 0]);

    let capture = |b: &mut Bench| b.csnd(|csnd| csnd.hw.capture_cnt(1));
    b.run(&[(0x106, &[1, 0xFFFF])]);
    assert_eq!(capture(&mut b), 0x8007);
    b.run(&[(0x100, &[1, 0]), (0x101, &[1, 0]), (0x102, &[1, 0]), (0x103, &[1, 0]), (0x102, &[1, 0x81])]);
    assert_eq!(capture(&mut b), 0x102);
    // There is no third unit.
    b.run(&[(0x106, &[2, 0xFFFF])]);
}

#[test]
fn channels_of_direct_sound_and_released_ones_are_out_of_reach() {
    let mut b = Bench::new();
    b.run(&[(0, &[7, 1])]);
    assert_eq!(b.call(6, &[])[..2], [header(6, 1, 0), 0]);
    b.run(&[(0, &[8, 1])]);
    assert!(b.csnd(|csnd| !csnd.hw.is_busy()));
}

#[test]
fn bad_lists_end() {
    let mut b = Bench::new();
    // The memory has two pages. A list that goes in circles, one that leaves it, and none at all.
    b.write(0, &[8 << 16]);
    b.write(0x1FE8, &[1]);
    assert_eq!(b.call(3, &[0])[1], 0);
    b.write(0x40, &[0x1FF0, 0]);
    assert_eq!(b.call(3, &[0x40])[1], 0);
    assert_eq!(b.read::<2>(0x40)[1], 1);
    for first in [0x1FE1, LIST_END, u32::MAX] {
        assert_eq!(b.call(3, &[first])[1], 0);
    }
    assert_eq!(b.read::<1>(0x1FE8), [1]);
    // States that do not fit are left out as a whole.
    let session = b.server();
    b.csnd(|csnd| csnd.clients.get_mut(&session).unwrap().offsets = [0x1FFC, 0x1FFA, u32::MAX, 0]);
    b.write(0x1FF8, &[!0, !0]);
    b.run(&[(0x200, &[]), (0x300, &[])]);
    // Of channel 8 the first byte and the predictor fit, of the others and of the master state nothing.
    assert_eq!(b.read::<2>(0x1FF8), [0xFF00_FFFF, 0x0000_FFFF]);
}

#[test]
fn capture_units() {
    let mut b = Bench::new();
    b.write(CAPTURES, &[!0; 4]);
    assert_eq!(b.call(7, &[])[..3], [header(7, 2, 0), 0, 0]);
    let first = b.session.clone();
    b.session = b.rig.connect("csnd:SND").unwrap();
    assert_eq!(b.call(7, &[])[..3], [header(7, 2, 0), 0, 1]);
    assert_eq!(b.call(7, &[])[..3], [header(7, 2, 0), INVALID_STATE.0, u32::MAX]);
    for unit in [0, 2, 40] {
        assert_eq!(b.call(8, &[unit])[1], INVALID_STATE.0);
    }
    // One that closes gives its unit back.
    b.session = first;
    b.rig.m.collect();
    assert_eq!(b.call(7, &[])[..3], [header(7, 2, 0), 0, 1]);
    assert_eq!(b.call(8, &[0])[..2], [header(8, 1, 0), 0]);
    assert_eq!(b.call(7, &[])[2], 0);
    assert_eq!(b.read::<4>(CAPTURES), [0xFFFF_FF00, 0, 0xFFFF_FF00, 0]);
}

#[test]
fn sessions_and_errors() {
    assert_eq!((INVALID_STATE.0, ALREADY_INITIALIZED.0, INVALID_ADDRESS.0), (0xC8A0_B7FF, 0xE0A0_183B, 0xE0E0_03F6));
    let mut b = Bench::new();
    assert_eq!(b.initialize()[..2], [header(1, 1, 0), ALREADY_INITIALIZED.0]);
    assert_eq!(b.call(2, &[])[1], 0);
    assert_eq!(b.call(3, &[0])[..2], [header(3, 1, 0), INVALID_STATE.0]);
    assert_eq!(b.initialize()[1], 0);
    assert_eq!(b.call(4, &[])[1], 0);

    let mut cache = |address: u32, size: u32| {
        let command = [header(9, 2, 2), address, size, copy_handles(1), 0];
        b.rig.call(&b.session, &command)[1]
    };
    assert_eq!(cache(0x1400_0000, 0x800_0000), 0);
    assert_eq!(cache(0x3000_0000, 0x1000_0000), 0);
    for (address, size) in [(0x1C00_0001, 0), (0x1400_0000, 0x800_0001), (0x1BFF_0000, 0x1500_0000), (0x3000_0000, !0)]
    {
        assert_eq!(cache(address, size), INVALID_ADDRESS.0, "{address:#X} {size:#X}");
    }
}

#[test]
fn frames_end_with_the_last_client_and_sound() {
    let mut b = Bench::new();
    b.drone();
    assert_eq!(b.call(2, &[])[1], 0);
    b.wait(3 * FRAME_NS);
    assert!(b.csnd(|csnd| csnd.is_ticking), "the channel plays on");
    assert_eq!(b.call(0xC, &[])[..2], [header(0xC, 1, 0), 0]);
    assert!(b.csnd(|csnd| !csnd.hw.is_busy() && csnd.started == 0 && csnd.volumes[8].current == [0; 2]));
    b.wait(FRAME_NS);
    assert!(b.csnd(|csnd| !csnd.is_ticking));
    let made = b.frames.lock().len();
    b.wait(3 * FRAME_NS);
    assert_eq!(b.frames.lock().len(), made);
    b.initialize();
    b.wait(3 * FRAME_NS);
    assert_eq!(b.frames.lock().len(), made + 3);
}

#[test]
fn frames_keep_step_with_real_time_if_sound_does() {
    let mut b = Bench::new();
    b.rig.m.pacing.stable_frame_time_scale.set(2.0);
    b.wait(FRAME_NS);
    let frame = cycles_to_ns(AUDIO_FRAME_CYCLES) as i64;
    let made = |b: &mut Bench| {
        let before = b.frames.lock().len();
        b.wait(10 * frame);
        b.frames.lock().len() - before
    };
    assert_eq!(made(&mut b), 20);
    b.rig.m.settings = Arc::new(Settings { enable_realtime_audio: false, ..Settings::default() });
    b.wait(frame);
    assert_eq!(made(&mut b), 10);
}

#[test]
fn a_state_goes_on_in_the_middle_of_a_fade() {
    for mode in [StateMode::SaveState, StateMode::RunAhead] {
        let mut b = Bench::new();
        b.drone();
        b.call(7, &[]);
        b.wait(FRAME_NS);
        b.run(&[(1, &[8, 0])]);
        b.wait(5_000_000);
        let mut state = Vec::new();
        let mut w = StateWriter::new(&mut state, mode);
        b.rig.m.timing.save(&mut w);
        b.csnd(|csnd| csnd.save(&mut w));
        let session = b.server();
        let shared = b.csnd(|csnd| csnd.clients[&session].shared.clone().unwrap());
        let go_on = |b: &mut Bench| {
            b.frames.lock().clear();
            let end = b.ticks() + ns_to_cycles(20_000_000);
            while b.ticks() < end {
                b.rig.m.timing.begin_slice(0, end - b.ticks());
                b.rig.m.timing.add_instructions(b.rig.m.timing.downcount() as u64);
                b.rig.m.run_events(0);
            }
            b.samples()
        };
        let expected = go_on(&mut b);
        assert!(expected[0] != [0; 2] && expected.last() == Some(&[0; 2]), "the fade is not in it");

        b.csnd(|csnd| csnd.clients.clear());
        let mut objects = vec![None; 0x100];
        for object in [&shared.mutex, &shared.memory] {
            objects[object.id().index as usize] = Some(object.clone());
        }
        let mut r = StateReader::new(&state, mode);
        r.set_objects(objects);
        b.rig.m.timing.load(&mut r).unwrap();
        b.csnd(|csnd| csnd.load(&mut r)).unwrap();
        assert_eq!(r.remaining(), 0);
        assert_eq!(go_on(&mut b), expected);
        assert_eq!(b.csnd(|csnd| csnd.clients[&session].capture_mask), 1);
    }
}

#[test]
fn sound_starts_again_after_a_rollback_to_before_the_first_client() {
    let (mut rig, frames) = Bench::idle();
    let mut transfer = HostStateTransfer::new();
    let mut state = Vec::new();
    let mut w = StateWriter::new(&mut state, StateMode::RunAhead);
    rig.m.timing.save(&mut w);
    for id in transfer.checkpoint(&rig.m, 0).to_vec() {
        rig.m.with_dyn(id, |module, _| module.save(&mut w));
    }

    // The speculative frame
    let Bench { mut rig, frames, .. } = Bench::connect(rig, frames);
    let mut r = StateReader::new(&state, StateMode::RunAhead);
    rig.m.timing.load(&mut r).unwrap();
    for id in transfer.modules(0).to_vec() {
        rig.m.with_dyn(id, |module, _| module.load(&mut r)).unwrap().unwrap();
    }
    assert_eq!(r.remaining(), 0);

    let mut b = Bench::connect(rig, frames);
    b.wait(3 * FRAME_NS);
    assert_eq!(b.frames.lock().len(), 3);
}
