//! Holding a game's start while the pipelines and vertex programs of its earlier runs are
//! made, when the player asked for it (`CALAMANSI_WARM_HOLD`).

use std::sync::atomic::Ordering;
use std::time::Duration;

/// The longest a start is held.
const LONGEST: Duration = Duration::from_secs(30);

/// Shaders still to make before the game starts, and how many there were. Nothing left lets
/// it start. Reads counters only, so it needs no session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Held {
    pub left: usize,
    pub queued: usize,
}

/// What a start held for `since` still waits for.
pub fn held(since: Duration) -> Held {
    let on = std::env::var("CALAMANSI_WARM_HOLD").is_ok_and(|v| v == "1");
    let read = |counts: &[std::sync::atomic::AtomicUsize; 2]| counts.each_ref().map(|n| n.load(Ordering::Relaxed));
    held_for(on, since, read(&zakuro_gpu::WARM_LEFT), read(&zakuro_gpu::WARM_QUEUED))
}

fn held_for(on: bool, since: Duration, left: [usize; 2], queued: [usize; 2]) -> Held {
    let left_over: usize = left.iter().sum();
    if !on || since >= LONGEST || left_over == 0 {
        if on {
            log::info!("the start was held {since:.1?} for shaders, {left_over} still to make");
        }
        return Held { left: 0, queued: 0 };
    }
    // a kind with nothing left may count what an earlier game queued
    let queued = (0..2).filter(|&kind| left[kind] > 0).map(|kind| queued[kind].max(left[kind])).sum();
    Held { left: left_over, queued }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_is_held_while_shaders_are_left_and_no_longer_than_the_cap() {
        let soon = Duration::from_secs(1);
        let free = Held { left: 0, queued: 0 };
        assert_eq!(held_for(true, soon, [0, 7], [50, 20]), Held { left: 7, queued: 20 });
        assert_eq!(held_for(true, soon, [1, 7], [0, 20]), Held { left: 8, queued: 21 });
        assert_eq!(held_for(true, soon, [0, 0], [50, 20]), free);
        assert_eq!(held_for(true, LONGEST, [0, 7], [0, 20]), free);
        assert_eq!(held_for(false, soon, [0, 7], [0, 20]), free);
    }
}
