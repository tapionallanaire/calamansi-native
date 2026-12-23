// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-frame-output`: decides when each image the emulation hands over should reach the screen.
//!
//! The emulation thread hands an image over when the work of a VBlank is done, which is not at a regular time: the work of
//! one VBlank can take a few milliseconds and that of the next one thirty. Shown as they come, such images stay on screen
//! for uneven numbers of refreshes. Here each image gets a refresh of its own instead, from the number of the VBlank it
//! belongs to: images of VBlanks that are n apart are shown n refreshes apart, as long as they are handed over early enough
//! for theirs.
//!
//! For that the emulation has to produce one VBlank per display refresh (or per whole number of them). When the two rates
//! are close, the pacer asks for a slightly different emulation speed (0.28% faster for a 60 Hz display) and keeps
//! correcting it, so that images are handed over a steady time ahead of the refresh they are meant for. When the rates are
//! not close the images are still spaced by their VBlank numbers, at the emulation's own rate.
//!
//! It needs a presentation backend that tells when images reached the display and that accepts a display time for each
//! image. Without one, [`FramePacer::schedule`] returns no time and the speed stays 1.
//!
//! Times are signed nanoseconds of `CLOCK_MONOTONIC`, which is what Vulkan reports, or lengths of time.

#[cfg(test)]
mod tests;

use crate::policies::LowLatencyPacing;
use cal3ds_api::gpu::FRAME_TICKS;
use cal3ds_api::pacing::Gauge;
use cal3ds_common::logging::Experiment;
use parking_lot::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

const MS: i64 = 1_000_000;
const SECOND: i64 = 1000 * MS;

/// Time an emulated VBlank takes at the nominal speed.
const VBLANK_PERIOD: f64 = 1e9 * FRAME_TICKS as f64 / 268_111_856.0;

/// How far the emulation's rate may be from the display's (or a whole fraction of it) for the emulation to be kept in
/// step with it.
const MAX_RATE_DIFFERENCE: f64 = 0.01;

/// Largest change of speed to hold the lead, and the change per nanosecond the lead is off: 0.1% for 5 ms, which takes
/// those 5 ms back in about five seconds.
const MAX_CORRECTION: f64 = 0.003;
const CORRECTION_GAIN: f64 = 0.001 / (5.0 * MS as f64);
/// The largest change of speed while the lead is more than a refresh off, as after a load.
const MAX_CATCH_UP: f64 = 0.010;

/// Without a report from the display for this long there is nothing to schedule against.
const STALE_AFTER: i64 = 250 * MS;

/// Images of VBlanks further apart than this are not paced relative to each other.
const MAX_VBLANK_GAP: u64 = 120;

/// Shares of late images at which pacing is given up and taken up again.
const OVERLOAD_ENTER: f64 = 0.15;
const OVERLOAD_LEAVE: f64 = 0.02;

/// Images shown on time in a row after which the minimum lead is tried a little lower.
const LOWER_LEAD_AFTER: u32 = 120;

/// Where the display reports how early each image was ready: how early the least ready of the recent images is to be, and
/// how far below what the display needed for them a lead may be before the image is taken for late (images reported 2 to
/// 5 ms late were still shown).
const READY_TARGET: i64 = 3 * MS;
const SLIP_SLACK: i64 = 2 * MS;
const REPORTS_TO_GO_BY: usize = 8;

/// The most lead that is aimed for, and the most an image is put behind what it needs for the sake of the one before it,
/// both in the images' own period. A display with six images shows one, and with more than three or four queued the frame
/// being drawn waits for one of them.
const MOST_LEAD: f64 = 3.0;
const MOST_QUEUED_AHEAD: f64 = 2.0;
/// How long before the display took it an image was finished, in the images' period, for it to have been waiting in the
/// queue and not for the GPU (an image the GPU has just finished is taken at the next refresh).
const LONG_READY: f64 = 1.5;

/// Images that are remembered from their hand-over until the display reports them.
const REMEMBERED: usize = 16;

/// Figures of the pacer for the overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PacerStatus {
    /// Images are being given display times.
    pub active: bool,
    /// Emulated VBlanks are kept in step with the display's refreshes.
    pub locked: bool,
    /// Images keep coming too late: they are shown as they come.
    pub overloaded: bool,
    /// Emulation speed asked for, relative to the nominal one.
    pub speed: f64,
    /// Measured refresh period of the display.
    pub period_ms: f64,
    /// How long before its refresh the latest of the recent images came.
    pub lead_ms: f64,
    /// The lead aimed for.
    pub target_ms: f64,
    /// The lead below which an image misses its refresh.
    pub minimum_ms: f64,
    /// Of that, the time allowed for an image to get through the GPU.
    pub work_ms: f64,
    /// How early the least ready of the recent images was, as reported.
    pub ready_ms: f64,
    /// Images that came too late for their refresh.
    pub slips: u32,
    /// Images that were on time and still shown late.
    pub misses: u32,
}

