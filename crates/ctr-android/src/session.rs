//! What the UI thread asks of the running game without waiting for the frame being made, and how a game ends.
//!
//! The game thread holds `state()` for a whole frame. So the UI thread leaves its wishes in `SHARED`, which the game
//! thread takes at the start of each `turn` (a frame, or a look around while paused), and reads there what the game
//! thread last published. Only taking a surface away waits for the frame: Android frees it once that call returns.
//!
//! A game that is played with emulation (`emulated`) has none of this but the surfaces that wait and the message of its
//! end: the calls for the game go to it from here.

use crate::{android_window, emulated, input, state, SessionHolder};
use ctr_runtime::{CtrInputState, KeyboardPrompt, NativeTitleSession, RuntimeStats};
use parking_lot::Mutex;
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use zakuro_core::FrameOutcome;

/// What `nativeStepFrame` and `nativeIdle` return when the game is over, for a reason `take_ended` has. Otherwise
/// they return 0, or the generation of a bottom surface that was given up on.
pub(crate) const ENDED: i32 = -1;

/// A reference to an `ANativeWindow`. Dropped only once no Vulkan surface uses the window any more.
pub(crate) struct Window {
    pub ptr: *mut c_void,
    pub width: u32,
    pub height: u32,
}

// SAFETY: ANativeWindow is reference counted and usable from any thread
unsafe impl Send for Window {}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: the reference is ours
        unsafe { android_window::release(self.ptr) };
    }
}

/// The surfaces given for the top (0) and the bottom screen (1) that the game thread has not taken yet. Every
/// SurfaceView has a generation, higher than those before it, so what comes late from a replaced one does nothing
/// to its successor.
struct Surfaces<W> {
    newest: [i32; 2],
    waiting: [Option<(i32, W)>; 2],
}

impl<W> Surfaces<W> {
    fn attach(&mut self, slot: usize, generation: i32, window: W) {
        if generation >= self.newest[slot] {
            self.newest[slot] = generation;
            self.waiting[slot] = Some((generation, window));
        }
    }

    fn detach(&mut self, slot: usize, generation: i32) {
        self.waiting[slot].take_if(|(waiting, _)| *waiting == generation);
    }
}

type Command = Box<dyn FnOnce(&mut NativeTitleSession) + Send>;

struct Shared {
    surfaces: Surfaces<Window>,
    commands: Vec<Command>,
    stats: Option<RuntimeStats>,
    published: Option<Instant>,
    keyboard: Option<KeyboardPrompt>,
    ended: Option<String>,
}

/// Never held while waiting for `state()`: the game thread takes it with `state()` held.
static SHARED: LazyLock<Mutex<Shared>> = LazyLock::new(|| {
    Mutex::new(Shared {
        surfaces: Surfaces { newest: [0; 2], waiting: [None, None] },
        commands: Vec::new(),
        stats: None,
        published: None,
        keyboard: None,
        ended: None,
    })
});

/// Has the game thread do this before its next frame, or as soon as it looks while paused.
pub(crate) fn post(command: impl FnOnce(&mut NativeTitleSession) + Send + 'static) {
    // there is nobody who would take it
    if emulated::playing().is_none() {
        SHARED.lock().commands.push(Box::new(command));
    }
}

/// Waits for the frame that runs, since the player is told whether the game takes the text. False when it does not.
pub(crate) fn answer_keyboard(text: &str, button: usize) -> bool {
    if let Some(game) = emulated::playing() {
        return game.answer_keyboard(text, button);
    }
    let mut holder = state().lock();
    let Some(session) = holder.session.as_mut() else { return true };
    let taken = caught(|| Ok(session.answer_keyboard(text, button))).unwrap_or(true);
    if taken {
        SHARED.lock().keyboard = None;
        crate::input::see_keyboard(false);
    }
    taken
}

pub(crate) fn stats_json() -> String {
    if let Some(game) = emulated::playing() {
        return game.stats_json();
    }
    SHARED.lock().stats.as_ref().and_then(|stats| serde_json::to_string(stats).ok()).unwrap_or_else(|| "{}".to_owned())
}

pub(crate) fn keyboard_json() -> String {
    if let Some(game) = emulated::playing() {
        return game.keyboard_json();
    }
    SHARED.lock().keyboard.as_ref().and_then(|prompt| serde_json::to_string(prompt).ok()).unwrap_or_default()
}

/// Why the last game ended by itself, once.
pub(crate) fn take_ended() -> String {
    SHARED.lock().ended.take().unwrap_or_default()
}

pub(crate) fn set_ended(message: Option<String>) {
    SHARED.lock().ended = message;
}
pub(crate) fn has_ended() -> bool {
    SHARED.lock().ended.is_some()
}

