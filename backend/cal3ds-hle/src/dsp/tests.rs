// SPDX-License-Identifier: GPL-3.0-or-later
//! `dsp::DSP` as a program sees it, with a DSP that takes notes and with the emulated one.

use super::*;
use crate::services::testing::Rig;
use cal3ds_api::dsp::{Record, StereoFrame};
use cal3ds_api::{Settings, StateMode};
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{copy_handles, header, mapped_buffer, static_buffer};
use cal3ds_kernel::process::perm;
use parking_lot::Mutex;
use std::sync::Arc;

/// What the service asked for, what the pipes have, and what interrupts the next call raises.
#[derive(Default)]
struct Notes {
    calls: Vec<String>,
    pipes: [Vec<u8>; 4],
    raise: Vec<DspEvent>,
}
struct Noting(Arc<Mutex<Notes>>);
impl Noting {
    fn note(&self, call: String) {
        self.0.lock().calls.push(call);
    }
}
#[rustfmt::skip]
impl State for Noting {
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> { Ok(()) }
}
#[rustfmt::skip]
impl DspPort for Noting {
    fn load_component(&mut self, program: &[u8]) { self.note(format!("load {program:?}")); }
    fn unload_component(&mut self) { self.note("unload".into()); }
    fn recv_ready(&self, register: u32) -> bool { register == 1 }
    fn recv(&mut self, register: u32) -> u16 { 0xAB00 + register as u16 }
    fn set_semaphore(&mut self, value: u16) { self.note(format!("semaphore {value:x}")); }
    fn pipe_read(&mut self, pipe: DspPipe, len: usize) -> Vec<u8> { self.0.lock().pipes[pipe as usize].drain(..len).collect() }
    fn pipe_readable(&self, pipe: DspPipe) -> usize { self.0.lock().pipes[pipe as usize].len() }
    fn pipe_write(&mut self, pipe: DspPipe, data: &[u8]) { self.note(format!("{pipe:?} {data:?}")); }
    fn tick(&mut self, _: f64) -> i64 { 0 }
    fn take_events(&mut self, out: &mut Vec<DspEvent>) { out.append(&mut self.0.lock().raise); }
    fn output_csnd_frame(&mut self, _: &StereoFrame) {}
    fn set_run_ahead(&mut self, _: bool, _: u32) {}
    fn allow_mix_ahead(&mut self, _: bool) {}
    fn set_recording(&mut self, _: Option<Record>) {}
    fn apply_settings(&mut self, _: &Settings) {}
}

fn rig() -> (Rig, KRef, Arc<Mutex<Notes>>) {
    let (mut rig, notes) = (Rig::new(), Arc::default());
    rig.m.dsp = Box::new(Noting(Arc::clone(&notes)));
    install::<Dsp>(&mut rig.m);
    let session = rig.connect("dsp::DSP").unwrap();
    (rig, session, notes)
}
fn calls(notes: &Mutex<Notes>) -> Vec<String> {
    std::mem::take(&mut notes.lock().calls)
}
fn raise(notes: &Mutex<Notes>, kind: DspInterrupt, pipe: DspPipe) {
    notes.lock().raise.push(DspEvent { kind, pipe });
}
fn event(rig: &mut Rig) -> (KRef, u32) {
    let event = rig.m.kernel.create_event(Reset::OneShot, "of the game");
    let handle = rig.give(&event);
    (event, handle)
}
/// Whether it is signalled, which it no longer is after this.
fn take(rig: &mut Rig, event: &KRef) -> bool {
    std::mem::take(&mut rig.m.kernel.get_mut::<Event>(event.id()).unwrap().signalled)
}
fn register(rig: &mut Rig, session: &KRef, interrupt: u32, channel: u32, handle: u32) -> u32 {
    let reply = rig.call(session, &[header(0x15, 2, 2), interrupt, channel, copy_handles(1), handle]);
    assert_eq!(reply[0], header(0x15, 1, 0));
    reply[1]
}

