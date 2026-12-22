// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-logging-diagnostics`: checks of what the code keeps to by convention only.
//!
//! The commands of the emulated GPU run on a thread of their own while the game goes on, and vertex data is read where
//! the game keeps it. Both rest on rules that the compiler does not see: which thread may call what while the decoder
//! has work, and that whoever writes guest memory says so first. A place that forgets one shows as a wrong picture now
//! and then, long after. A build with the feature `checks` says so where it happens.
//!
//! - [`checked!`](crate::checked): a convention. Going on without it would spoil memory or a picture.
//! - [`checked_guess!`](crate::checked_guess): a guess of a rule or shortcut that is tested now and then. Whoever asked
//!   switches the rule off if it was wrong, and the game goes on.
//!
//! `debug.azahar.checks` (a system property or a line of `diag.txt`) says what happens then:
//! - not set: a broken convention ends the program, with the log written first. A wrong guess is logged.
//! - `log`: neither ends the program
//! - `stop-all`: a wrong guess ends it too
//!
//! A place is logged the first time and at its 2nd, 4th, 8th... time. In any other build the condition is not even
//! evaluated.

use super::diagnostics;
use parking_lot::Mutex;
use std::cell::Cell;
use std::fmt::Arguments;
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether this build checks.
pub const ENABLED: bool = cfg!(any(feature = "checks", test));

/// What a thread is to the state of the emulated GPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Role {
    /// Not said: threads of the app, workers.
    #[default]
    Other,
    /// Runs the game and hands its GPU commands over.
    Emulation,
    /// Carries those commands out.
    Decoder,
    /// Sends what the decoder recorded to the host GPU.
    VulkanWorker,
    /// Puts finished images on the screen.
    Present,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Self::Other => "another",
            Self::Emulation => "emulation",
            Self::Decoder => "decoder",
            Self::VulkanWorker => "Vulkan worker",
            Self::Present => "present",
        }
    }
}

thread_local! {
    static ROLE: Cell<Role> = const { Cell::new(Role::Other) };
}
static DECODER_BUSY: AtomicBool = AtomicBool::new(false);

/// Said once by a thread where it starts.
#[inline]
pub fn set_role(role: Role) {
    if ENABLED {
        ROLE.set(role);
    }
}
pub fn current_role() -> Role {
    ROLE.get()
}

/// Said by the emulated GPU: whether commands were handed over that are not carried out yet.
#[inline]
pub fn set_decoder_busy(busy: bool) {
    if ENABLED {
        DECODER_BUSY.store(busy, Ordering::Release);
    }
}
pub fn decoder_busy() -> bool {
    DECODER_BUSY.load(Ordering::Acquire)
}

/// Whether this thread may touch what the decoder works on (rasterizer cache, work rules, GPU registers): it is the
/// decoder, or the decoder has nothing to do. The emulation thread waits for that before it calls in.
pub fn on_gpu_side() -> bool {
    current_role() == Role::Decoder || !decoder_busy()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Convention,
    Guess,
}

fn stops(kind: Kind, setting: Option<&str>) -> bool {
    match setting {
        Some("stop-all") => true,
        Some("log") => false,
        _ => kind == Kind::Convention,
    }
}

/// A place a check failed at, and how often.
struct Place {
    file: &'static str,
    line: u32,
    times: u64,
}
static PLACES: Mutex<Vec<Place>> = Mutex::new(Vec::new());

fn count(places: &mut Vec<Place>, file: &'static str, line: u32) -> u64 {
    if let Some(place) = places.iter_mut().find(|place| place.line == line && place.file == file) {
        place.times += 1;
        return place.times;
    }
    places.push(Place { file, line, times: 1 });
    1
}

/// Called by the macros.
#[cold]
pub fn failed(kind: Kind, file: &'static str, line: u32, module: &str, condition: &str, detail: Arguments) {
    // Read each time: a failure is rare, and so the setting can be changed while a game runs.
    let stop = stops(kind, diagnostics::property("debug.azahar.checks").as_deref());
    let times = count(&mut PLACES.lock(), file, line);
    if times.is_power_of_two() || stop {
        let what = match kind {
            Kind::Convention => "A convention does not hold",
            Kind::Guess => "A guess was wrong",
        };
        let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
        let message = format_args!("{what} ({name}:{line}, {condition}), time {times}: {detail}");
        super::log_critical_at("Debug", file, line, module, message);
    }
    if stop {
        super::stop();
        std::process::abort();
    }
}