/// An `Instant` as the nanoseconds of `CLOCK_MONOTONIC` that the display's times are in. On the PC, where no display takes
/// times, they count from about the first call.
pub fn monotonic_ns(at: Instant) -> i64 {
    static ORIGIN: OnceLock<(Instant, i64)> = OnceLock::new();
    let &(origin, ns) = ORIGIN.get_or_init(clock_origin);
    match at.checked_duration_since(origin) {
        Some(after) => ns + nanos(after),
        None => ns - nanos(origin.duration_since(at)),
    }
}
fn nanos(time: Duration) -> i64 {
    time.as_nanos() as i64
}

/// The same moment on both clocks. `Instant` is `CLOCK_MONOTONIC` there, but does not say its number.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn clock_origin() -> (Instant, i64) {
    use std::ffi::{c_int, c_long};
    #[repr(C)]
    struct TimeSpec {
        seconds: c_long,
        nanoseconds: c_long,
    }
    unsafe extern "C" {
        fn clock_gettime(clock: c_int, time: *mut TimeSpec) -> c_int;
    }
    const CLOCK_MONOTONIC: c_int = 1;
    // The closest of a few tries: the thread may lose its core between the two.
    let tries = (0..16).map(|_| {
        let before = Instant::now();
        let mut time = TimeSpec { seconds: 0, nanoseconds: 0 };
        // SAFETY: the structure is that of 64-bit Linux, and outlives the call.
        let result = unsafe { clock_gettime(CLOCK_MONOTONIC, &mut time) };
        assert_eq!(result, 0, "no monotonic clock");
        let between = before.elapsed();
        (between, before + between / 2, time.seconds as i64 * SECOND + time.nanoseconds as i64)
    });
    let (_, at, ns) = tries.min_by_key(|(between, ..)| *between).unwrap();
    (at, ns)
}
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn clock_origin() -> (Instant, i64) {
    (Instant::now(), 0)
}

/// Locks the emulation to the display: says when each image should be shown and by how much the
/// emulation has to run faster or slower. Shared by the emulation and the present thread.
pub struct FramePacer {
    pacer: Mutex<Pacer>,
    speed_scale: Gauge,
    active: AtomicBool,
}
impl Default for FramePacer {
    fn default() -> Self {
        Self { pacer: Mutex::default(), speed_scale: Gauge::new(1.0), active: AtomicBool::new(false) }
    }
}
impl FramePacer {
    pub fn new() -> Self {
        Self::default()
    }
    fn update<T>(&self, change: impl FnOnce(&mut Pacer) -> T) -> T {
        let mut pacer = self.pacer.lock();
        let result = change(&mut pacer);
        self.speed_scale.set(pacer.speed_scale);
        self.active.store(pacer.gives_times, Relaxed);
        result
    }