#[test]
fn registers_and_semaphore() {
    let (mut rig, session, notes) = rig();
    assert_eq!(rig.call(&session, &[header(1, 1, 0), 2])[..3], [header(1, 2, 0), 0, 0xAB02]);
    for (register, ready) in [(0, 0), (1, 1)] {
        assert_eq!(rig.call(&session, &[header(2, 1, 0), register])[..3], [header(2, 2, 0), 0, ready]);
    }
    assert_eq!(rig.call(&session, &[header(7, 1, 0), 0x1_4000])[..2], [header(7, 1, 0), 0]);
    assert_eq!(calls(&notes), ["semaphore 4000"]);
    let reply = rig.call(&session, &[header(0xC, 1, 0), 0x8001]);
    assert_eq!(reply[..3], [header(0xC, 2, 0), 0, 0x1FF5_0002]);
    for id in [0x13, 0x14] {
        let reply = rig.call(&session, &[header(id, 2, 2), 0x1400_0000, 0x100, copy_handles(1), 0xFFFF_8001]);
        assert_eq!(reply[..2], [header(id, 1, 0), 0]);
    }
}

#[test]
fn headphones_follow_the_setting() {
    let (mut rig, session, _) = rig();
    for plugged in [false, true] {
        rig.m.settings = Settings { simulate_headphones_plugged: plugged, ..Settings::default() }.into();
        assert_eq!(rig.call(&session, &[header(0x1F, 0, 0)])[..3], [header(0x1F, 2, 0), 0, plugged.into()]);
    }
    assert_eq!(rig.call(&session, &[header(0x20, 1, 0), 1])[..2], [header(0x20, 1, 0), 0]);
}

#[test]
fn writes_mend_the_garbage_of_games() {
    let (mut rig, session, notes) = rig();
    let memory = rig.memory();
    rig.space().write_block(memory, &[9; 32]);
    let mut write = |channel, size| {
        // Only the size of the buffer counts, not the one beside it.
        let command = [header(0xD, 2, 2), channel, 1000, static_buffer(size, 1), memory.0];
        let reply = rig.call(&session, &command);
        assert_eq!(reply[0], header(0xD, 1, 0));
        (reply[1], calls(&notes).join(""))
    };
    assert_eq!(write(2, 4), (0, "Audio [9, 9, 0, 0]".into()));
    assert_eq!(write(3, 10), (0, "Binary [9, 9, 9, 9, 1, 0, 0, 0, 9, 9]".into()));
    assert_eq!(write(0, 2), (0, "Debug [9, 9]".into()));
    assert_eq!(write(7, 2), (0, String::new()));
    // Too short. The C++ ends the program.
    assert_eq!(write(2, 3), (INVALID_BUFFER_DESCRIPTOR.0, String::new()));
    assert_eq!(write(3, 7), (INVALID_BUFFER_DESCRIPTOR.0, String::new()));
}

#[test]
fn reads_take_all_or_nothing() {
    let (mut rig, session, notes) = rig();
    let memory = rig.memory();
    notes.lock().pipes[2] = vec![1, 2, 3, 4, 5, 6];
    rig.receive_static(0, 0x100, memory);
    let size = |rig: &mut Rig, channel| {
        let reply = rig.call(&session, &[header(0xF, 2, 0), channel, 0]);
        assert_eq!(reply[..2], [header(0xF, 2, 0), 0]);
        reply[2]
    };
    assert_eq!([2, 3, 5].map(|channel| size(&mut rig, channel)), [6, 0, 0]);

    let reply = rig.call(&session, &[header(0xE, 3, 0), 2, 0, 2]);
    assert_eq!(reply[..4], [header(0xE, 1, 2), 0, static_buffer(2, 0), memory.0]);
    let reply = rig.call(&session, &[header(0x10, 3, 0), 2, 0, 3]);
    assert_eq!(reply[..5], [header(0x10, 2, 2), 0, 3, static_buffer(3, 0), memory.0]);
    assert_eq!(rig.space().read::<[u8; 3]>(memory), [3, 4, 5]);
    // One byte is left.
    let reply = rig.call(&session, &[header(0x10, 3, 0), 2, 0, 2]);
    assert_eq!(reply[..5], [header(0x10, 2, 2), 0, 0, static_buffer(0, 0), memory.0]);
    assert_eq!(rig.call(&session, &[header(0xE, 3, 0), 2, 0, 2])[..2], [header(0xE, 1, 0), PIPE_TOO_EMPTY.0]);
    assert_eq!(size(&mut rig, 2), 1);
}

