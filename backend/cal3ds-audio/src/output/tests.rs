// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-output`: the output from the DSP's frame to the buffer of the device, without a device.

use super::*;

const FRAME: usize = SAMPLES_PER_FRAME;

fn output(change: impl FnOnce(&mut Settings)) -> Output {
    let mut settings = Settings { output_type: SinkType::Null, ..Settings::default() };
    change(&mut settings);
    Output::new(&settings, Arc::new(Pacing::default()))
}

/// What waits for the device.
fn queued(output: &Output) -> Vec<[i16; 2]> {
    let mut frames = vec![[0; 2]; output.shared.fifo.len()];
    output.shared.fifo.pop(&mut frames);
    frames
}

fn fill(output: &Output, frames: usize) -> Vec<[i16; 2]> {
    let mut out = vec![[99; 2]; frames];
    output.player.lock().fill(&mut out);
    out
}

struct Ahead;
impl MixAhead for Ahead {
    fn mix_ahead(&self, out: &mut StereoFrame) -> bool {
        out.fill([700; 2]);
        true
    }
}

#[test]
fn csnd_is_mixed_into_the_dsp() {
    let mut output = output(|_| {});
    output.csnd_frame(&[[30000, -30000]; FRAME]);
    output.sample([1, 2]);
    output.frame(&[[5000, -5000]; FRAME]);
    let frames = queued(&output);
    assert_eq!(frames.len(), FRAME + 1);
    assert_eq!(frames[0], [30001, -29998]);
    assert_eq!(frames[1..FRAME], [[i16::MAX, i16::MIN]; FRAME - 1]);
    // One sample of the DSP more than of CSND
    assert_eq!(frames[FRAME], [5000, -5000]);
}

#[test]
fn csnd_plays_alone_when_the_dsp_is_silent() {
    let mut output = output(|_| {});
    output.csnd_frame(&[[1; 2]; FRAME]);
    assert!(queued(&output).is_empty());
    output.csnd_frame(&[[2; 2]; FRAME]);
    let frames = queued(&output);
    assert_eq!((frames.len(), frames[FRAME - 1], frames[FRAME]), (2 * FRAME, [1; 2], [2; 2]));
    output.csnd_frame(&[[3; 2]; FRAME]);
    assert_eq!(queued(&output), [[3; 2]; FRAME]);
    // The DSP is back
    output.frame(&[[10; 2]; FRAME]);
    output.csnd_frame(&[[4; 2]; FRAME]);
    assert_eq!(queued(&output), [[10; 2]; FRAME]);
    output.frame(&[[10; 2]; FRAME]);
    assert_eq!(queued(&output), [[14; 2]; FRAME]);
}

#[test]
fn csnd_that_runs_faster_than_the_dsp_loses_its_oldest() {
    let mut output = output(|_| {});
    for i in 0..6 {
        output.sample([0; 2]);
        output.csnd_frame(&[[i; 2]; FRAME]);
    }
    queued(&output);
    let pending = output.shared.production.lock().csnd_pending.len();
    assert_eq!(pending, MOST_CSND_PENDING);
    output.frame(&[[0; 2]; FRAME]);
    assert_eq!(queued(&output), [[2; 2]; FRAME]);
}

#[test]
fn replays_are_silent_and_fade_back_in() {
    let mut output = output(|_| {});
    output.set_run_ahead(false, 1);
    output.frame(&[[3200, -3200]; FRAME]);
    output.csnd_frame(&[[9; 2]; FRAME]);
    queued(&output);

    output.set_run_ahead(true, 1);
    output.frame(&[[-20000; 2]; FRAME]);
    output.csnd_frame(&[[9; 2]; FRAME]);
    assert!(queued(&output).is_empty());

    output.set_run_ahead(false, 1);
    output.frame(&[[0; 2]; FRAME]);
    let frames = queued(&output);
    let expected: Vec<_> = (1..=32).map(|i| [100 * (32 - i), -100 * (32 - i)]).collect();
    assert_eq!(frames[..32], expected);
    assert!(frames[32..].iter().all(|&frame| frame == [0; 2]));
    assert_eq!(frames.len(), FRAME);

    // Run-Ahead was switched off: no fade
    output.set_run_ahead(true, 1);
    output.set_run_ahead(false, 0);
    output.frame(&[[8000; 2]; FRAME]);
    assert_eq!(queued(&output), [[8000; 2]; FRAME]);
}

