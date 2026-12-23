// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-hitch-tracker`: images on their way to the display, and how long each game frame stayed on it.

use super::tracker::{
    Cause, DISCONTINUITY, Hitch, MIN_HISTORY, MS, Recent, State, Tracker, USUAL_WINDOW, median, to_ms,
};

#[derive(Clone, Copy)]
pub struct Present {
    id: u32,
    game_frame: u32,
    submitted: i64,
    queued: i64,
    desired: Option<i64>,
    /// No earlier image of the same game frame.
    first_of_frame: bool,
    /// Reported by the display, or given up on.
    shown: bool,
}
pub struct Drop {
    pub when: i64,
    pub first_of_frame: bool,
}
pub struct Shown {
    pub when: i64,
    pub refreshes: u32,
}
/// The game frame that is on the display.
struct Current {
    game_frame: u32,
    since: i64,
}

pub struct Screen {
    /// The display says when it showed an image.
    pub timed: bool,
    pub refresh_period: i64,
    pub present_mode: &'static str,
    presents: Recent<Present, 64>,
    pub frames: Recent<Shown, 1024>,
    pub drops: Recent<Drop, 256>,
    pub latencies: Recent<i64, 32>,
    current: Option<Current>,
    /// The image reported last, to tell when the next one took its place before it was seen.
    last_displayed: i64,
    last_first_of_frame: bool,
}
impl Screen {
    pub const fn new() -> Self {
        Self {
            timed: false,
            refresh_period: 0,
            present_mode: "",
            presents: Recent::new(),
            frames: Recent::new(),
            drops: Recent::new(),
            latencies: Recent::new(),
            current: None,
            last_displayed: 0,
            last_first_of_frame: false,
        }
    }
    /// The display stays as it is.
    pub fn clear(&mut self) {
        self.presents.0.clear();
        self.frames.0.clear();
        self.drops.0.clear();
        self.latencies.0.clear();
        self.current = None;
    }
}

/// For the log: a time that is short enough to compare.
fn short(time: i64) -> f64 {
    to_ms(time % (100_000 * MS))
}

impl Tracker {
    pub fn set_display_timing(&self, available: bool, refresh_period: i64, present_mode: &'static str) {
        let screen = &mut self.state.lock().screen;
        screen.timed = available;
        screen.refresh_period = refresh_period;
        screen.present_mode = present_mode;
        screen.current = None;
    }

    pub fn present_queued(&self, id: u32, game_frame: u32, submitted: i64, desired: Option<i64>, now: i64) {
        let presents = &mut self.state.lock().screen.presents;
        let first_of_frame = presents.0.front().is_none_or(|last| last.game_frame != game_frame);
        presents.push(Present { id, game_frame, submitted, queued: now, desired, first_of_frame, shown: false });
    }