    /// The refresh period of the display, and whether it reports display times and takes them.
    pub fn set_display(&self, period: Duration, can_schedule: bool) {
        self.update(|pacer| pacer.set_display(nanos(period), can_schedule));
    }
    /// How far apart in time the images handed over are meant to be. Zero, as at first, is an emulated VBlank of the
    /// 3DS's; half that with the emulated display at 120 Hz on a 120 Hz screen.
    pub fn set_image_period(&self, period: Duration) {
        let period = if period.is_zero() { VBLANK_PERIOD } else { nanos(period) as f64 };
        self.update(|pacer| pacer.image_period = period);
    }
    /// An image reached the display at this time.
    /// `margin`: how long before its deadline the image was ready, if the driver says so.
    pub fn note_displayed(&self, present: u32, at_ns: u64, margin: Option<i64>) {
        self.update(|pacer| pacer.note_displayed(present, at_ns as i64, margin, monotonic_ns(Instant::now())));
    }
    /// The image has been rendered and is being queued for the display. How long that took from its hand-over is part of
    /// the lead an image needs.
    pub fn note_queued(&self, present: u32, now: Instant) {
        self.update(|pacer| pacer.note_queued(present, monotonic_ns(now)));
    }
    /// The frame being rendered has to wait for the display to have an image free for it, from now until
    /// [`Self::end_image_wait`]. That happens when images are queued ahead of their times, which is the pacer's own doing:
    /// such a wait is not part of what an image takes to be queued. A second call does not start the wait anew.
    pub fn begin_image_wait(&self, now: Instant) {
        self.update(|pacer| pacer.begin_image_wait(monotonic_ns(now)));
    }
    /// Nothing happens if no frame waits.
    pub fn end_image_wait(&self, now: Instant) {
        self.update(|pacer| pacer.end_image_wait(monotonic_ns(now)));
    }
    /// A wait that is over, where no image is handed over or queued meanwhile. Otherwise see [`Self::begin_image_wait`].
    pub fn image_wait(&self, began: Instant, ended: Instant) {
        self.update(|pacer| {
            pacer.begin_image_wait(monotonic_ns(began));
            pacer.end_image_wait(monotonic_ns(ended));
        });
    }
    /// The image `present` (not 0) of VBlank number `vblank` is being handed over.
    /// Time for `VkPresentTimeGOOGLE`; 0 is "as soon as possible".
    pub fn schedule(&self, present: u32, vblank: u64, now: Instant) -> u64 {
        self.update(|pacer| pacer.schedule(present, vblank, monotonic_ns(now))).unwrap_or(0) as u64
    }
    /// Stops pacing until the next image, as after a pause or while the speed is not the normal one.
    pub fn reset(&self) {
        self.update(Pacer::reset);
    }
    /// Turns the low latency mode on or off, which starts anew if it changes.
    pub fn set_low_latency(&self, on: bool) {
        self.update(|pacer| pacer.set_low_latency(on));
    }
    /// Whether images are given display times.
    pub fn is_active(&self) -> bool {
        self.active.load(Relaxed)
    }
    /// Emulation speed that keeps VBlanks in step with the display, relative to the nominal one. 1 when they are not kept
    /// in step. Goes to `Pacing` for the frame limiter.
    pub fn speed_scale(&self) -> f64 {
        self.speed_scale.get()
    }
    pub fn status(&self) -> PacerStatus {
        self.pacer.lock().status()
    }
}

/// The last `N` values.
#[derive(Clone, Copy)]
struct Recent<const N: usize> {
    values: [i64; N],
    count: usize,
}
impl<const N: usize> Default for Recent<N> {
    fn default() -> Self {
        Self { values: [0; N], count: 0 }
    }
}
impl<const N: usize> Recent<N> {
    fn push(&mut self, value: i64) {
        self.values[self.count % N] = value;
        self.count += 1;
    }
    fn clear(&mut self) {
        self.count = 0;
    }
    fn lowest(&self) -> Option<i64> {
        self.values[..self.count.min(N)].iter().min().copied()
    }
    fn is_full(&self) -> bool {
        self.count >= N
    }
}

/// An image with a slot. `present` is 0 where there is none.
#[derive(Clone, Copy, Default)]
struct Scheduled {
    present: u32,
    target: i64,
    lead: i64,
    /// How long it took from hand-over to being queued, once that is known (all of it, with what it waited for a display
    /// image).
    work: i64,
}
#[derive(Clone, Copy, Default)]
struct HandedOver {
    present: u32,
    time: i64,
    /// What frames had waited for a display image in all when it was handed over.
    waited_before: i64,
    /// What of its way to the queue was such a wait, once it is queued.
    waited: i64,
}

/// What an image is to have before its refresh.
struct Lead {
    wanted: i64,
    /// With less it is late.
    needed: i64,
    most_queued_ahead: i64,
    max_correction: f64,
    max_catch_up: f64,
    correction_gain: f64,
}

/// `FramePacer` without its lock and clock.
struct Pacer {
    // The display.
    can_schedule: bool,
    /// Refresh period, measured once reports come in.
    period: f64,
    /// As the display announces it.
    nominal_period: i64,
    /// How far apart the images handed over are meant to be.
    image_period: f64,
    /// Time of the last reported refresh.
    last_display: Option<i64>,
    /// An earlier refresh the period is measured from.
    period_anchor: Option<i64>,
    /// When the last report came in.
    last_report: i64,

    // The schedule.
    /// VBlank and time of the last slot.
    reference: Option<(u64, i64)>,
    locked: bool,
    /// What the display needs: how long before its refresh an image has to be queued.
    minimum_lead: i64,
    /// How early images were ready, where the display said so. From the eighth on the lead goes by that: `minimum_lead`
    /// is what the display needed for the recent images.
    ready: Recent<32>,
    /// How long an image may take from hand-over to being queued (rendered by the GPU): the longest of the recent ones,
    /// let down slowly. The lead asked for is the two together.
    work_allowance: i64,
    /// Kept between the minimum lead and the latest recent image. Grows when images come too late, shrinks slowly while
    /// they do not.
    margin: i64,
    leads: Recent<32>,
    slips: u32,
    misses: u32,
    /// Share of the recent images that came too late for their refresh. When that is many of them, the emulation or the
    /// GPU cannot keep up and no amount of lead helps: giving the images times would only add to the delay.
    late_rate: f64,
    overloaded: bool,
    /// Images shown at their refresh since the minimum lead was last changed.
    on_time_streak: u32,
    previous_scheduled_display: i64,
    scheduled: [Scheduled; REMEMBERED],
    next_scheduled: usize,

