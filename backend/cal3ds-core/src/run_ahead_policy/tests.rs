// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/tests/core/run_ahead_policy.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-run-ahead`: tests of the policy.

use super::Action::*;
use super::*;

const BUDGET: i64 = 16_667;

struct Game {
    policy: RunAheadPolicy,
    frame: FrameInput,
}
impl Game {
    fn new(configured_frames: u32, last_work_us: i64) -> Self {
        let frame = FrameInput {
            configured_frames,
            eligible: true,
            last_work_us,
            frame_budget_us: BUDGET,
            ..FrameInput::default()
        };
        Self { policy: RunAheadPolicy::default(), frame }
    }
    /// With frames ahead, of the first or, with two configured, the second depth.
    fn primed(configured_frames: u32, last_work_us: i64) -> Self {
        let mut game = Self::new(configured_frames, last_work_us);
        for _ in 0..PREWARM_FRAMES {
            assert_eq!(game.next(), Bypass);
        }
        assert_eq!((game.next(), game.policy.depth()), (Prime, 1));
        if configured_frames > 1 {
            assert_eq!((game.next(), game.policy.depth()), (CommitAndStep, 2));
        }
        game
    }
    fn decide(&mut self) -> Decision {
        self.policy.decide(&self.frame)
    }
    fn next(&mut self) -> Action {
        self.decide().action
    }
    fn press(&mut self) {
        self.frame.input.buttons ^= 1;
    }
    /// Frames with the same input stay at this depth.
    fn stays(&mut self, frames: u32, depth: u32) {
        for frame in 0..frames {
            assert_eq!(self.decide().depth, depth, "frame {frame}");
        }
    }
    fn overload(&mut self) {
        self.frame.last_work_us = 16_300;
        for _ in 0..OVERLOAD_FRAMES {
            self.press();
            self.decide();
        }
        self.frame.last_work_us = 5_000;
    }
}

#[test]
fn commits_steady_input_and_rolls_back_a_change() {
    let mut game = Game::new(1, 6000);
    for _ in 0..PREWARM_FRAMES {
        assert_eq!(game.next(), Bypass);
        assert!(game.policy.work_budget_us(BUDGET) > 0);
    }
    assert_eq!(game.next(), Prime);
    assert!(game.policy.is_speculating());
    assert_eq!(game.decide(), Decision { action: CommitAndStep, depth: 1, ..Decision::default() });
    // A stick at rest.
    game.frame.input.circle = (4, -5);
    assert_eq!(game.next(), CommitAndStep);
    game.frame.input.buttons = 1;
    assert_eq!(
        game.decide(),
        Decision { action: RollbackAndReplay, input_changed: true, depth: 1, ..Decision::default() }
    );
    assert_eq!(game.next(), CommitAndStep);
    for (touch, action) in [
        ((120, 100), RollbackAndReplay),
        ((122, 99), CommitAndStep),
        ((128, 99), RollbackAndReplay),
        ((128, 99), CommitAndStep),
    ] {
        game.frame.input.touch = Some(touch);
        assert_eq!(game.next(), action, "{touch:?}");
    }
    game.frame.input.touch = None;
    assert_eq!(game.next(), RollbackAndReplay);
    assert_eq!(game.policy.stats(), Stats { primed: 1, committed: 5, rolled_back: 4, ..Stats::default() });
}

#[test]
fn aborts_opts_out_and_waits_after_an_overload() {
    let mut game = Game::primed(1, 5000);
    game.frame.aborted = true;
    assert_eq!(game.decide(), Decision { action: RollbackAndReplay, depth: 1, ..Decision::default() });
    assert_eq!(game.policy.stats().aborted, 1);
    game.frame.aborted = false;

    game.frame.last_work_us = 16_200;
    for _ in 1..OVERLOAD_FRAMES {
        assert_eq!(game.next(), CommitAndStep);
    }
    let stop = game.decide();
    assert_eq!((stop.action, stop.auto_disengaged), (DisengageAndBypass, true));
    assert!(!game.policy.is_speculating());
    assert_eq!(game.policy.stats().overloads, 1);

    game.frame.last_work_us = 8000;
    for _ in 1..OVERLOAD_COOLDOWN {
        assert_eq!(game.decide(), Decision { auto_disengaged: true, ..Decision::default() });
    }
    assert!(game.policy.work_budget_us(BUDGET) > 0);
    for _ in 0..PREWARM_FRAMES {
        assert_eq!(game.decide(), Decision::default());
        assert!(game.policy.work_budget_us(BUDGET) > 0);
    }
    assert_eq!(game.decide(), Decision { action: Prime, depth: 1, ..Decision::default() });

    game.frame.eligible = false;
    assert_eq!((game.next(), game.next()), (DisengageAndBypass, Bypass));
    game.policy.reset();
    assert!(!game.policy.is_speculating());
    assert_eq!(game.policy.stats(), Stats::default());
}

