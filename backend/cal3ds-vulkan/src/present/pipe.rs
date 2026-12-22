// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-present`: what the threads of a window hand each other.
//!
//! Three threads work on a frame. The one that decodes the commands of the game asks for something to draw into
//! ([`Pipe::acquire`]), the worker of the scheduler hands it over once the drawing is submitted ([`Pipe::hand_over`]), and
//! the present thread shows it and gets the next images. Nothing here calls Vulkan.

use super::surface::Surface;
use ash::vk;
use cal3ds_common::logging::Experiment;
use cal3ds_video::frame_output::FramePacer;
use parking_lot::{Condvar, Mutex, MutexGuard};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Images at hand to be drawn into, being drawn into or on their way to the display, at the most: handing one over takes
/// until the display has taken the one before, and what is to be drawn next is not to wait for that. The display keeps as
/// many as the swapchain must have.
pub(super) const IMAGES_AHEAD: u32 = 3;
/// Frames that stand for images not yet at hand: more than the emulation gets ahead of the render thread by.
const LATE_FRAMES: u32 = 4;

/// An image that a frame is drawn into: one of the swapchain, or one of our own that is copied into it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Picture {
    pub image: vk::Image,
    pub view: vk::ImageView,
    pub framebuffer: vk::Framebuffer,
    pub(crate) index: usize,
    pub(crate) extent: vk::Extent2D,
    /// Signalled by what draws into it.
    pub(crate) render_ready: vk::Semaphore,
    /// Of an image of the swapchain: signalled when the display is done with it, waited for by what draws into it.
    pub(crate) image_acquired: Option<vk::Semaphore>,
    /// Which of the semaphores for that it is.
    pub(crate) acquire_slot: usize,
    /// Of an image of our own: for the copy, and signalled when that is done.
    pub(crate) commands: vk::CommandBuffer,
    pub(crate) present_done: vk::Fence,
}

/// The picture of a frame. Nobody knows it before the render thread comes to the commands of that frame, if the display
/// had none free when the frame was begun.
#[derive(Clone, Debug, Default)]
pub struct Target(Arc<Mutex<Option<Picture>>>);
impl Target {
    pub(super) fn of(picture: Picture) -> Self {
        Self(Arc::new(Mutex::new(Some(picture))))
    }
    /// Asked by recorded commands, when they are carried out. `None`: there was no picture to be had, and nothing is drawn.
    pub fn get(&self) -> Option<Picture> {
        *self.0.lock()
    }
}

/// What goes along with a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    /// Frame of the game that the picture belongs to, and when the emulation handed it over.
    pub game_frame: u32,
    pub submitted: Instant,
    /// Names the picture in what the display reports. 0 for none.
    pub present_id: u32,
    /// When it should be displayed, in nanoseconds of the monotonic clock. 0 for at once.
    pub desired_ns: u64,
    /// The submission that draws it.
    pub tick: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Queued {
    pub picture: Picture,
    pub stamp: Stamp,
}

/// What a picture of the swapchain is like, for a frame that stands for one that is not there yet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Shape {
    pub extent: vk::Extent2D,
    pub pre_rotation: u32,
}

/// Something to draw into.
#[derive(Debug)]
pub(super) struct Taken {
    pub target: Target,
    pub shape: Shape,
    /// It has no picture yet: [`Pipe::bind_late`] has to be called on the render thread, before what draws into it. The
    /// number is that of the images it was made like.
    pub late: Option<u32>,
}

#[derive(Default)]
pub(super) struct State {
    free: VecDeque<Picture>,
    queued: VecDeque<Queued>,
    /// A frame was asked for.
    wants_images: bool,
    /// One is being waited for.
    waits_for_image: bool,
    /// Pictures acquired and not presented, and those of them that are being drawn into.
    held: u32,
    drawn_into: u32,
    showing: bool,
    /// There is no swapchain to get any from.
    pub lost: bool,
    /// The window is going away.
    closing: bool,
    late_in_use: u32,
    /// Of those, the ones that wait for their picture.
    late_unbound: u32,
    /// One of them waits for it on the render thread, and the display had none free when it was last asked while the GPU
    /// was free for one.
    late_waits: bool,
    display_has_none: bool,
    /// Counts whenever the images are made anew.
    generation: u32,
    /// Kept apart from the images, which the present thread makes anew without this lock.
    shape: Shape,
    shape_valid: bool,