    // When the last images were handed over, and how long after that the display could have shown them: what an image that
    // has no slot to keep is given its time by. That is when the display did show each, less how early it says the image
    // was ready and less what the frame waited for a display image. (Not when it was shown: an image is shown no sooner
    // than the time it was given, and times taken from that would only ever get later.)
    handed_over: [HandedOver; REMEMBERED],
    needs: Recent<8>,
    /// How long before the display took them the same images were ready.
    waits: Recent<8>,
    last_time_given: i64,
    /// The image the display reported last, and when it showed it.
    last_shown: Option<(u32, i64)>,
    /// How long frames have waited for a display image in all, and since when one is waiting.
    image_wait_total: i64,
    image_wait_since: Option<i64>,

    low_latency: Option<LowLatencyPacing>,

    speed_scale: f64,
    gives_times: bool,
}

impl Default for Pacer {
    fn default() -> Self {
        Self {
            can_schedule: false,
            period: 0.0,
            nominal_period: 0,
            image_period: VBLANK_PERIOD,
            last_display: None,
            period_anchor: None,
            last_report: 0,
            reference: None,
            locked: false,
            minimum_lead: 0,
            ready: Recent::default(),
            work_allowance: 0,
            margin: 0,
            leads: Recent::default(),
            slips: 0,
            misses: 0,
            late_rate: 0.0,
            overloaded: false,
            on_time_streak: 0,
            previous_scheduled_display: 0,
            scheduled: Default::default(),
            next_scheduled: 0,
            handed_over: Default::default(),
            needs: Recent::default(),
            waits: Recent::default(),
            last_time_given: 0,
            last_shown: None,
            image_wait_total: 0,
            image_wait_since: None,
            low_latency: None,
            speed_scale: 1.0,
            gives_times: false,
        }
    }
}

impl Pacer {
    fn set_display(&mut self, period: i64, can_schedule: bool) {
        self.can_schedule = can_schedule && period > 0;
        self.nominal_period = period;
        self.period = period as f64;
        self.last_display = None;
        self.period_anchor = None;
        // A first guess: the display takes an image a little under a refresh before it shows it. Images that are shown
        // late in spite of it raise the guess.
        self.minimum_lead = self.first_minimum_lead();
        self.work_allowance = 0;
        self.margin = period / 4;
        self.reset();
    }
    fn first_minimum_lead(&self) -> i64 {
        self.nominal_period * 3 / 4 + 4 * MS
    }
    fn reset(&mut self) {
        self.reference = None;
        self.locked = false;
        self.leads.clear();
        self.late_rate = 0.0;
        self.overloaded = false;
        self.speed_scale = 1.0;
        self.gives_times = false;
    }
    fn set_low_latency(&mut self, on: bool) {
        if self.low_latency.is_some() != on {
            self.low_latency = on.then(LowLatencyPacing::default);
            self.reset();
        }
    }

    /// The refresh that is this many periods after the last reported one.
    fn refresh(&self, refreshes: f64) -> i64 {
        self.last_display.unwrap_or(0) + (refreshes * self.period).round() as i64
    }
    fn refreshes_until(&self, time: i64) -> f64 {
        (time - self.last_display.unwrap_or(0)) as f64 / self.period
    }
    fn refresh_at_or_after(&self, time: i64) -> i64 {
        self.refresh(self.refreshes_until(time).ceil())
    }
    fn nearest_refresh(&self, time: i64) -> i64 {
        self.refresh(self.refreshes_until(time).round())
    }
    fn part_of_period(&self, part: f64) -> i64 {
        (self.period * part) as i64
    }

    fn image_wait_up_to(&self, time: i64) -> i64 {
        self.image_wait_total + self.image_wait_since.map_or(0, |since| (time - since).max(0))
    }
    fn begin_image_wait(&mut self, now: i64) {
        self.image_wait_since.get_or_insert(now);
    }
    fn end_image_wait(&mut self, now: i64) {
        self.image_wait_total = self.image_wait_up_to(now);
        self.image_wait_since = None;
    }

