// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-android-runtime`: the windows of the app (`EmuWindow_Android`, `EmuWindow_Android_Vulkan`).
//!
//! Android gives and takes windows on the UI thread, also while the emulation thread opens a title or loads a state. The
//! C++ has one recursive mutex around all of that, so the user interface stands still for a load. Here the lock of
//! [`Surfaces`] is never held while a title opens: what comes meanwhile is kept, and the GPU hears of it in
//! [`Surfaces::attach`]. The order is this lock, then that of the GPU. Whoever holds the GPU never asks for this one, so
//! the two threads cannot wait for each other. A load does not make a new renderer, as in the C++, and needs no window.

use cal3ds_api::Settings;
use cal3ds_api::gpu::GpuPort;
use cal3ds_api::host::{Display, NativeWindow};
use cal3ds_video::layout::FramebufferLayout;
use parking_lot::{Condvar, Mutex};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::{Duration, Instant};

const LOG: &str = "Frontend";
const DISPLAYS: [Display; 2] = [Display::Primary, Display::Secondary];

/// A window of Android with a reference of its own.
pub struct Window {
    handle: NonNull<c_void>,
    acquire: unsafe fn(NonNull<c_void>),
    release: unsafe fn(NonNull<c_void>),
    size: (u32, u32),
}

// SAFETY: a window may be used from any thread.
unsafe impl Send for Window {}

impl Window {
    /// The window of a `Surface`. `None` if that is not valid any more.
    ///
    /// # Safety
    /// `env` is that of the calling thread, and `surface` a `Surface` of Java.
    #[cfg(target_os = "android")]
    pub unsafe fn from_surface(env: *mut jni::sys::JNIEnv, surface: jni::sys::jobject) -> Option<Self> {
        unsafe fn acquire(handle: NonNull<c_void>) {
            // SAFETY: a window that somebody has a reference to.
            unsafe { ndk_sys::ANativeWindow_acquire(handle.as_ptr().cast()) }
        }
        unsafe fn release(handle: NonNull<c_void>) {
            // SAFETY: the caller's own reference.
            unsafe { ndk_sys::ANativeWindow_release(handle.as_ptr().cast()) }
        }
        // SAFETY: the caller's promise. The reference is given back in `drop`.
        unsafe {
            let window = NonNull::new(ndk_sys::ANativeWindow_fromSurface(env.cast(), surface.cast()))?;
            let side = |length: i32| length.max(0) as u32;
            let size = (
                side(ndk_sys::ANativeWindow_getWidth(window.as_ptr())),
                side(ndk_sys::ANativeWindow_getHeight(window.as_ptr())),
            );
            Some(Self { handle: window.cast(), acquire, release, size })
        }
    }

    /// Another reference to it, for the renderer.
    fn native(&self) -> NativeWindow {
        // SAFETY: the handle is good while `self` has a reference, and the new one is given back by `release`.
        unsafe {
            (self.acquire)(self.handle);
            NativeWindow::new(self.handle, self.release)
        }
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: the reference that this came with.
        unsafe { (self.release)(self.handle) }
    }
}

#[derive(Default)]
struct Slot {
    window: Option<Window>,
    /// The renderer has another one, or none.
    changed: bool,
}

struct State {
    slots: [Slot; 2],
    gpu: Option<Arc<dyn GpuPort>>,
    portrait: bool,
    second_shown: bool,
}

impl State {
    /// Tells the renderer what it does not know yet.
    fn pass_on(&mut self, display: Display) {
        let Some(gpu) = &self.gpu else { return };
        let slot = &mut self.slots[display as usize];
        if std::mem::take(&mut slot.changed) {
            gpu.set_window(display, slot.window.as_ref().map(Window::native));
        }
        if let Some(Window { size: (width, height), .. }) = slot.window {
            // The main window alone turns with the device.
            gpu.resize(display, width, height, self.portrait && display == Display::Primary);
        }
    }
}

/// The windows there are now, for any session. The app has one of these for as long as it runs.
pub struct Surfaces {
    state: Mutex<State>,
    came: Condvar,
}

impl Default for Surfaces {
    fn default() -> Self {
        Self::new()
    }
}

impl Surfaces {
    pub const fn new() -> Self {
        const NONE: Slot = Slot { window: None, changed: false };
        let state = State { slots: [NONE, NONE], gpu: None, portrait: false, second_shown: true };
        Self { state: Mutex::new(state), came: Condvar::new() }
    }