    /// The present thread is to give up the surface it has. It takes this back when it has done so.
    pub detach: bool,
    /// The one it had was lost without that. The same window can be given again then.
    pub surface_gone: bool,
    /// It is to take this one.
    pub next: Option<Surface>,
}
impl State {
    /// Whether someone has given the window another surface, or takes it away.
    pub fn window_changed(&self) -> bool {
        self.detach || self.next.is_some()
    }
    /// Whoever draws waits for a picture, and there is no frame on its way.
    fn starves(&self) -> bool {
        self.waits_for_image && self.drawn_into == 0
    }
    /// A frame was taken and not handed over yet.
    fn in_use(&self) -> bool {
        self.drawn_into != 0 || self.late_in_use != 0
    }
}

/// What the present thread is to do next.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Job {
    Stop,
    /// See [`State::window_changed`].
    Window,
    Show(Queued),
    /// Get one more image. With `true` there is nothing else to do meanwhile.
    Acquire(bool),
    /// The wait is over and nothing is wanted.
    Nothing,
}

pub(super) struct Pipe {
    /// Frames are drawn into images of the swapchain.
    pub direct: bool,
    /// The window whose images are paced and followed by the hitch tracker.
    pub main: bool,
    pub pacer: FramePacer,
    state: Mutex<State>,
    /// For who draws: pictures that came free.
    free: Condvar,
    /// For who shows, and for who waits for that.
    changed: Condvar,
    late_count: AtomicU32,
    late_wait_ns: AtomicU64,
}

impl Pipe {
    pub fn new(direct: bool, main: bool) -> Self {
        Self {
            direct,
            main,
            pacer: FramePacer::new(),
            state: Default::default(),
            free: Condvar::new(),
            changed: Condvar::new(),
            late_count: AtomicU32::new(0),
            late_wait_ns: AtomicU64::new(0),
        }
    }

    // Who draws.

    /// Blocks while every picture is in use. `None` if nothing can be shown now.
    pub fn acquire(&self) -> Option<Taken> {
        let mut state = self.state.lock();
        if self.direct {
            // Once one frame has its picture coming, those after it queue up behind it.
            let late = !state.lost
                && state.shape_valid
                && (state.free.is_empty() || state.late_unbound != 0 || Experiment::AlwaysLateImage.on());
            if late {
                return self.stand_in(state);
            }
        }
        if !state.wants_images || state.free.is_empty() {
            state.wants_images = true;
            state.waits_for_image = state.free.is_empty();
            self.changed.notify_all();
        }
        self.free.wait_while(&mut state, |state| state.free.is_empty() && !state.lost && !state.closing);
        state.waits_for_image = false;
        let picture = state.free.pop_front()?;
        state.drawn_into += 1;
        Some(Taken { target: Target::of(picture), shape: state.shape, late: None })
    }
    /// A frame for the next picture that will be there. The one who decodes the commands of the game goes on meanwhile: on a
    /// slow GPU, where the images of the display come free late, it used to wait here for most of a frame with its own work
    /// still to do.
    fn stand_in(&self, mut state: MutexGuard<'_, State>) -> Option<Taken> {
        if !state.wants_images {
            state.wants_images = true;
            self.changed.notify_all();
        }
        // All of them under way: the render thread is that far behind. Waited for.
        self.free.wait_while(&mut state, |state| state.late_in_use == LATE_FRAMES && !state.closing);
        if state.closing {
            return None;
        }
        state.late_in_use += 1;
        state.late_unbound += 1;
        Some(Taken { target: Target::default(), shape: state.shape, late: Some(state.generation) })
    }

    // The render thread.

    /// Waits for a picture and has the frame stand for it.
    pub fn bind_late(&self, target: &Target, generation: u32) {
        let start = Instant::now();
        let mut state = self.state.lock();
        if state.free.is_empty() {
            state.waits_for_image = true;
            self.changed.notify_all();
            state.late_waits = true;
            self.update_image_wait(&state);
        }
        self.free.wait_while(&mut state, |state| state.free.is_empty() && !state.lost && !state.closing);
        if std::mem::take(&mut state.late_waits) {
            self.update_image_wait(&state);
        }
        state.waits_for_image = false;
        state.late_unbound -= 1;
        // Images made anew since may be of another size than what is drawn for this one.
        if state.lost || state.closing || generation != state.generation {
            return;
        }
        let Some(picture) = state.free.pop_front() else { return };
        state.drawn_into += 1;
        drop(state);
        *target.0.lock() = Some(picture);
        self.late_count.fetch_add(1, Relaxed);
        self.late_wait_ns.fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
    }
    /// The frame is submitted: on to the display.
    pub fn hand_over(&self, target: &Target, late: bool, stamp: Stamp) {
        let picture = target.get();
        let mut state = self.state.lock();
        if late {
            state.late_in_use -= 1;
            self.free.notify_all();
        }
        if let Some(picture) = picture {
            state.queued.push_back(Queued { picture, stamp });
            state.drawn_into -= 1;
        }
        // Also without one: the end of the window waits for the last frame.
        self.changed.notify_all();
    }