#[test]
fn a_program_is_loaded_and_unloaded() {
    let (mut rig, session, notes) = rig();
    let memory = rig.memory();
    rig.space().write_block(memory, &[7, 8, 9]);
    let descriptor = mapped_buffer(3, perm::READ);
    let mut load = |size| {
        let reply = rig.call(&session, &[header(0x11, 3, 2), size, 0xFF, 0xFF, descriptor, memory.0]);
        reply[..5].to_vec()
    };
    assert_eq!(load(2), [header(0x11, 2, 2), 0, 1, descriptor, memory.0]);
    assert_eq!(load(u32::MAX)[..2], [header(0x11, 1, 0), INVALID_BUFFER_DESCRIPTOR.0]);
    assert_eq!(rig.call(&session, &[header(0x12, 0, 0)])[..2], [header(0x12, 1, 0), 0]);
    assert_eq!(calls(&notes), ["load [7, 8]", "unload"]);
}

#[test]
fn interrupts_have_events_of_their_own() {
    use DspInterrupt::{One, Pipe, Zero};
    let (mut rig, session, notes) = rig();
    let places =
        [(Zero, 0, DspPipe::Debug), (One, 0, DspPipe::Debug), (Pipe, 2, DspPipe::Audio), (Pipe, 3, DspPipe::Binary)];
    let events = places.map(|(kind, channel, _)| {
        let (event, handle) = event(&mut rig);
        assert_eq!(register(&mut rig, &session, kind as u32, channel, handle), 0);
        event
    });
    for (index, (kind, channel, pipe)) in places.into_iter().enumerate() {
        // From the end of a slice.
        raise(&notes, kind, pipe);
        rig.m.pump_ports();
        let signalled: Vec<bool> = events.iter().map(|event| take(&mut rig, event)).collect();
        assert_eq!(signalled, [0, 1, 2, 3].map(|n| n == index));
        // From a call of the service, which is over when the event is signalled.
        raise(&notes, kind, pipe);
        rig.call(&session, &[header(7, 1, 0), 0]);
        assert!(take(&mut rig, &events[index]));

        assert_eq!(register(&mut rig, &session, kind as u32, channel, 0), 0);
        raise(&notes, kind, pipe);
        rig.m.pump_ports();
        assert!(!take(&mut rig, &events[index]));
    }
}

#[test]
fn there_are_six_places_for_events() {
    assert_eq!(TOO_MANY_EVENTS.0, 0xC860_A7FF);
    let (mut rig, session, _) = rig();
    let (_, handle) = event(&mut rig);
    let places = [(0, 7), (1, 0), (2, 0), (2, 1), (2, 2), (2, 7)];
    for (interrupt, channel) in places {
        assert_eq!(register(&mut rig, &session, interrupt, channel, handle), 0);
    }
    assert_eq!(register(&mut rig, &session, 2, 3, handle), TOO_MANY_EVENTS.0);
    // Not even one that is there can be replaced.
    assert_eq!(register(&mut rig, &session, 2, 2, handle), TOO_MANY_EVENTS.0);
    assert_eq!(register(&mut rig, &session, 2, 7, 0), 0);
    assert_eq!(register(&mut rig, &session, 2, 3, handle), 0);
    for (interrupt, channel) in [(3, 0), (2, 8), (0, 8)] {
        assert_eq!(register(&mut rig, &session, interrupt, channel, 0), INVALID_ENUM_VALUE.0);
    }
}

fn semaphore_handle(rig: &mut Rig, session: &KRef) -> u32 {
    let reply = rig.call(session, &[header(0x16, 0, 0)]);
    assert_eq!(reply[..3], [header(0x16, 1, 2), 0, copy_handles(1)]);
    reply[3]
}

#[test]
fn the_semaphore_event_sets_the_semaphore() {
    let (mut rig, session, notes) = rig();
    let handle = semaphore_handle(&mut rig, &session);
    let event = rig.m.kernel.resolve(rig.process, handle).unwrap();
    assert_eq!(rig.call(&session, &[header(0x17, 1, 0), 0x2FFF])[..2], [header(0x17, 1, 0), 0]);
    assert_eq!(calls(&notes), [""; 0]);
    let signal = |rig: &mut Rig| {
        rig.m.signal(event.id());
        rig.m.run_deferred();
        calls(&notes)
    };
    assert_eq!(signal(&mut rig), ["semaphore 2fff"]);

    // A program that closed its handle and asks again gets another one of the same event.
    rig.m.kernel.close_handle(rig.process, handle).unwrap();
    let again = semaphore_handle(&mut rig, &session);
    assert_ne!(again, handle);
    assert_eq!(rig.m.kernel.resolve(rig.process, again).unwrap(), event);
    assert_eq!(signal(&mut rig), ["semaphore 2fff"]);
}