    fn note_queued(&mut self, present: u32, time: i64) {
        let waited_in_all = self.image_wait_up_to(time);
        let image = &mut self.handed_over[present as usize % REMEMBERED];
        if present == 0 || image.present != present || time <= image.time {
            return;
        }
        // What of its way here the frame waited for the display to have an image free is not the image's own: the display
        // has none free when images are queued ahead of their times, and more lead for that would queue them further ahead
        // still.
        let taken = time - image.time;
        image.waited = (waited_in_all - image.waited_before).clamp(0, taken);
        // Not more than a few refreshes: beyond that the GPU cannot keep up, which is not for a lead to make up.
        let work = (taken - image.waited).min(self.nominal_period * 2);
        if work > self.work_allowance {
            self.work_allowance = work;
        } else {
            // Down slowly, over a few seconds: a scene's heavy frames come back.
            self.work_allowance -= (self.work_allowance - work) / 256;
        }
        if let Some(image) = self.scheduled.iter_mut().find(|image| image.present == present) {
            image.work = taken;
        }
    }

    /// `present` is 0 for a refresh that is not known to have shown an image of ours. `now` is when the report came in.
    fn note_displayed(&mut self, present: u32, time: i64, margin: Option<i64>, now: i64) {
        self.last_report = now;
        if present != 0 {
            self.note_need(present, time, margin);
            if self.last_shown.is_none_or(|(_, last)| time >= last) {
                self.last_shown = Some((present, time));
            }
        }
        self.measure_period(time);
        self.last_display = Some(self.last_display.map_or(time, |last| last.max(time)));
        if present != 0 {
            if !self.overloaded {
                self.drop_skipped(present);
            }
            if let Some(index) = self.scheduled.iter().position(|image| image.present == present) {
                let image = std::mem::take(&mut self.scheduled[index]);
                self.learn_from(&image, time, margin);
                self.previous_scheduled_display = time;
            }
        }
    }

    fn note_need(&mut self, present: u32, time: i64, margin: Option<i64>) {
        let image = &self.handed_over[present as usize % REMEMBERED];
        if image.present != present || time <= image.time {
            return;
        }
        // How long after its hand-over it could have been shown: when it was, less how early the display says it was ready
        // (an image waits for the time it was given) and less what the frame waited for a display image.
        let need = time - image.time - image.waited;
        let need = match margin {
            // The display does not say: no more than the pacer itself takes an image to need.
            None => need.min(self.minimum_lead + self.work_allowance + self.nominal_period),
            Some(margin) => need - margin.max(0),
        };
        self.needs.push(need.max(0));
        self.waits.push(margin.unwrap_or(0).max(0));
    }

    /// The refresh period, from reports far enough apart for their precision not to matter.
    fn measure_period(&mut self, time: i64) {
        let is_later = self.last_display.is_some_and(|last| time > last);
        let anchor = self.period_anchor.filter(|anchor| is_later && time - anchor <= 4 * SECOND);
        let Some(anchor) = anchor else {
            self.period_anchor = Some(time);
            return;
        };
        if time - anchor < SECOND {
            return;
        }
        let elapsed = (time - anchor) as f64;
        let refreshes = (elapsed / self.period).round();
        if refreshes > 0.0 {
            let measured = elapsed / refreshes;
            if (measured / self.nominal_period as f64 - 1.0).abs() < MAX_RATE_DIFFERENCE {
                self.period += (measured - self.period) * 0.5;
            }
        }
        self.period_anchor = Some(time);
    }

    /// An image given a time that the display never reported, while a later one is reported now, was skipped: it was queued
    /// too late for its refresh and the next one took its place. The display needs images earlier than estimated.
    fn drop_skipped(&mut self, present: u32) {
        for index in 0..REMEMBERED {
            let image = self.scheduled[index];
            // The numbers count up and wrap. A skipped one is a few behind.
            let behind = present.wrapping_sub(image.present);
            if image.present == 0 || behind == 0 || behind as usize > REMEMBERED {
                continue;
            }
            // One that had lead to spare was skipped for another reason.
            let slack = image.lead - image.work;
            if slack < self.minimum_lead + self.part_of_period(0.25) {
                self.note_miss(slack);
            }
            self.scheduled[index] = Scheduled::default();
        }
    }
    /// An image missed its refresh with this much left once it was through the GPU.
    fn note_miss(&mut self, slack: i64) {
        self.misses += 1;
        self.on_time_streak = 0;
        let raised = slack + self.part_of_period(0.125);
        self.minimum_lead = self.minimum_lead.max(raised).min(self.part_of_period(2.5));
    }