/// `checked!(condition, "format", args...)`: a convention. See [`logging::checked`](crate::logging::checked).
///
/// ```
/// use cal3ds_common::{checked, checked_gpu_side, checked_guess, checked_role};
/// # if cal3ds_common::logging::checked::ENABLED {
/// #     return;
/// # }
/// checked!(unreachable!(), "{} is not evaluated in a build without checks", unreachable!());
/// checked_guess!(false, "wrong");
/// checked_gpu_side!("A clear");
/// checked_role!(Decoder, "A clear");
/// cal3ds_common::log_critical!(target: "Kernel", "from another crate: {}", 1);
/// ```
#[macro_export]
macro_rules! checked {
    (@$kind:ident, $condition:expr, $text:expr, $($detail:tt)+) => {
        if $crate::logging::checked::ENABLED && !$condition {
            $crate::logging::checked::failed(
                $crate::logging::checked::Kind::$kind,
                file!(),
                line!(),
                module_path!(),
                $text,
                format_args!($($detail)+),
            );
        }
    };
    ($condition:expr, $($detail:tt)+) => {
        $crate::checked!(@Convention, $condition, stringify!($condition), $($detail)+)
    };
}

/// As [`checked!`], for a guess that may turn out wrong.
#[macro_export]
macro_rules! checked_guess {
    ($condition:expr, $($detail:tt)+) => {
        $crate::checked!(@Guess, $condition, stringify!($condition), $($detail)+)
    };
}

/// What follows works on what the decoder works on: see [`on_gpu_side`](crate::logging::checked::on_gpu_side).
#[macro_export]
macro_rules! checked_gpu_side {
    ($what:expr) => {
        $crate::checked!(
            $crate::logging::checked::on_gpu_side(),
            "{} on the {} thread while the decoder has work",
            $what,
            $crate::logging::checked::current_role().name()
        )
    };
}

/// What follows is for one thread only: `checked_role!(Emulation, "Reset")`.
#[macro_export]
macro_rules! checked_role {
    ($role:ident, $what:expr) => {
        $crate::checked!(
            $crate::logging::checked::current_role() == $crate::logging::checked::Role::$role,
            "{} on the {} thread",
            $what,
            $crate::logging::checked::current_role().name()
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_stops_at_a_convention_only() {
        for (setting, convention, guess) in [
            (None, true, false),
            (Some(""), true, false),
            (Some("stop"), true, false),
            (Some("log"), false, false),
            (Some("stop-all"), true, true),
        ] {
            assert_eq!(stops(Kind::Convention, setting), convention, "{setting:?}");
            assert_eq!(stops(Kind::Guess, setting), guess, "{setting:?}");
        }
    }

    #[test]
    fn places_count_on_their_own() {
        let mut places = Vec::new();
        assert_eq!(count(&mut places, "a.rs", 1), 1);
        assert_eq!(count(&mut places, "a.rs", 2), 1);
        assert_eq!(count(&mut places, "b.rs", 1), 1);
        assert_eq!(count(&mut places, "a.rs", 1), 2);
    }

    #[test]
    fn gpu_side_is_the_decoder_or_an_idle_decoder() {
        // A thread of its own, as the role stays with the thread.
        std::thread::spawn(|| {
            assert!(on_gpu_side());
            set_decoder_busy(true);
            set_role(Role::Emulation);
            assert!(!on_gpu_side());
            set_role(Role::Decoder);
            assert!(on_gpu_side());
            checked_gpu_side!("A clear");
            checked_role!(Decoder, "A clear");
            set_role(Role::Present);
            set_decoder_busy(false);
            assert!(on_gpu_side());
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_wrong_guess_goes_on_and_is_counted() {
        for _ in 0..3 {
            checked_guess!(1 + 1 == 3, "sum {}", 2);
        }
        let places = PLACES.lock();
        let place = places.iter().find(|place| place.file == file!()).unwrap();
        assert_eq!(place.times, 3);
    }
}