pub(crate) fn attach_surface(slot: usize, generation: i32, window: Window) {
    SHARED.lock().surfaces.attach(slot, generation, window);
    if let Some(game) = emulated::playing() {
        game.take_windows();
    }
}

/// The surfaces given since the last time somebody took them.
pub(crate) fn waiting_windows() -> [Option<(i32, Window)>; 2] {
    std::mem::take(&mut SHARED.lock().surfaces.waiting)
}

/// Takes a surface away. Nothing draws to it once this returns.
pub(crate) fn detach_surface(slot: usize, generation: i32) {
    SHARED.lock().surfaces.detach(slot, generation);
    if let Some(game) = emulated::playing() {
        return game.detach_window(slot, generation);
    }
    let mut holder = state().lock();
    if holder.windows[slot].as_ref().is_some_and(|(attached, _)| *attached == generation) {
        let detached = caught(|| match holder.session.as_mut() {
            Some(session) => {
                let detached = session.set_android_surface(slot, std::ptr::null_mut(), 0, 0);
                crate::screens::follow(session);
                detached
            }
            None => Ok(()),
        });
        if let Err(error) = detached {
            // the window must not go while a swapchain still uses it, so the game goes first
            log::error!("could not detach surface {slot}: {error:#}");
            close(&mut holder);
            SHARED.lock().ended = Some(format!("{error:#}"));
        }
        holder.windows[slot] = None;
    }
}

/// Moves the surfaces given since to `holder` and its session. Says whether there were any.
fn take_surfaces(holder: &mut SessionHolder) -> bool {
    let waiting = waiting_windows();
    let mut any = false;
    for (slot, attached) in waiting.into_iter().enumerate() {
        let Some((generation, window)) = attached else { continue };
        any = true;
        if let Some(session) = holder.session.as_mut() {
            // the old swapchain goes before its window does
            let _ = session.set_android_surface(slot, std::ptr::null_mut(), 0, 0);
            holder.windows[slot] = None;
            if let Err(error) = session.set_android_surface(slot, window.ptr, window.width, window.height) {
                log::error!("could not attach surface {slot}: {error:#}");
            }
        }
        holder.windows[slot] = Some((generation, window));
    }
    any
}

/// A frame of the game, with what the player does.
pub(crate) fn step(input: CtrInputState) -> i32 {
    if let Some(game) = emulated::playing() {
        return game.step(&input, input::motion(true));
    }
    turn(&mut state().lock(), |session, _| {
        let motion = input::motion(session.device_motion());
        session.step_frame(CtrInputState { motion, ..input })
    })
}

/// The game thread's turn while the game is paused: what changed since is applied and shown.
pub(crate) fn idle() -> i32 {
    if let Some(game) = emulated::playing() {
        return game.idle();
    }
    turn(&mut state().lock(), |session, changed| {
        if changed {
            session.redraw();
        }
        FrameOutcome::Completed
    })
}

/// One turn of the game thread: takes what the UI thread asked for, then does `run`, which is told whether that
/// changed anything. A game that ended, faulted or panicked is dropped, and `ENDED` returned until `take_ended`.
pub(crate) fn turn(holder: &mut SessionHolder, run: impl FnOnce(&mut NativeTitleSession, bool) -> FrameOutcome) -> i32 {
    if holder.session.is_none() {
        return if SHARED.lock().ended.is_some() { ENDED } else { 0 };
    }
    let ending = caught(|| {
        let mut changed = take_surfaces(holder);
        let commands = std::mem::take(&mut SHARED.lock().commands);
        changed |= !commands.is_empty();
        let Some(session) = holder.session.as_mut() else { return Ok(None) };
        for command in commands {
            command(session);
        }
        if changed {
            crate::screens::follow(session);
        }
        let outcome = run(session, changed);
        crate::screens::follow(session); // a game that is followed moves the screens itself
        publish(session, changed);
        Ok(ending(session.failure(), outcome, &session.system.debug_output))
    });
    let message = match ending {
        Ok(None) => {
            let failed = holder.session.as_mut().is_some_and(NativeTitleSession::take_second_failed);
            return holder.windows[1].as_ref().filter(|_| failed).map_or(0, |(generation, _)| *generation);
        }
        Ok(Some(message)) => message,
        Err(panic) => format!("{panic:#}"),
    };
    log::error!("the game ended: {message}");
    close(holder);
    SHARED.lock().ended = Some(message);
    ENDED
}

/// The sentence for a player whose game can't go on, none when it goes on.
fn ending(failure: Option<&str>, outcome: FrameOutcome, debug_output: &str) -> Option<String> {
    match outcome {
        FrameOutcome::Exited => Some("The game closed itself.".to_owned()),
        FrameOutcome::Faulted => {
            let said = debug_output.lines().rev().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
            let said: String = said.chars().take(300).collect();
            Some(if said.is_empty() { "The game crashed.".to_owned() } else { format!("The game crashed: {said}") })
        }
        FrameOutcome::Completed => failure.map(str::to_owned),
    }
}