    /// `surfaceChanged`: a new window, or the same one with another size. `None` is `surfaceDestroyed`, and returns only
    /// when the renderer has let go of the window. One that a title is opened with lives on until [`Self::attach`].
    pub fn change(&self, display: Display, window: Option<Window>) {
        let state = &mut *self.state.lock();
        let slot = &mut state.slots[display as usize];
        let place = |window: &Option<Window>| window.as_ref().map(|window| (window.handle, window.size));
        if place(&slot.window) == place(&window) {
            return;
        }
        match &window {
            Some(Window { size: (width, height), .. }) => {
                log::info!(target: LOG, "{display:?} surface changed to {width}x{height}");
            }
            None => log::info!(target: LOG, "{display:?} surface destroyed"),
        }
        // The old one goes only after the renderer has let go of it.
        let _old = std::mem::replace(&mut slot.window, window);
        slot.changed = true;
        self.came.notify_all();
        state.pass_on(display);
    }

    /// Whether the second window is on a display that somebody sees. It exists also without a second screen, on a hidden
    /// display, and is not drawn into then.
    pub fn show_second(&self, shown: bool) {
        let mut state = self.state.lock();
        state.second_shown = shown;
        if let Some(gpu) = &state.gpu {
            gpu.set_visible(Display::Secondary, shown);
        }
    }
    /// The device was turned.
    pub fn set_portrait(&self, portrait: bool) {
        let mut state = self.state.lock();
        state.portrait = portrait;
        state.pass_on(Display::Primary);
    }

    /// The windows for `BackendSession::open`. They may be a moment late, so this waits for them, but for 2 s at most: a
    /// title can also open without, and [`Self::attach`] brings them later. (The C++ waits for the main one for ever.)
    pub fn for_open(&self, expects_second: bool) -> [Option<NativeWindow>; 2] {
        const PATIENCE: Duration = Duration::from_secs(2);
        let mut state = self.state.lock();
        let is_missing = |state: &mut State| {
            let [main, second] = &state.slots;
            main.window.is_none() || (expects_second && second.window.is_none())
        };
        self.came.wait_while_until(&mut state, is_missing, Instant::now() + PATIENCE);
        state.slots.each_mut().map(|slot| {
            slot.changed = false;
            slot.window.as_ref().map(Window::native)
        })
    }
    /// The session is open (`BackendHandle::gpu`), and hears of all that happened to the windows since [`Self::for_open`].
    pub fn attach(&self, gpu: Arc<dyn GpuPort>) {
        let mut state = self.state.lock();
        gpu.set_visible(Display::Secondary, state.second_shown);
        state.gpu = Some(gpu);
        DISPLAYS.into_iter().for_each(|display| state.pass_on(display));
    }
    /// Before the session goes.
    pub fn detach(&self) {
        // The renderer may be gone with it, which must not happen with the lock held.
        let _gpu = self.state.lock().gpu.take();
    }

    /// Pixel of the touch screen under a point of a window. Outside the touch screen there is none, but a finger that
    /// came down there stays there: `dragged`, which goes to the nearest edge.
    pub fn touch(&self, display: Display, at: [i32; 2], dragged: bool, settings: &Settings) -> Option<[u16; 2]> {
        let state = self.state.lock();
        let (width, height) = state.slots[display as usize].window.as_ref()?.size;
        let portrait = state.portrait && display == Display::Primary;
        drop(state);
        let [x, y] = at.map(|side| side.max(0) as u32);
        FramebufferLayout::from_settings(display, width, height, portrait, settings).touch(x, y, dragged)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use cal3ds_api::gpu::{
        FramebufferInfo, GpuWait, GxCommand, RaisedInterrupt, RasterizerHooks, ResetReason, Screenshot,
    };
    use cal3ds_api::{KResult, PAddr, StateError, StateReader, StateWriter, VAddr};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicI32, Ordering::Relaxed};
    use std::thread;