    /// What the time an image was shown at says about the lead that images need.
    fn learn_from(&mut self, image: &Scheduled, time: i64, margin: Option<i64>) {
        if self.overloaded {
            // Images are not given slots.
            return;
        }
        let half_period = self.part_of_period(0.5);
        let late = time - image.target > half_period;
        let held_up = self.previous_scheduled_display > image.target - half_period;
        let slack = image.lead - image.work;
        // Handed over in time by the current estimate and still shown a refresh late: the display needs images earlier than
        // estimated. Where the display says the image was ready in time, its lateness is not for want of lead.
        let missed =
            late && !held_up && slack < self.minimum_lead + half_period && margin.is_none_or(|margin| margin < 0);
        if missed {
            self.note_miss(slack);
        } else if !late && margin.is_none() {
            self.on_time_streak += 1;
            if self.on_time_streak >= LOWER_LEAD_AFTER {
                // What made the display need its images earlier may be over.
                self.on_time_streak = 0;
                self.minimum_lead =
                    (self.minimum_lead - self.part_of_period(1.0 / 32.0)).max(self.first_minimum_lead());
            }
        }

        let mut total_need = None;
        if let Some(margin) = margin {
            // The display says how early the image was ready. With when it was handed over and how long it took to be
            // queued, that is what the display needed for it once it was queued. The largest of the recent ones is what the
            // lead goes by: up at once, down over a few seconds.
            let needed_in_all = time - (image.target - image.lead) - margin;
            let needed = needed_in_all - image.work;
            self.minimum_lead = if needed > self.minimum_lead {
                needed.min(self.part_of_period(2.5))
            } else {
                (self.minimum_lead - (self.minimum_lead - needed) / 256).max(self.part_of_period(0.125))
            };
            self.ready.push(margin);

            // The low latency mode takes the GPU and the display together, without the waits for a display image.
            let handed_over = &self.handed_over[image.present as usize % REMEMBERED];
            let waited = if handed_over.present == image.present { handed_over.waited } else { 0 };
            total_need = Some(needed_in_all - waited);
        }
        if let Some(policy) = &mut self.low_latency {
            policy.note_displayed(total_need, missed);
        }
    }

    /// The time between two images, and the refreshes of the display it is locked to.
    fn locked_step(&self) -> f64 {
        // One emulated VBlank per refresh, or per whole number of refreshes on a faster display.
        (self.image_period / self.period).round().max(1.0) * self.period
    }
    fn goes_by_reports(&self) -> bool {
        self.ready.count >= REPORTS_TO_GO_BY
    }
    /// What an image needs from hand-over to its refresh: its time with the GPU, and what the display needs after that.
    fn lead(&self, step: f64) -> Lead {
        // Where the display reports how early images were ready, the minimum is measured and the aim is that much plus a
        // little; elsewhere it is an estimate with a margin on top.
        let by_reports = self.goes_by_reports();
        if let Some(policy) = &self.low_latency {
            let lead = policy.targets(self.period, step, by_reports, (self.minimum_lead, self.work_allowance));
            return Lead {
                wanted: lead.wanted_lead_ns,
                needed: lead.needed_lead_ns,
                most_queued_ahead: lead.most_queued_ahead_ns,
                max_correction: lead.max_correction,
                max_catch_up: lead.max_catch_up,
                correction_gain: lead.correction_gain,
            };
        }
        let (extra, slack) = if by_reports { (READY_TARGET, SLIP_SLACK) } else { (self.margin, 0) };
        // No more than a few images' time: with more images queued ahead than that, the display has none free for the next
        // frame and the GPU waits for the one it draws into, all of which looks like images that need still more lead. One
        // that needs more than this is late, and images that keep being late are shown as they come.
        let wanted = (self.minimum_lead + self.work_allowance + extra).min((MOST_LEAD * step) as i64);
        Lead {
            wanted,
            needed: wanted - extra - slack,
            most_queued_ahead: (MOST_QUEUED_AHEAD * step) as i64,
            max_correction: MAX_CORRECTION,
            max_catch_up: MAX_CATCH_UP,
            correction_gain: CORRECTION_GAIN,
        }
    }

