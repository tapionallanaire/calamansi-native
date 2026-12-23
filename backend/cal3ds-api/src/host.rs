// SPDX-License-Identifier: GPL-3.0-or-later
//! The frontend as the backend sees it, and what the frontend may send.

use crate::Settings;
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Display {
    Primary = 0,
    Secondary = 1,
}

/// A window the presenter may draw into: `ANativeWindow*` on Android, `HWND` on Windows. The owner keeps
/// a reference that is dropped with this value.
pub struct NativeWindow {
    handle: NonNull<c_void>,
    release: unsafe fn(NonNull<c_void>),
}

// SAFETY: both window types may be used from any thread; Vulkan surface calls are made by one at a time.
unsafe impl Send for NativeWindow {}
unsafe impl Sync for NativeWindow {}

impl NativeWindow {
    /// # Safety
    /// `handle` must stay valid until `release` has been called with it.
    pub unsafe fn new(handle: NonNull<c_void>, release: unsafe fn(NonNull<c_void>)) -> Self {
        Self { handle, release }
    }
    pub fn handle(&self) -> NonNull<c_void> {
        self.handle
    }
}

impl Drop for NativeWindow {
    fn drop(&mut self) {
        // SAFETY: promised by the caller of `new`.
        unsafe { (self.release)(self.handle) }
    }
}

/// Bits of `InputState::buttons`, in the order of the C++ `NativeButton`.
pub mod button {
    pub const A: u32 = 1 << 0;
    pub const B: u32 = 1 << 1;
    pub const X: u32 = 1 << 2;
    pub const Y: u32 = 1 << 3;
    pub const UP: u32 = 1 << 4;
    pub const DOWN: u32 = 1 << 5;
    pub const LEFT: u32 = 1 << 6;
    pub const RIGHT: u32 = 1 << 7;
    pub const L: u32 = 1 << 8;
    pub const R: u32 = 1 << 9;
    pub const START: u32 = 1 << 10;
    pub const SELECT: u32 = 1 << 11;
    pub const DEBUG: u32 = 1 << 12;
    pub const GPIO14: u32 = 1 << 13;
    pub const ZL: u32 = 1 << 14;
    pub const ZR: u32 = 1 << 15;
    pub const HOME: u32 = 1 << 16;
    pub const POWER: u32 = 1 << 17;
}