    /// A folder that goes away with the value. `name` is for one test only.
    pub struct Folder(pub PathBuf);
    impl Folder {
        pub fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("cal3ds-android-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Notes what it is told of windows, and keeps them as the renderer does.
    #[derive(Default)]
    struct Gpu {
        calls: Mutex<Vec<String>>,
        windows: Mutex<[Option<NativeWindow>; 2]>,
    }
    impl Gpu {
        fn note(&self, call: String) {
            self.calls.lock().push(call);
        }
        fn heard(&self) -> Vec<String> {
            std::mem::take(&mut self.calls.lock())
        }
    }
    #[rustfmt::skip]
    impl RasterizerHooks for Gpu {
        fn flush(&self, _: PAddr, _: u32) {}
        fn invalidate(&self, _: PAddr, _: u32) {}
        fn flush_and_invalidate(&self, _: PAddr, _: u32) {}
        fn has_pending(&self) -> bool { false }
        fn wait_idle(&self, _: GpuWait) {}
        fn note_access(&self, _: GpuWait) {}
        fn note_game_access(&self, _: PAddr, _: u32, _: bool) {}
        fn read_reg(&self, _: VAddr) -> u32 { 0 }
        fn write_reg(&self, _: VAddr, _: u32) {}
    }
    #[rustfmt::skip]
    impl GpuPort for Gpu {
        fn submit(&self, _: i64, _: &GxCommand) -> KResult { Ok(()) }
        fn set_buffer_swap(&self, _: u32, _: &FramebufferInfo) {}
        fn set_color_fill(&self, _: u32) {}
        fn vblank(&self, _: i64) {}
        fn end_frame(&self) {}
        fn completes_early(&self) -> bool { false }
        fn take_interrupts(&self, _: &mut Vec<RaisedInterrupt>) {}
        fn switch_disk_resources(&self, _: u64) {}
        fn disk_resources_load_crashed(&self) -> bool { false }
        fn apply_settings(&self, _: &Arc<Settings>, _: u64) {}
        fn reset_heuristics(&self, _: ResetReason) {}
        fn set_window(&self, display: Display, window: Option<NativeWindow>) {
            self.note(format!("{display:?} {:?}", window.as_ref().map(|window| counter_of(window.handle()).0)));
            self.windows.lock()[display as usize] = window;
        }
        fn resize(&self, display: Display, width: u32, height: u32, portrait: bool) {
            self.note(format!("{display:?} {width}x{height}{}", if portrait { " upright" } else { "" }));
        }
        fn set_visible(&self, _: Display, visible: bool) { self.note(format!("visible {visible}")); }
        fn redraw(&self) {}
        fn screenshot(&self) -> Option<Screenshot> { None }
        fn set_free_camera(&self, _: &[f32; 16], _: bool) {}
        fn last_gpu_time(&self) -> Option<u64> { None }
        fn want_gpu_time(&self, _: bool) {}
        fn set_run_ahead_suppressed(&self, _: bool) {}
        fn invalidate_run_ahead_pages(&self, _: &[PAddr]) {}
        fn save(&self, _: &mut StateWriter<'_>) {}
        fn load(&self, _: &mut StateReader<'_>) -> Result<(), StateError> { Ok(()) }
        fn sync_next_vblank(&self, _: i64) {}
    }

    /// Name and references of a window.
    struct Counter(u32, AtomicI32);
    fn counter_of(handle: NonNull<c_void>) -> &'static Counter {
        // SAFETY: the windows here are leaked counters.
        unsafe { handle.cast().as_ref() }
    }
    fn counter(name: u32) -> &'static Counter {
        Box::leak(Box::new(Counter(name, AtomicI32::new(0))))
    }
    fn window(counter: &'static Counter, width: u32, height: u32) -> Option<Window> {
        counter.1.fetch_add(1, Relaxed);
        Some(Window {
            handle: NonNull::from(counter).cast(),
            acquire: |handle| _ = counter_of(handle).1.fetch_add(1, Relaxed),
            release: |handle| assert!(counter_of(handle).1.fetch_sub(1, Relaxed) > 0),
            size: (width, height),
        })
    }

    #[test]
    fn windows_come_and_go() {
        let (surfaces, gpu) = (Surfaces::new(), Arc::new(Gpu::default()));
        let (a, b) = (counter(1), counter(2));
        surfaces.attach(gpu.clone());
        assert_eq!(gpu.heard(), ["visible true"]);

        surfaces.change(Display::Primary, window(a, 1920, 1080));
        assert_eq!(gpu.heard(), ["Primary Some(1)", "Primary 1920x1080"]);
        surfaces.change(Display::Primary, window(a, 1920, 1080));
        assert!(gpu.heard().is_empty(), "nothing changed");
        surfaces.change(Display::Primary, window(a, 1080, 1920));
        assert_eq!(gpu.heard(), ["Primary Some(1)", "Primary 1080x1920"]);
        assert_eq!(a.1.load(Relaxed), 2, "ours and that of the renderer");

        surfaces.change(Display::Secondary, window(b, 1240, 1080));
        surfaces.set_portrait(true);
        surfaces.show_second(false);
        assert_eq!(
            gpu.heard(),
            ["Secondary Some(2)", "Secondary 1240x1080", "Primary 1080x1920 upright", "visible false"]
        );

        surfaces.change(Display::Primary, None);
        surfaces.change(Display::Primary, None);
        surfaces.change(Display::Secondary, None);
        assert_eq!(gpu.heard(), ["Primary None", "Secondary None"]);
        assert_eq!([a, b].map(|counter| counter.1.load(Relaxed)), [0, 0]);
        surfaces.detach();
        surfaces.change(Display::Primary, window(a, 1, 1));
        assert!(gpu.heard().is_empty());
    }

    #[test]
    fn what_happens_while_a_title_opens() {
        let (surfaces, gpu) = (Surfaces::new(), Arc::new(Gpu::default()));
        let (a, b) = (counter(1), counter(2));
        surfaces.change(Display::Primary, window(a, 100, 50));
        surfaces.change(Display::Secondary, window(b, 40, 30));
        let given = surfaces.for_open(true);
        assert!(given.iter().all(Option::is_some));
        // The renderer has these, and only hears of their size.
        surfaces.attach(gpu.clone());
        assert_eq!(gpu.heard(), ["visible true", "Primary 100x50", "Secondary 40x30"]);
        surfaces.detach();

        // Turned while it opens: the window goes, and the same comes back. The surface of the first is lost.
        let given = (given, surfaces.for_open(true));
        surfaces.change(Display::Primary, None);
        surfaces.change(Display::Primary, window(a, 50, 100));
        surfaces.change(Display::Secondary, None);
        surfaces.attach(gpu.clone());
        assert_eq!(gpu.heard(), ["visible true", "Primary Some(1)", "Primary 50x100", "Secondary None"]);
        drop(given);
        surfaces.detach();
        drop((gpu, surfaces));
        assert_eq!([a, b].map(|counter| counter.1.load(Relaxed)), [0, 0]);
    }

    #[test]
    fn a_late_window_is_waited_for() {
        let surfaces = Surfaces::new();
        let a = counter(1);
        thread::scope(|scope| {
            let given = scope.spawn(|| surfaces.for_open(false));
            thread::sleep(Duration::from_millis(20));
            surfaces.change(Display::Primary, window(a, 1, 1));
            let [main, second] = given.join().unwrap();
            assert!(main.is_some() && second.is_none());
        });
        // A second one that does not come only costs time.
        let start = Instant::now();
        assert!(surfaces.for_open(true)[0].is_some());
        assert!(start.elapsed() >= Duration::from_secs(2));
    }

    /// The UI thread changes windows while the emulation thread uses the GPU and sessions come and go.
    #[test]
    fn threads_do_not_wait_for_each_other() {
        let surfaces = Surfaces::new();
        let a = counter(1);
        surfaces.change(Display::Primary, window(a, 1, 1));
        thread::scope(|scope| {
            scope.spawn(|| {
                for round in 0..2000 {
                    surfaces.change(Display::Primary, (round % 3 != 0).then(|| window(a, round, 1)).flatten());
                    surfaces.set_portrait(round % 2 == 0);
                }
                surfaces.change(Display::Primary, window(a, 7, 7));
            });
            scope.spawn(|| {
                for _ in 0..200 {
                    let gpu = Arc::new(Gpu::default());
                    surfaces.change(Display::Secondary, None);
                    *gpu.windows.lock() = surfaces.for_open(false);
                    surfaces.attach(gpu.clone());
                    surfaces.detach();
                }
            });
        });
        assert_eq!(a.1.load(Relaxed), 1);
        surfaces.change(Display::Primary, None);
        assert_eq!(a.1.load(Relaxed), 0);
    }

    #[test]
    fn touches() {
        let surfaces = Surfaces::new();
        let settings = Settings::default();
        assert_eq!(surfaces.touch(Display::Primary, [1, 1], true, &settings), None, "no window");
        surfaces.change(Display::Primary, window(counter(1), 400, 480));
        // Both screens in their own size: the lower one is 320 wide and in the middle.
        let layout = FramebufferLayout::from_settings(Display::Primary, 400, 480, false, &settings);
        let bottom = layout.bottom.unwrap();
        let (x, y) = (bottom.left as i32, bottom.top as i32);
        let touch = |at, dragged| surfaces.touch(Display::Primary, at, dragged, &settings);
        assert_eq!(touch([x, y], false), Some([0, 0]));
        assert_eq!(touch([x + 10, y + 20], false), Some([10, 20]));
        assert_eq!(touch([x, y - 1], false), None);
        assert_eq!(touch([-50, y + 20], false), None);
        assert_eq!(touch([-50, y + 20], true), Some([0, 20]));
    }
}