    /// `None` is as soon as possible.
    fn schedule(&mut self, present: u32, vblank: u64, handed_over: i64) -> Option<i64> {
        if !self.can_schedule || self.last_display.is_none() || handed_over - self.last_report > STALE_AFTER {
            self.reset();
            return None;
        }
        self.handed_over[present as usize % REMEMBERED] =
            HandedOver { present, time: handed_over, waited_before: self.image_wait_up_to(handed_over), waited: 0 };

        let locked_step = self.locked_step();
        self.locked =
            (self.image_period / locked_step - 1.0).abs() < MAX_RATE_DIFFERENCE && !Experiment::NoDisplayRateLock.on();
        let step = if self.locked { locked_step } else { self.image_period };

        // Images are not handed over evenly. The one that comes latest of the recent ones is to have the minimum lead and a
        // margin. The margin shrinks slowly while that holds.
        let margin_floor = self.part_of_period(0.25);
        self.margin = (self.margin - (self.margin - margin_floor) / 512).max(margin_floor);
        let lead = self.lead(step);

        let slot = self.find_slot(vblank, handed_over, step, &lead);
        let time = self.time_to_ask_for(&slot, handed_over, step);
        self.note_lead(present, handed_over, time, &slot);
        if !self.overloaded {
            // Until it is known how long this one took, the allowance stands for it.
            self.scheduled[self.next_scheduled] =
                Scheduled { present, target: slot.target, lead: slot.target - handed_over, work: self.work_allowance };
            self.next_scheduled = (self.next_scheduled + 1) % REMEMBERED;
        }
        self.speed_scale =
            if self.locked { self.image_period / locked_step * (1.0 + self.correction(&lead)) } else { 1.0 };
        self.gives_times = !self.overloaded;

        if Experiment::NoPresentTimes.on() {
            return None;
        }
        self.last_time_given = time;
        Some(time)
    }

    /// The slot of an image, from the one before it.
    fn find_slot(&mut self, vblank: u64, handed_over: i64, step: f64, lead: &Lead) -> Slot {
        let next = self.reference.filter(|&(last, _)| vblank > last && vblank - last <= MAX_VBLANK_GAP);
        let next = next.map(|(last, target)| target + ((vblank - last) as f64 * step).round() as i64);
        // Far too early: the emulation ran ahead, as after a change of speed. Or more is queued ahead than a burst leaves, by
        // what the display reports (see `note_lead`): either way the slots start anew from what an image needs.
        let queued_far_ahead = !self.overloaded
            && self.leads.count >= self.needs.values.len()
            && self.lowest_lead() - lead.wanted > lead.most_queued_ahead;
        let next =
            next.filter(|target| !queued_far_ahead && target - handed_over <= lead.needed + self.part_of_period(4.0));

        let mut missed = None;
        let mut target = match next {
            None => {
                self.leads.clear();
                self.first_slot(handed_over + lead.wanted)
            }
            Some(target) => {
                let target = if self.locked { self.nearest_refresh(target) } else { target };
                if target - handed_over >= lead.needed {
                    target
                } else {
                    // Too late for its refresh. It gets the first one it can make, and the images after it keep their
                    // distance to it; the speed then brings the lead back down slowly.
                    self.slips += 1;
                    if !self.overloaded {
                        self.margin = (self.margin + self.part_of_period(0.25) / 2).min(self.part_of_period(0.5));
                        if let Some(policy) = &mut self.low_latency {
                            policy.note_slip();
                        }
                    }
                    missed = Some(target);
                    self.first_slot(handed_over + lead.needed)
                }
            }
        };

        // When images keep coming late, something cannot keep up: the emulation, or the GPU, which makes the display wait for
        // each image. Times would only hold the images back further.
        let late = if missed.is_some() { 1.0 } else { 0.0 };
        self.late_rate += (late - self.late_rate) / 32.0;
        if !self.overloaded && self.late_rate > OVERLOAD_ENTER {
            self.overloaded = true;
            self.margin = self.part_of_period(0.25);
        } else if self.overloaded && self.late_rate < OVERLOAD_LEAVE {
            self.overloaded = false;
            // The slots went on by the VBlanks' numbers meanwhile and nothing kept the images to them: they start anew from
            // what an image needs.
            target = self.first_slot(handed_over + lead.wanted);
            self.leads.clear();
        }
        self.reference = Some((vblank, target));
        Slot { target, missed }
    }
    fn first_slot(&self, time: i64) -> i64 {
        if self.locked { self.refresh_at_or_after(time) } else { time }
    }