#[test]
fn volume_is_cubic_and_mute_wins() {
    let play = |output: &mut Output| {
        for _ in 0..8 {
            output.frame(&[[8000, -8000]; FRAME]);
        }
        fill(output, 400)[399]
    };
    // The filter may lose one, for it cuts off what is behind the point
    let near = |[left, right]: [i16; 2], value: i16| (value - left).abs() <= 1 && right == -left;
    assert!(near(play(&mut output(|_| {})), 8000));
    assert!(near(play(&mut output(|s| s.volume = 0.5)), 1000));
    assert!(near(play(&mut output(|s| s.volume = 7.0)), 8000));
    let mut muted = output(|s| s.audio_muted = true);
    assert_eq!(play(&mut muted), [0, 0]);
    // It applies while playing
    muted.apply_settings(&Settings { output_type: SinkType::Null, ..Settings::default() });
    assert!(near(play(&mut muted), 8000));
}

/// The emulation stands still, and the sound goes on until the source refuses or mixing ahead is not allowed.
#[test]
fn frames_are_mixed_ahead_when_the_emulation_is_late() {
    let mut output = output(|_| {});
    output.set_mix_ahead(Some(Arc::new(Ahead)));
    for _ in 0..4 {
        output.frame(&[[700; 2]; FRAME]);
    }
    assert!(output.shared.ahead_allowed.load(Relaxed));
    fill(&output, 160);
    for _ in 0..100 {
        assert!(fill(&output, 160).iter().all(|frame| *frame == [700; 2] || *frame == [699; 2]));
    }
    // One request plays what the pacer holds
    output.allow_mix_ahead(false);
    (0..4).for_each(|_| drop(fill(&output, 160)));
    assert_eq!(fill(&output, 160), [[0; 2]; 160]);
}

/// The audio thread already waits for the lock when the emulation thread begins a replay: it must not mix after that.
#[test]
fn no_frame_is_mixed_ahead_once_a_replay_began() {
    let mut output = output(|_| {});
    output.set_mix_ahead(Some(Arc::new(Ahead)));
    for _ in 0..2000 {
        output.set_run_ahead(false, 0);
        output.frame(&[[700; 2]; FRAME]);
        let started = AtomicBool::new(false);
        let shared = output.shared.clone();
        std::thread::scope(|scope| {
            let held = shared.production.lock();
            let audio = scope.spawn(|| {
                started.store(true, Relaxed);
                shared.queue_frame_ahead()
            });
            while !started.load(Relaxed) {
                std::hint::spin_loop();
            }
            // What `set_run_ahead` does with the lock
            shared.run_ahead_depth.store(1, Relaxed);
            shared.muted.store(true, Relaxed);
            drop(held);
            assert!(!audio.join().unwrap());
        });
        queued(&output);
    }
}

#[test]
fn nothing_is_mixed_ahead_for_a_recording_or_at_another_speed() {
    let steady = |output: &mut Output| {
        output.set_mix_ahead(Some(Arc::new(Ahead)));
        (0..4).for_each(|_| output.frame(&[[700; 2]; FRAME]));
        (0..10).for_each(|_| drop(fill(output, 160)));
        fill(output, 160) != [[0; 2]; 160]
    };
    assert!(steady(&mut output(|_| {})));
    assert!(!steady(&mut output(|s| s.frame_limit = 200.0)));

    let heard = Arc::new(Mutex::new(Vec::new()));
    let record = heard.clone();
    let mut recorded = output(|_| {});
    recorded.set_recording(Some(Box::new(move |samples| record.lock().extend_from_slice(samples))));
    assert!(!steady(&mut recorded));
    assert_eq!(heard.lock().len(), 4 * FRAME);
    recorded.set_recording(None);
    assert!(steady(&mut recorded));
}