    // The present thread.

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock()
    }
    pub fn notify(&self) {
        self.changed.notify_all();
        self.free.notify_all();
    }
    pub fn is_closing(&self) -> bool {
        self.state.lock().closing
    }
    /// Waits for `changed` until `done` or the window goes away, which gives `None`.
    pub fn wait_until(&self, mut done: impl FnMut(&State) -> bool) -> Option<MutexGuard<'_, State>> {
        let mut state = self.state.lock();
        self.changed.wait_while(&mut state, |state| !state.closing && !done(state));
        (!state.closing).then_some(state)
    }
    /// Waits for the window to change, but not for long.
    pub fn pause(&self, time: Duration) {
        let mut state = self.state.lock();
        self.changed.wait_while_for(&mut state, |state| !state.closing && !state.window_changed(), time);
    }

    /// `pause`: how long the display is not to be asked for an image. Zero waits until one is wanted.
    pub fn next_job(&self, pause: Duration) -> Job {
        let urgent = |state: &State| state.closing || state.window_changed() || !state.queued.is_empty();
        let wants_image = |state: &State| self.direct && state.wants_images && state.held < IMAGES_AHEAD;
        let mut state = self.state.lock();
        if pause.is_zero() {
            self.changed.wait_while(&mut state, |state| !urgent(state) && !wants_image(state));
        } else {
            self.changed.wait_while_for(&mut state, |state| !urgent(state) && !state.starves(), pause);
        }
        if state.closing {
            Job::Stop
        } else if state.window_changed() {
            Job::Window
        } else if let Some(queued) = state.queued.pop_front() {
            state.showing = true;
            Job::Show(queued)
        } else if wants_image(&state) {
            Job::Acquire(state.starves())
        } else {
            Job::Nothing
        }
    }
    /// The picture was given to the display, or dropped. An image of our own is free again.
    pub fn shown(&self, picture: Picture) {
        let mut state = self.state.lock();
        state.showing = false;
        if self.direct {
            state.held -= 1;
        } else {
            state.free.push_back(picture);
        }
        drop(state);
        self.notify();
    }
    /// One more picture to draw into.
    pub fn add_free(&self, picture: Picture) {
        let mut state = self.state.lock();
        state.free.push_back(picture);
        state.held += 1;
        drop(state);
        // All of them: the thread that decodes, waiting for a picture or for a stand-in, and the render thread waiting to
        // bind one, wait on this with different conditions.
        self.free.notify_all();
    }
    /// Whether the display had no image free when it was asked, with the GPU free for one.
    pub fn set_display_has_none(&self, none: bool) {
        let mut state = self.state.lock();
        state.display_has_none = none;
        self.update_image_wait(&state);
    }
    /// A frame that waits for its picture while the GPU is free for one waits for the display, which has none free when the
    /// images it has are queued ahead of their times. The pacer is told: that wait is not what a frame takes to be rendered,
    /// and asking for more lead on its account would queue the images further ahead still.
    fn update_image_wait(&self, state: &State) {
        if !self.main {
            return;
        }
        if state.late_waits && state.display_has_none {
            self.pacer.begin_image_wait(Instant::now());
        } else {
            self.pacer.end_image_wait(Instant::now());
        }
    }

    /// The images of the swapchain are going away, and what was drawn into them is not shown any more. Whoever draws into one
    /// gets to its end first. `false` if the window goes away.
    pub fn retire_images(&self, lost: bool) -> bool {
        if lost {
            self.state.lock().lost = true;
            self.free.notify_all();
        }
        if !self.direct {
            return !self.is_closing();
        }
        let Some(mut state) = self.wait_until(|state| state.drawn_into == 0) else { return false };
        state.free.clear();
        state.queued.clear();
        state.held = 0;
        // No stand-in is made for images that are going away.
        state.shape_valid = false;
        drop(state);
        self.changed.notify_all();
        true
    }
    /// There are new ones. A frame that stands for one of those there were does not get one of these.
    pub fn renew_images(&self, shape: Shape) {
        let mut state = self.state.lock();
        state.generation = state.generation.wrapping_add(1);
        state.shape = shape;
        state.shape_valid = true;
    }

    // The owner of the window.

    /// Until every frame is on the display. The caller has none in hand. Nothing gets there while there is no surface.
    pub fn wait_idle(&self) {
        let mut state = self.state.lock();
        self.changed.wait_while(&mut state, |state| {
            (!state.queued.is_empty() || state.showing || state.in_use()) && !state.lost && !state.closing
        });
    }
    /// Lets go of everyone who waits.
    pub fn close(&self) {
        self.state.lock().closing = true;
        self.notify();
    }
    /// After [`Self::close`]: waits for the render thread to be through with every frame, so that what they are drawn into can
    /// go. That takes as long as it takes, as when a driver compiles shaders for seconds. `forgotten`: a frame was taken and
    /// never presented, which would hold this up for ever.
    pub fn wait_until_unused(&self, forgotten: bool) {
        let mut state = self.state.lock();
        if forgotten {
            log::error!(target: "Render.Vulkan", "A window goes away with a frame that was never presented");
            self.changed.wait_while_for(&mut state, |state| state.in_use(), Duration::from_secs(2));
        } else {
            self.changed.wait_while(&mut state, |state| state.in_use());
        }
    }
    /// Frames whose picture was waited for on the render thread, and for how long in all, since the last call.
    pub fn take_late(&self) -> (u32, Duration) {
        (self.late_count.swap(0, Relaxed), Duration::from_nanos(self.late_wait_ns.swap(0, Relaxed)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::{sleep, spawn};

    const SOON: Duration = Duration::from_millis(30);
    fn picture(index: usize) -> Picture {
        Picture { index, ..Default::default() }
    }
    fn stamp(present_id: u32) -> Stamp {
        Stamp { game_frame: 0, submitted: Instant::now(), present_id, desired_ns: 0, tick: 0 }
    }
    fn shape(width: u32) -> Shape {
        Shape { extent: vk::Extent2D { width, height: 1 }, pre_rotation: 0 }
    }
    fn direct() -> Arc<Pipe> {
        let pipe = Pipe::new(true, true);
        pipe.renew_images(shape(1));
        Arc::new(pipe)
    }
    fn shown_index(job: Job) -> usize {
        let Job::Show(queued) = job else { panic!("{job:?}") };
        queued.picture.index
    }

    #[test]
    fn copies_go_round() {
        let pipe = Arc::new(Pipe::new(false, true));
        (0..2).for_each(|index| pipe.add_free(picture(index)));
        for id in 1..3 {
            let taken = pipe.acquire().unwrap();
            assert_eq!(taken.late, None);
            pipe.hand_over(&taken.target, false, stamp(id));
        }
        // Both are on their way: the next one waits until one of them is through.
        let waiting = spawn({
            let pipe = pipe.clone();
            move || pipe.acquire().unwrap().target.get().unwrap().index
        });
        sleep(SOON);
        assert!(!waiting.is_finished());
        assert_eq!(shown_index(pipe.next_job(Duration::ZERO)), 0);
        pipe.shown(picture(0));
        assert_eq!(waiting.join().unwrap(), 0);
        assert_eq!(shown_index(pipe.next_job(Duration::ZERO)), 1);
    }
    #[test]
    fn a_frame_begins_before_its_image_is_there() {
        let pipe = direct();
        let first = pipe.acquire().unwrap();
        assert_eq!((first.target.get(), first.shape), (None, shape(1)));
        pipe.add_free(picture(7));
        // The one before has none yet, so this one does not take it away.
        let second = pipe.acquire().unwrap();
        assert!(second.late.is_some());
        pipe.bind_late(&first.target, first.late.unwrap());
        assert_eq!(first.target.get(), Some(picture(7)));

        let binding = spawn({
            let (pipe, target) = (pipe.clone(), second.target.clone());
            move || pipe.bind_late(&target, second.late.unwrap())
        });
        while !pipe.state().late_waits {
            std::thread::yield_now();
        }
        sleep(SOON);
        // A frame is on its way, so the display is not waited for in earnest.
        assert_eq!(pipe.next_job(Duration::ZERO), Job::Acquire(false));
        pipe.hand_over(&first.target, true, stamp(1));
        assert_eq!(shown_index(pipe.next_job(Duration::from_secs(9))), 7);
        pipe.shown(picture(7));
        assert_eq!(pipe.next_job(Duration::ZERO), Job::Acquire(true));
        pipe.add_free(picture(8));
        binding.join().unwrap();
        assert_eq!(second.target.get(), Some(picture(8)));
        let (count, waited) = pipe.take_late();
        assert_eq!((count, pipe.take_late().0), (2, 0));
        assert!(waited >= SOON / 2, "{waited:?}");
    }
    #[test]
    fn no_more_than_so_many_images_and_late_frames() {
        let pipe = direct();
        let taken: Vec<_> = (0..LATE_FRAMES).map(|_| pipe.acquire().unwrap()).collect();
        let more = spawn({
            let pipe = pipe.clone();
            move || pipe.acquire().is_some()
        });
        for index in 0..IMAGES_AHEAD as usize {
            assert!(matches!(pipe.next_job(Duration::ZERO), Job::Acquire(_)));
            pipe.add_free(picture(index));
        }
        assert_eq!(pipe.next_job(SOON), Job::Nothing);
        assert!(!more.is_finished());
        pipe.bind_late(&taken[0].target, taken[0].late.unwrap());
        pipe.hand_over(&taken[0].target, true, stamp(1));
        assert!(more.join().unwrap());
    }
    #[test]
    fn a_late_frame_does_not_get_an_image_of_another_size() {
        let pipe = direct();
        let old = pipe.acquire().unwrap();
        assert!(pipe.retire_images(false));
        pipe.renew_images(shape(2));
        pipe.add_free(picture(1));
        pipe.bind_late(&old.target, old.late.unwrap());
        assert_eq!(old.target.get(), None);
        pipe.hand_over(&old.target, true, stamp(1));
        // It was not lost, and nothing is on its way.
        assert_eq!(pipe.acquire().unwrap().target.get(), Some(picture(1)));
    }
    #[test]
    fn images_are_retired_when_nobody_draws_into_them() {
        let pipe = direct();
        pipe.add_free(picture(0));
        let taken = pipe.acquire().unwrap();
        let retired = spawn({
            let pipe = pipe.clone();
            move || pipe.retire_images(true)
        });
        sleep(SOON);
        assert!(!retired.is_finished());
        pipe.hand_over(&taken.target, false, stamp(1));
        assert!(retired.join().unwrap());
        assert!(pipe.acquire().is_none(), "there is nothing to draw into");
        pipe.wait_idle();
    }
    #[test]
    fn the_end_wakes_everyone() {
        let pipe = direct();
        let taken = pipe.acquire().unwrap();
        let binding = spawn({
            let (pipe, target) = (pipe.clone(), taken.target.clone());
            move || {
                pipe.bind_late(&target, taken.late.unwrap());
                sleep(SOON);
                pipe.hand_over(&target, true, stamp(1));
            }
        });
        let surface = spawn({
            let pipe = pipe.clone();
            move || pipe.wait_until(State::window_changed).is_none()
        });
        sleep(SOON);
        pipe.close();
        pipe.wait_until_unused(false);
        assert!(binding.is_finished() || taken_is_over(&pipe));
        assert!(surface.join().unwrap());
        assert_eq!(pipe.next_job(Duration::ZERO), Job::Stop);
        binding.join().unwrap();
    }
    #[test]
    fn the_end_waits_for_a_slow_render_thread() {
        let pipe = direct();
        pipe.add_free(picture(0));
        let taken = pipe.acquire().unwrap();
        pipe.close();
        let end = spawn({
            let pipe = pipe.clone();
            move || pipe.wait_until_unused(false)
        });
        // Longer than a frame that was forgotten is waited for.
        sleep(Duration::from_millis(2300));
        assert!(!end.is_finished(), "what the frame is drawn into would go under its hands");
        pipe.hand_over(&taken.target, false, stamp(1));
        end.join().unwrap();
    }
    fn taken_is_over(pipe: &Pipe) -> bool {
        !pipe.state().in_use()
    }
    #[test]
    fn the_window_goes_before_frames() {
        let pipe = direct();
        pipe.add_free(picture(0));
        let taken = pipe.acquire().unwrap();
        pipe.hand_over(&taken.target, false, stamp(1));
        pipe.state().detach = true;
        assert_eq!(pipe.next_job(Duration::ZERO), Job::Window);
        pipe.state().detach = false;
        assert_eq!(shown_index(pipe.next_job(Duration::ZERO)), 0);
    }
}