    /// Returns lines to log. `log_presents` asks for one about each image.
    pub fn present_shown(&self, id: u32, displayed: i64, margin: i64, now: i64, log_presents: bool) -> Vec<String> {
        let mut lines = Vec::new();
        let mut state = self.state.lock();
        let screen = &mut state.screen;
        let period = screen.refresh_period;
        let Some(index) = screen.presents.0.iter().position(|present| present.id == id) else { return lines };
        screen.presents.0[index].shown = true;
        let present = screen.presents.0[index];

        // Images queued earlier that the display never reported were replaced before it took them.
        let mut dropped = 0;
        for lost in screen.presents.0.range_mut(index + 1..).take_while(|earlier| !earlier.shown) {
            lost.shown = true;
            screen.drops.push(Drop { when: now, first_of_frame: lost.first_of_frame });
            dropped += 1;
            if log_presents {
                lines.push(format!(
                    "Present {} frame {} never shown: handed over at {:.1}, queued +{:.1}, asked for +{:.1}; the one \
                     shown in its place, {id}, was asked for {:.1} after it",
                    lost.id,
                    lost.game_frame,
                    short(lost.submitted),
                    to_ms(lost.queued - lost.submitted),
                    lost.desired.map_or(0.0, |desired| to_ms(desired - lost.submitted)),
                    lost.desired.zip(present.desired).map_or(0.0, |(lost, shown)| to_ms(shown - lost))
                ));
            }
        }

        // Two images reported for the same refresh: the earlier one was never seen.
        let same_refresh = screen.current.is_some() && (displayed - screen.last_displayed).abs() < period / 4;
        if same_refresh {
            screen.drops.push(Drop { when: now, first_of_frame: screen.last_first_of_frame });
            dropped += 1;
        }
        screen.last_displayed = displayed;
        screen.last_first_of_frame = present.first_of_frame;

        let latency = displayed - present.submitted;
        if latency > 0 && latency < DISCONTINUITY {
            screen.latencies.push(latency);
        }
        if log_presents && period > 0 {
            // Where in the display's refresh cycle the emulation thread handed the image over.
            let phase = period - latency.rem_euclid(period);
            lines.push(format!(
                "Present {id} frame {}{}: handed over at {:.1}, {:.1} ms into the refresh, queued +{:.1}, shown +{:.1}, \
                 ready {:.1} early, {dropped} dropped before it, asked for +{:.1}",
                present.game_frame,
                if present.first_of_frame { " (new)" } else { "" },
                short(present.submitted),
                to_ms(phase),
                to_ms(present.queued - present.submitted),
                to_ms(latency),
                to_ms(margin),
                present.desired.map_or(0.0, |desired| to_ms(desired - present.submitted))
            ));
        }

        let next = Current { game_frame: present.game_frame, since: displayed };
        match &mut screen.current {
            None => screen.current = Some(next),
            // It took the place of the image that started this stretch.
            Some(current) if same_refresh && displayed <= current.since + period / 4 => {
                current.game_frame = present.game_frame;
            }
            Some(current) if present.game_frame != current.game_frame && displayed > current.since => {
                let left = std::mem::replace(current, next);
                lines.extend(finish_screen_frame(&mut state, &left, displayed, &present, margin, now));
            }
            Some(_) => {}
        }
        lines
    }
}

/// The image of a game frame left the screen, replaced by that of `next`. Returns a line to log if it stayed for longer
/// than usual.
fn finish_screen_frame(
    state: &mut State,
    left: &Current,
    displayed: i64,
    next: &Present,
    margin: i64,
    now: i64,
) -> Option<String> {
    let duration = displayed - left.since;
    let period = state.screen.refresh_period;
    if period <= 0 || duration >= DISCONTINUITY {
        return None;
    }
    let refreshes = ((duration + period / 2) / period) as u32;
    // What is usual, before this one is added.
    let usual = median(state.screen.frames.0.iter().map(|frame| frame.refreshes));
    state.screen.frames.push(Shown { when: now, refreshes });
    let (usual, _) = usual.filter(|&(usual, count)| count >= MIN_HISTORY && usual != 0 && refreshes > usual)?;

    // The next frame came late. Either the emulation delivered it late, or it handed it over on time and the way to the
    // screen took longer: its first image was replaced by a later one before the display took it, or the display took it
    // later than usual.
    let frame = state.frames.0.iter().take(USUAL_WINDOW).find(|frame| frame.id == next.game_frame).copied();
    let from_emulation = frame.and_then(|frame| frame.hitch);
    let cause = from_emulation.unwrap_or(if next.first_of_frame { Cause::ShownLate } else { Cause::Replaced });
    state.hitches.push(Hitch {
        when: now,
        on_screen: true,
        cause,
        duration,
        excess: i64::from(refreshes - usual) * period,
        cause_time: 0,
        periods: refreshes,
    });
    state.may_log(now).then(|| {
        let why = match from_emulation {
            Some(cause) => format!("late from emulation ({})", cause.name()),
            None => format!("on time from emulation, {}", cause.name()),
        };
        format!(
            "Hitch on screen: frame {} stayed {refreshes} refreshes ({:.1} ms, usual {usual}), next frame {} {why} | \
             emulation interval {:.1} ms, shown image handed over to queued {:.1} ms, to display {:.1} ms, ready {:.1} \
             ms early",
            left.game_frame,
            to_ms(duration),
            next.game_frame,
            frame.map_or(0.0, |frame| to_ms(frame.interval)),
            to_ms(next.queued - next.submitted),
            to_ms(displayed - next.submitted),
            to_ms(margin)
        )
    })
}