fn publish(session: &NativeTitleSession, now: bool) {
    let mut shared = SHARED.lock();
    shared.keyboard = session.keyboard_prompt();
    // after the prompt, which the app reads once it sees a new keyboard
    crate::input::see_keyboard(shared.keyboard.is_some());
    if now || shared.published.is_none_or(|last| last.elapsed() >= Duration::from_millis(500)) {
        shared.stats = Some(session.stats());
        shared.published = Some(Instant::now());
    }
}

/// Starts a game on the surfaces given so far, in place of the one that runs. Its first stats, or why it did not start.
pub(crate) fn start(launch: impl FnOnce(*mut c_void, u32, u32) -> anyhow::Result<NativeTitleSession>) -> anyhow::Result<String> {
    let mut holder = state().lock();
    close(&mut holder);
    SHARED.lock().ended = None;
    take_surfaces(&mut holder);
    let (window, width, height) =
        holder.windows[0].as_ref().map_or((std::ptr::null_mut(), 0, 0), |(_, window)| (window.ptr, window.width, window.height));
    let session = caught(|| {
        let mut session = launch(window, width, height)?;
        if let Some((_, second)) = &holder.windows[1] {
            if let Err(error) = session.set_android_surface(1, second.ptr, second.width, second.height) {
                log::error!("could not attach the bottom screen: {error:#}");
            }
        }
        crate::screens::start(&mut session);
        publish(&session, true);
        Ok(session)
    })?;
    holder.session = Some(session);
    drop(holder);
    Ok(stats_json())
}

/// Drops the game that runs, with its pipelines kept for the next start.
pub(crate) fn close(holder: &mut SessionHolder) {
    if let Some(session) = holder.session.take() {
        let closed = caught(move || {
            session.save_caches();
            drop(session);
            Ok(())
        });
        if let Err(error) = closed {
            log::error!("could not close the game cleanly: {error:#}");
        }
    }
    let mut shared = SHARED.lock();
    (shared.stats, shared.published, shared.keyboard) = (None, None, None);
    crate::input::see_keyboard(false);
}

/// The activity goes: closes the game and lets go of its surfaces.
pub(crate) fn stop() {
    emulated::stop();
    let mut holder = state().lock();
    close(&mut holder);
    holder.windows = [None, None];
    let mut shared = SHARED.lock();
    shared.surfaces.waiting = [None, None];
    shared.commands.clear();
    shared.ended = None;
}

/// Runs `work` with a panic turned into an error, since one that reached Java would take the app down. The panic
/// hook (`log_panics`) has logged where it happened.
pub(crate) fn caught<T>(work: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|payload| {
        let text = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied());
        Err(anyhow::anyhow!("Calamansi Native ran into an internal error: {}", text.unwrap_or("unknown")))
    })
}

/// Has every panic logged with its place, also those that can't be caught (in a callback from recompiled code).
#[cfg(target_os = "android")]
pub(crate) fn log_panics() {
    std::panic::set_hook(Box::new(|info| log::error!("{info}")));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replaced_surface_cannot_touch_its_successor() {
        let mut surfaces = Surfaces { newest: [0; 2], waiting: [None, None] };
        surfaces.attach(1, 1, "old");
        surfaces.attach(1, 2, "new");
        surfaces.detach(1, 1);
        surfaces.attach(1, 1, "late");
        assert_eq!(surfaces.waiting, [None, Some((2, "new"))]);
        // the same view, hidden and shown again
        surfaces.detach(1, 2);
        assert_eq!(surfaces.waiting, [None, None]);
        surfaces.attach(1, 2, "again");
        assert_eq!(surfaces.waiting, [None, Some((2, "again"))]);
    }

    #[test]
    fn every_way_a_game_ends_has_a_message() {
        assert_eq!(ending(None, FrameOutcome::Completed, "debug"), None);
        assert_eq!(ending(Some("lost"), FrameOutcome::Completed, ""), Some("lost".into()));
        assert_eq!(ending(None, FrameOutcome::Exited, ""), Some("The game closed itself.".into()));
        assert_eq!(ending(None, FrameOutcome::Faulted, ""), Some("The game crashed.".into()));
        assert_eq!(ending(None, FrameOutcome::Faulted, "first\nbreak 2\n\n"), Some("The game crashed: break 2".into()));
    }

    #[test]
    fn a_panic_becomes_an_error() {
        let error = caught::<()>(|| panic!("no {}", "luck")).unwrap_err();
        assert!(error.to_string().ends_with("no luck"), "{error}");
        assert_eq!(caught(|| Ok(3)).unwrap(), 3);
    }
}