/// Mapped input: host mapping and key bindings are done before this.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InputState {
    pub buttons: u32,
    /// -1 to 1, up and right positive.
    pub circle: [f32; 2],
    pub c_stick: [f32; 2],
    /// Bottom screen pixel, 320x240.
    pub touch: Option<[u16; 2]>,
    /// g.
    pub accel: [f32; 3],
    /// Degrees per second.
    pub gyro: [f32; 3],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AcceptedInput {
    #[default]
    Anything,
    NotEmpty,
    NotEmptyAndNotBlank,
    NotBlank,
    FixedLength,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyboardType {
    #[default]
    Normal,
    Qwerty,
    NumPad,
    Western,
}

/// What the software keyboard applet asks for. Text that a filter callback of the game rejects comes
/// back as a new request with `error` set.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeyboardRequest {
    pub kind: KeyboardType,
    pub accepted: AcceptedInput,
    pub max_length: u16,
    pub multiline: bool,
    pub password: bool,
    pub hint: String,
    pub initial: String,
    /// One to three buttons, left to right. The last one confirms. For an empty label the host has a word of its own
    /// (Cancel, I Forgot, OK).
    pub buttons: Vec<String>,
    pub max_digits: u16,
    pub prevent_digit: bool,
    pub prevent_at: bool,
    pub prevent_percent: bool,
    pub prevent_backslash: bool,
    pub prevent_profanity: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HostEvent {
    Keyboard(KeyboardRequest),
    MiiSelector {
        title: String,
        cancel: bool,
        /// The first is the standard Mii, which the host may translate.
        names: Vec<String>,
        /// Of `names`, as the number in `HostCommand::Mii` is.
        initial: usize,
    },
    /// The game goes on without an answer to the last of the two above: takes the dialog away, and sends none.
    CloseDialog,
    /// `err:f`, a failed launch, or a fault of the processor. The last has a report and no code.
    GuestError {
        code: Option<u32>,
        text: String,
    },
    /// Colour of the notification LED (red, green, blue, 255), whenever it changes; black is off. The patterns of the game
    /// are played by `mcu`. Each value is a duty cycle, so the brightness is not that of a colour on a screen.
    InfoLed([u8; 4]),
    /// The display should show this many pictures a second, because a mod in use makes more than the console does or none
    /// does any more. It is 60 before the first of these.
    Refresh(f32),
    /// The movie was played to its end, or closed by [`HostCommand::StopMovie`]. A recorded one is written.
    MovieOver,
    /// The app was closed by the shaders of this title the last time it loaded them, which the driver may do again. As
    /// after an error, the next call of `run_frame` goes on, and loads them.
    ShaderCacheCrash {
        title_id: u64,
    },
    /// Text for the overlay.
    Message(String),
    /// A `SaveState` or `LoadState` is over. `None` if it went well.
    StateDone {
        error: Option<String>,
    },
    /// Stage and progress of the shader load.
    ShaderProgress {
        stage: u8,
        done: u32,
        total: u32,
    },
    Exited,
}

pub enum HostCommand {
    Keyboard {
        text: String,
        button: usize,
    },
    /// `None` is cancel.
    Mii(Option<usize>),
    Settings(Arc<Settings>),
    SaveState(u32),
    LoadState(u32),
    /// The dump of an amiibo, of the host or `content://`, or `None` to take it away. What a game writes on the amiibo
    /// goes into the file.
    Amiibo(Option<PathBuf>),
    /// Cheats were edited; read the list again.
    ReloadCheats,
    Pause(bool),
    /// Errors of the program do not stop it any more, until the session ends.
    IgnoreErrors(bool),
    /// Closes the movie that is recorded, which writes it, or the one that plays. The title goes on without it.
    StopMovie,
    /// Records picture and sound to a file, or ends that.
    Record(Option<PathBuf>),
    Home,
    Reset,
    Stop,
}

/// Of the pictures of `cam`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum OutputFormat {
    /// Y, U, Y, V for two pixels, in the order of memory. ITU-R BT.601 in the full range of a byte.
    Yuv422,
    Rgb565,
}

/// Implemented by the app. Called from backend threads, so it must not call back into the backend and
/// must return quickly.
pub trait Host: Send + Sync {
    /// A press shorter than the time between two calls must still be in one of them.
    fn input(&self) -> InputState;
    fn event(&self, event: HostEvent);
    /// A game opened a camera of the console (0 outer right, 1 inner, 2 outer left), or is through with it. Until then
    /// the host may keep the device open, or the picture that the user chose. Count the calls: one camera is opened before
    /// the one it replaces is closed.
    fn camera_in_use(&self, _which: u8, _in_use: bool) {}
    /// A game starts or stops to take pictures with a camera that is in use. In between the device may go off. One that is
    /// no longer in use takes none.
    fn camera_captures(&self, _which: u8, _on: bool) {}
    /// One frame of a camera, of the device or a still picture as the settings say. `None` is a black frame. On a
    /// worker, so it may wait, for the user to choose a picture for one.
    fn camera(&self, _which: u8, _width: u32, _height: u32, _format: OutputFormat) -> Option<Vec<u16>> {
        None
    }
    /// Signed 16-bit mono; returns the samples written.
    fn microphone(&self, _rate: u32, _out: &mut [i16]) -> usize {
        0
    }
    fn rumble(&self, _strength: f32) {}
    /// Percent and charging. `None` counts as full and charging.
    fn battery(&self) -> Option<(u8, bool)> {
        None
    }
}