/// A tenth more sound than time passes: frames are left out instead of the queue growing.
#[test]
fn too_much_sound_is_left_out() {
    let mut output = output(|_| {});
    let (mut left_out, mut made) = (0, 0);
    for i in 0..2000 {
        for _ in 0..1 + (i % 10 == 0) as u32 {
            output.produce(|leave_out| {
                left_out += leave_out as u32;
                made += 1;
                (!leave_out).then_some([[500; 2]; FRAME])
            });
        }
        fill(&output, 160);
        assert!(output.shared.fifo.len() < 3000);
    }
    assert_eq!(made, 2200);
    assert!((180..=200).contains(&left_out), "{left_out}");

    output.shared.spare_frames.store(3, Relaxed);
    assert!(output.take_spare_frame());
    assert_eq!((output.take_spare_frames(), output.take_spare_frame()), (2, false));
    output.shared.spare_frames.store(3, Relaxed);
    output.set_run_ahead(false, 2);
    assert!(!output.take_spare_frame());
}

/// Sound is stretched while the setting is on. Switched off, what is left is played, and then the sound of the queue.
#[test]
fn stretching_can_be_switched() {
    let mut output = output(|s| s.enable_audio_stretching = true);
    for _ in 0..300 {
        output.frame(&[[600; 2]; FRAME]);
        fill(&output, 160);
    }
    assert_eq!(fill(&output, 160), [[600; 2]; 160]);
    // Nothing comes: what waits is stretched, and then the last frame is held
    for _ in 0..3000 {
        assert_eq!(fill(&output, 160), [[600; 2]; 160]);
    }
    (0..6).for_each(|_| output.frame(&[[600; 2]; FRAME]));
    output.apply_settings(&Settings { output_type: SinkType::Null, ..Settings::default() });
    fill(&output, 160);
    assert!(!output.player.lock().stretching);
    assert!((599..=600).contains(&fill(&output, 160)[159][0]));
}

/// Two threads mix from one state. Each frame carries its number, and the numbers arrive in order.
#[test]
fn frames_of_both_threads_stay_in_order() {
    struct Numbers(Mutex<i16>);
    impl Numbers {
        fn next(number: &mut i16) -> StereoFrame {
            *number = number.wrapping_add(1);
            [[*number; 2]; FRAME]
        }
    }
    impl MixAhead for Numbers {
        fn mix_ahead(&self, out: &mut StereoFrame) -> bool {
            let Some(mut number) = lock_briefly(&self.0) else { return false };
            *out = Self::next(&mut number);
            true
        }
    }
    let mut output = output(|_| {});
    let numbers = Arc::new(Numbers(Mutex::new(0)));
    output.set_mix_ahead(Some(numbers.clone()));
    output.produce(|_| Some(Numbers::next(&mut numbers.0.lock())));
    let shared = output.shared.clone();
    let done = Arc::new(AtomicBool::new(false));
    let stop = done.clone();
    let audio = std::thread::spawn(move || {
        let (mut last, mut ahead) = (0i16, 0);
        let mut frames = [[0; 2]; FRAME];
        while !stop.load(Relaxed) || !shared.fifo.is_empty() {
            if shared.fifo.is_empty() {
                ahead += shared.queue_frame_ahead() as u32;
            }
            // Frames are queued whole
            if shared.fifo.pop(&mut frames) == 0 {
                continue;
            }
            assert_eq!(frames, [[last.wrapping_add(1); 2]; FRAME]);
            last = frames[0][0];
        }
        ahead
    });
    for _ in 0..20_000 {
        while output.shared.fifo.len() > 0x1000 && !audio.is_finished() {
            std::thread::yield_now();
        }
        output.produce(|_| Some(Numbers::next(&mut numbers.0.lock())));
    }
    done.store(true, Relaxed);
    assert!(audio.join().unwrap() > 0);
}

/// Only `NaN` could make the pacer panic, and it would stay in it.
#[test]
fn a_speed_that_is_not_a_number_does_no_harm() {
    let mut output = output(|s| s.frame_limit = 0.0);
    output.shared.pacing.audio_production_speed.set(f64::NAN);
    for _ in 0..20 {
        output.frame(&[[400; 2]; FRAME]);
        fill(&output, 160);
    }
    assert!((399..=400).contains(&fill(&output, 100)[99][0]));
}