#[test]
fn a_state_has_mask_and_events() {
    use crate::sm::HostStateTransfer;
    let (mut rig, session, notes) = rig();
    let (audio, handle) = event(&mut rig);
    register(&mut rig, &session, 2, 2, handle);
    rig.call(&session, &[header(0x17, 1, 0), 0x1234]);
    let semaphore = semaphore_handle(&mut rig, &session);
    let semaphore = rig.m.kernel.resolve(rig.process, semaphore).unwrap();

    for mode in [StateMode::SaveState, StateMode::RunAhead] {
        let mut transfer = HostStateTransfer::new();
        assert_eq!(transfer.checkpoint(&rig.m, 0), [rig.m.module_id::<Dsp>().unwrap()]);
        let mut state = Vec::new();
        let mut w = StateWriter::new(&mut state, mode);
        rig.m.kernel.save(&mut w);
        rig.m.with::<Dsp, _>(|dsp, _| dsp.save(&mut w)).unwrap();

        register(&mut rig, &session, 2, 2, 0);
        rig.call(&session, &[header(0x17, 1, 0), 0]);
        transfer.before_restore(&rig.m, 0);
        let mut r = StateReader::new(&state, mode);
        rig.m.kernel.load(&mut r).unwrap();
        rig.m.with::<Dsp, _>(|dsp, _| dsp.load(&mut r)).unwrap().unwrap();
        match mode {
            StateMode::SaveState => rig.m.with::<Dsp, _>(|dsp, m| dsp.loaded(m)).unwrap(),
            StateMode::RunAhead => transfer.after_restore(&mut rig.m),
        }

        calls(&notes);
        rig.m.signal(semaphore.id());
        rig.m.run_deferred();
        assert_eq!(calls(&notes), ["semaphore 1234"], "{mode:?}");
        raise(&notes, DspInterrupt::Pipe, DspPipe::Audio);
        rig.m.pump_ports();
        assert!(take(&mut rig, &audio), "{mode:?}");
    }
}

/// How a game starts the sound: it initializes the DSP, waits for the event and reads where the structures are.
#[test]
fn a_game_starts_the_emulated_dsp() {
    let mut rig = Rig::new();
    rig.m.dsp = cal3ds_audio::open(rig.m.mem.clone(), &rig.m.settings, rig.m.pacing.clone());
    install::<Dsp>(&mut rig.m);
    let session = rig.connect("dsp::DSP").unwrap();
    let (audio, handle) = event(&mut rig);
    register(&mut rig, &session, 2, 2, handle);
    let (memory, input) = (rig.memory(), rig.memory().offset(0x100));
    // The garbage in the last two bytes does not reach the DSP.
    rig.space().write_block(input, &[0, 0, 0xCD, 0xCD]);
    rig.receive_static(0, 0x100, memory);
    assert_eq!(rig.call(&session, &[header(0xD, 2, 2), 2, 4, static_buffer(4, 1), input.0])[1], 0);
    assert!(take(&mut rig, &audio));

    assert_eq!(rig.call(&session, &[header(0x10, 3, 0), 2, 0, 2])[2], 2);
    let count = rig.space().read::<u16>(memory);
    assert_eq!(count, 15);
    assert_eq!(rig.call(&session, &[header(0x10, 3, 0), 2, 0, 2 * u32::from(count)])[2], 30);
    // The frame counter, by its address in the DSP and by ours.
    let address = u32::from(rig.space().read::<u16>(memory));
    let reply = rig.call(&session, &[header(0xC, 1, 0), address]);
    assert_eq!(reply[2], DSP_DATA_VADDR + 2 * address);
    assert_eq!(rig.call(&session, &[header(0xF, 2, 0), 2, 0])[2], 0);
}