#[test]
fn depth_changes_while_it_runs() {
    let mut game = Game::primed(5, 4000);
    game.stays(1, MAX_FRAMES);
    game.frame.configured_frames = 1;
    assert_eq!(game.decide(), Decision { action: CommitAndStep, depth: 1, ..Decision::default() });
    // Not deeper in a rollback, which would show one frame more at once.
    game.frame.configured_frames = 2;
    game.press();
    let (rollback, calm) = (game.decide(), game.decide());
    assert_eq!((rollback.action, rollback.depth), (RollbackAndReplay, 1));
    assert_eq!((calm.action, calm.depth), (CommitAndStep, 2));
}

#[test]
fn two_frames_become_one_under_load_and_come_back() {
    let mut game = Game::primed(2, 4500);
    game.frame.last_work_us = 16_200;
    for _ in 1..OVERLOAD_FRAMES {
        game.press();
        let decision = game.decide();
        assert_eq!((decision.action, decision.depth), (RollbackAndReplay, 2));
    }
    game.press();
    let decision = game.decide();
    assert_eq!((decision.action, decision.depth), (RollbackAndReplay, 1));
    assert_eq!((game.policy.stats().step_downs, game.policy.stats().overloads), (1, 0));
    game.frame.last_work_us = 5000;
    game.stays(STEP_DOWN_COOLDOWN - 1, 1);
    game.stays(1, 2);
}

#[test]
fn time_kept_free_follows_the_rollbacks() {
    let mut game = Game::new(1, 4500);
    assert_eq!(game.policy.work_budget_us(BUDGET), 0);
    for action in [Bypass, Prime] {
        assert_eq!(game.next(), action);
        assert_eq!(game.policy.work_budget_us(BUDGET), 13_000);
    }
    game.press();
    assert_eq!(game.next(), RollbackAndReplay);
    game.frame.last_work_us = 12_200;
    assert_eq!(game.next(), CommitAndStep);
    assert_eq!(game.policy.work_budget_us(BUDGET), 13_700);

    game.press();
    game.frame.last_work_us = 4500;
    assert_eq!(game.next(), RollbackAndReplay);
    game.frame.last_work_us = 16_000;
    assert_eq!(game.next(), CommitAndStep);
    assert_eq!(game.policy.work_budget_us(BUDGET), BUDGET * 92 / 100);

    game.frame.configured_frames = 0;
    assert_eq!(game.next(), DisengageAndBypass);
    assert_eq!(game.policy.work_budget_us(BUDGET), 0);
}

#[test]
fn leaves_out_the_middle_checkpoint_while_a_stick_moves() {
    let mut game = Game::primed(2, 6000);
    let mut turn = |x: i16| {
        game.frame.input.circle.0 = x;
        let decision = game.decide();
        game.frame.intermediate_deferred = decision.defer_intermediate;
        (decision.action, decision.input_changed, decision.defer_intermediate)
    };
    assert_eq!(turn(20), (RollbackAndReplay, true, false));
    assert_eq!(turn(40), (RollbackAndReplay, true, true));
    assert_eq!(turn(60), (RollbackAndReplay, true, true));
    // At rest: once more to have both, then as usual.
    assert_eq!(turn(60), (RollbackAndReplay, false, false));
    assert_eq!(turn(60), (CommitAndStep, false, false));
    assert_eq!(game.policy.stats().deferred, 2);
    game.frame.configured_frames = 1;
    for x in [80, 100, 120] {
        game.frame.input.circle.0 = x;
        assert!(!game.decide().defer_intermediate);
    }
}