    fn time_to_ask_for(&self, slot: &Slot, handed_over: i64, step: f64) -> i64 {
        let time = if self.overloaded {
            // There is no slot to keep, so the image is to be shown as soon as it can be. It is given a time all the same:
            // the display goes on using the last time it was given, and an image whose time is long past is skipped as soon
            // as another waits behind it, which with a busy GPU is always. The time is when the image can be on display,
            // going by how long after their hand-over the last few could have been: the least of those, so that none waits
            // that need not, and no less, or an image that comes right behind another is due at the refresh the other gets
            // ready for and takes its place. (Going by when the last few were shown instead, each time would follow from the
            // times given before it and never get sooner: with a few uneven hand-overs the images end up queued a quarter of
            // a second ahead, the display has no image free, and the emulation runs at the pace of its own queue.)
            handed_over + self.needs.lowest().unwrap_or(self.minimum_lead + self.nominal_period)
        } else {
            // The display shows an image at the first refresh after the time asked for: ask for the middle of the refresh
            // period before, which leaves half a period of error either way.
            slot.target - self.part_of_period(0.5)
        };
        // No two images for the same refresh: an image is given a time a refresh after the last one's at the least, which
        // shows every image of a burst, and every image of a GPU that cannot keep up. Not where finished images are queued
        // ahead, which is where every one of the last few the display reported had been ready for longer than an image takes
        // to come: behind those, this image would hold up all that follow by as much for as long as one comes every refresh.
        // It is given the time it needs, and the display, which shows the last of the images that are due at a refresh, lets
        // go of what was queued in between.
        let shortest_wait = self.waits.lowest().filter(|_| self.waits.is_full()).unwrap_or(0);
        let finished_images_queued = shortest_wait > (LONG_READY * step) as i64;
        if finished_images_queued { time } else { time.max(self.last_time_given + self.part_of_period(1.0)) }
    }

    /// How long before it is shown the image comes is what the speed goes by, and that is not always how long before the
    /// refresh it is asked for. The display shows one image a refresh, in the order they were queued: this one no sooner than
    /// as many refreshes after the last one it reported as images were handed over since. Where an image missed its refresh,
    /// all those behind it are a refresh late like it for as long as one comes every refresh. That is lead like any other,
    /// for the speed to work off, and not a delay nothing knows of. (It is only measured so: the time an image is asked for
    /// never follows from when others were shown, see `time_to_ask_for`.)
    fn note_lead(&mut self, present: u32, handed_over: i64, time: i64, slot: &Slot) {
        let half_period = self.part_of_period(0.5);
        let mut queue_end = 0;
        if let Some((last, shown_at)) = self.last_shown {
            let images_since = present.wrapping_sub(last);
            if (1..=REMEMBERED as u32).contains(&images_since) {
                queue_end = shown_at + (f64::from(images_since) * self.period).round() as i64;
                if self.locked {
                    // Every report of the display moves the refreshes reckoned from it by a little: a time of the reckoning
                    // before is the nearest refresh of this one.
                    queue_end = self.nearest_refresh(queue_end);
                }
            }
        }
        // A refresh less than a quarter of a refresh short of that one is that one.
        let quarter = self.part_of_period(0.25);
        let no_sooner = |refresh: i64| if refresh < queue_end - quarter { queue_end } else { refresh };
        // The refresh it is asked for is the first one at or after its time.
        let asked_for = time + half_period;
        let shown_at = no_sooner(if self.locked { self.nearest_refresh(asked_for) } else { asked_for });
        if let Some(missed) = slot.missed {
            // The earlier images would have had that much more lead as well.
            let more = (shown_at - no_sooner(missed)).max(0);
            self.leads.values.iter_mut().for_each(|lead| *lead += more);
        }
        self.leads.push(shown_at - handed_over);
    }
    fn lowest_lead(&self) -> i64 {
        self.leads.lowest().unwrap_or(0)
    }

    /// Change of the emulation's speed that brings the lead to where it should be.
    fn correction(&self, lead: &Lead) -> f64 {
        if self.overloaded {
            return 0.0;
        }
        // Handing over earlier than needed: slow down, so that the next images come later.
        let error = (self.lowest_lead() - lead.wanted) as f64;
        // More of it while the lead is far off, as after a load: that is images queued ahead, which only a slower emulation
        // works off.
        let far_off = if self.low_latency.is_some() { self.period * 0.5 } else { self.period };
        let limit = if error.abs() > far_off { lead.max_catch_up } else { lead.max_correction };
        (-error * lead.correction_gain).clamp(-limit, limit)
    }

    fn status(&self) -> PacerStatus {
        let ms = |time: i64| time as f64 / MS as f64;
        let step = if self.locked && self.period > 0.0 { self.locked_step() } else { self.image_period };
        PacerStatus {
            active: self.reference.is_some(),
            locked: self.locked,
            overloaded: self.overloaded,
            speed: self.speed_scale,
            period_ms: self.period / MS as f64,
            lead_ms: ms(self.lowest_lead()),
            target_ms: ms(self.lead(step).wanted),
            minimum_ms: ms(self.minimum_lead + self.work_allowance),
            work_ms: ms(self.work_allowance),
            ready_ms: ms(self.ready.lowest().unwrap_or(0)),
            slips: self.slips,
            misses: self.misses,
        }
    }
}

/// Where an image goes on the display.
struct Slot {
    target: i64,
    /// The one it came too late for, if it did.
    missed: Option<i64>,
}