#[test]
fn waits_longer_each_time_two_frames_were_too_much() {
    let mut game = Game::primed(2, 4500);
    game.overload();
    assert_eq!(game.policy.stats().step_downs, 1);
    // A rollback of one frame that takes 13.5 ms: two would be too much again.
    game.stays(STEP_DOWN_COOLDOWN - 10, 1);
    game.press();
    assert_eq!(game.next(), RollbackAndReplay);
    game.frame.last_work_us = 13_500;
    game.stays(1, 1);
    game.frame.last_work_us = 5000;
    game.stays(8, 1);
    game.stays(STEP_DOWN_COOLDOWN / 2 - 1, 1);
    for _ in 0..2 * STEP_DOWN_COOLDOWN {
        game.decide();
    }
    assert_eq!(game.policy.depth(), 2);

    game.overload();
    game.stays(2 * STEP_DOWN_COOLDOWN - 1, 1);
    game.stays(BACKOFF_RESET + 1, 2);
    game.overload();
    assert_eq!(game.policy.stats().step_downs, 3);
    game.stays(STEP_DOWN_COOLDOWN - 1, 1);
    game.stays(1, 2);
}

#[test]
fn scheduler_hears_of_heavy_rollbacks_of_two_frames() {
    let mut game = Game::primed(1, 5000);
    let mut rollback = |configured: u32, work_us: i64| {
        game.frame.configured_frames = configured;
        game.frame.last_work_us = 5000;
        game.decide();
        game.press();
        assert_eq!(game.next(), RollbackAndReplay);
        game.frame.last_work_us = work_us;
        game.decide();
        game.policy.work_floor_us()
    };
    assert_eq!(rollback(1, 15_000), 0);
    assert_eq!(rollback(2, 9_500), 0);
    let most = BUDGET * FLOOR_MAX_PCT / 100;
    assert_eq!(rollback(2, 16_500), most);
    game.frame.last_work_us = 5000;
    for left in (0..FLOOR_HOLD - 1).rev() {
        game.decide();
        assert_eq!(game.policy.work_floor_us() != 0, left != 0);
    }
    game.press();
    game.decide();
    game.frame.last_work_us = 16_500;
    game.decide();
    assert_eq!(game.policy.work_floor_us(), most);
    game.policy.reset();
    assert_eq!(game.policy.work_floor_us(), 0);
}

/// The C++ header, given the same 300,000 frames, comes to this number.
#[test]
fn decides_as_the_original_does() {
    let mut state = 0x0123_4567_89AB_CDEFu64;
    let mut below = |end: u32| {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32 % end
    };
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    let mut policy = RunAheadPolicy::default();
    let mut frame = FrameInput::default();
    let mut seen = [0; 5];
    // How calm the player is, and how fast the device, change every now and then.
    let (mut calm, mut work) = (1, 5000);
    for at in 0..300_000 {
        if at % 700 == 0 {
            calm = 1 + below(60);
            work = 3000 + below(15_000) as i64;
            frame.configured_frames = below(4);
            frame.frame_budget_us = if below(5) == 0 { 33_333 } else { BUDGET };
        }
        if below(calm) == 0 {
            match below(5) {
                0 => frame.input.buttons = below(4),
                1 => frame.input.circle = (below(40) as i16 - 20, below(40) as i16 - 20),
                2 => frame.input.c_stick = (below(309) as i16 - 154, below(40) as i16 - 20),
                3 => frame.input.touch = Some((below(8) as u16, below(8) as u16)),
                _ => frame.input.touch = None,
            }
        }
        frame.eligible = below(500) != 0;
        frame.aborted = below(100) == 0;
        frame.last_work_us = if below(300) == 0 { 0 } else { work + below(4000) as i64 - 2000 };
        let decision = policy.decide(&frame);
        frame.intermediate_deferred = decision.defer_intermediate;
        if below(2000) == 0 {
            policy.disengage();
        }
        seen[decision.action as usize] += 1;
        for value in [
            decision.action as i64,
            decision.input_changed as i64,
            decision.auto_disengaged as i64,
            decision.depth as i64,
            decision.defer_intermediate as i64,
            policy.work_budget_us(frame.frame_budget_us),
            policy.work_floor_us(),
        ] {
            hash = (hash ^ value as u64).wrapping_mul(0x100_0000_01B3);
        }
    }
    let stats = policy.stats();
    println!("{hash:#018X} {seen:?} {stats:?}");
    assert!(seen.iter().all(|count| *count > 100) && stats.step_downs > 10 && stats.overloads > 10);
    assert_eq!(hash, REFERENCE);
}
const REFERENCE: u64 = 0x9BC2_71E2_72A2_C2DC;
