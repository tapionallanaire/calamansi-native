// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-system`: System object: boot, run loop, reset, shutdown and save states.
//!
//! Runs a title on the PC without a window, for tests: a number of frames, scripted input, and a picture or a hash of
//! the screens at the end. `cal3ds-run <file> [--frames N] [--input FILE] [--screenshot FILE]`. With `--every N` it does so
//! every N frames too, with the frame's number in the name of the picture.
//!
//! It starts with the interpreter, the software renderer, a fixed clock, no sound and no speed limit, so that two runs
//! give the same pictures; `--set KEY=VALUE` changes a setting. A line of the input file is `<frame> <buttons> [circle=X,Y] [touch=X,Y]`, such as `120 A+UP touch=160,120`
//! or `130 -`, and counts until the next one. `--round-trip N` checks save states: it saves, runs N frames, loads, runs
//! them again and compares. With `--other-model` the console is made an Old 3DS instead of a New one, or the other way
//! round, before the first load.
//!
//! With Run-Ahead (`--set run_ahead_frames=1`) a frame sees input that came after the picture before it was shown, so the
//! same script does not make the same run. `--record FILE` writes what each frame saw. A run with that as `--input` and
//! without Run-Ahead has to give the same pictures.
//!
//! On arm64 `--set use_cpu_jit=true` takes the recompiler, and `--runner FILE --set use_native_execution=true` with it the
//! program of `cal3ds-nce-runner`, whose time is the host's: two such runs differ.

use cal3ds_api::gpu::FRAME_TICKS;
use cal3ds_api::host::{Host, HostCommand, HostEvent, InputState, button as buttons};
use cal3ds_api::settings::{GraphicsApi, InitClock, InitTicks, SinkType};
use cal3ds_api::{Settings, StateMode};
use cal3ds_common::logging::{self, LogConfig};
use cal3ds_common::settings::fields::{Field, Value};
use cal3ds_core::{Backend, OpenRequest, RunOutcome};
use cal3ds_hle::applets::{HostReply, default_reply};
use cal3ds_hle::hid::Hid;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::error::Error;
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};

const USAGE: &str = "cal3ds-run <file> [--frames N] [--input FILE] [--screenshot FILE] [--every N] [--user DIR] \
                     [--set KEY=VALUE]... [--round-trip N] [--other-model] [--record FILE] [--runner FILE]";

type Fallible<T> = Result<T, Box<dyn Error>>;

#[derive(Default)]
struct Script {
    /// By frame, ascending.
    steps: Vec<(u64, InputState)>,
    /// Of the console, not of the calls: a frame that Run-Ahead takes back counts once.
    frame: AtomicU64,
    /// Where the clock of the console was at the end of that frame.
    ticks: AtomicI64,
    username: String,
    replies: Mutex<Vec<HostReply>>,
    /// What each frame of the console saw in the end.
    seen: Mutex<BTreeMap<u64, InputState>>,
}

impl Host for Script {
    fn input(&self) -> InputState {
        let frame = self.frame.load(Relaxed);
        self.steps.iter().rev().find(|(from, _)| *from <= frame).map(|(_, input)| *input).unwrap_or_default()
    }
    fn event(&self, event: HostEvent) {
        self.replies.lock().extend(default_reply(&event, &self.username));
        match event {
            HostEvent::MovieOver => eprintln!("the movie is over"),
            HostEvent::Message(text) | HostEvent::StateDone { error: Some(text) } => eprintln!("message: {text}"),
            HostEvent::GuestError { code, text } => eprintln!("error of the title {code:08X?}: {text}"),
            HostEvent::ShaderCacheCrash { .. } => eprintln!("the shader cache crashed the last run"),
            _ => {}
        }
    }
}

const BUTTONS: [(&str, u32); 16] = [
    ("A", buttons::A),
    ("B", buttons::B),
    ("X", buttons::X),
    ("Y", buttons::Y),
    ("UP", buttons::UP),
    ("DOWN", buttons::DOWN),
    ("LEFT", buttons::LEFT),
    ("RIGHT", buttons::RIGHT),
    ("L", buttons::L),
    ("R", buttons::R),
    ("ZL", buttons::ZL),
    ("ZR", buttons::ZR),
    ("START", buttons::START),
    ("SELECT", buttons::SELECT),
    ("HOME", buttons::HOME),
    ("POWER", buttons::POWER),
];

fn button(name: &str) -> Option<u32> {
    if name == "-" {
        return Some(0);
    }
    BUTTONS.iter().find(|(known, _)| name.eq_ignore_ascii_case(known)).map(|(_, button)| *button)
}

/// The line of an input file that [`parse_step`] reads.
fn write_step(frame: u64, input: &InputState) -> String {
    let pressed: Vec<_> =
        BUTTONS.iter().filter(|(_, button)| input.buttons & button != 0).map(|(name, _)| *name).collect();
    let mut line = format!("{frame} {}", if pressed.is_empty() { "-".into() } else { pressed.join("+") });
    if input.circle != [0.0; 2] {
        line += &format!(" circle={},{}", input.circle[0], input.circle[1]);
    }
    if let Some([x, y]) = input.touch {
        line += &format!(" touch={x},{y}");
    }
    line
}

fn parse_step(line: &str) -> Option<(u64, InputState)> {
    fn pair<T: std::str::FromStr>(text: &str) -> Option<[T; 2]> {
        let (x, y) = text.split_once(',')?;
        Some([x.parse().ok()?, y.parse().ok()?])
    }
    let mut words = line.split_whitespace();
    let frame = words.next()?.parse().ok()?;
    let mut input = InputState::default();
    for word in words {
        match word.split_once('=') {
            Some(("circle", at)) => input.circle = pair(at)?,
            Some(("touch", at)) => input.touch = Some(pair(at)?),
            Some(_) => return None,
            // `-` alone is no button.
            None => {
                for name in word.split('+') {
                    input.buttons |= button(name)?;
                }
            }
        }
    }
    Some((frame, input))
}

fn parse_script(text: &str) -> Result<Vec<(u64, InputState)>, String> {
    let lines = text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#'));
    let mut steps: Vec<_> = lines
        .map(|line| parse_step(line).ok_or_else(|| format!("cannot read \"{line}\"")))
        .collect::<Result<_, _>>()?;
    steps.sort_by_key(|(frame, _)| *frame);
    Ok(steps)
}

fn set(settings: &mut Settings, assignment: &str) -> Result<(), String> {
    let wrong = || format!("cannot set {assignment}");
    let (key, text) = assignment.split_once('=').ok_or_else(wrong)?;
    let field = Field::by_key(key).ok_or_else(wrong)?;
    let value = match field.get(settings) {
        Value::Bool(_) => text.parse().ok().map(Value::Bool),
        Value::Int(_) => text.parse().ok().map(Value::Int),
        Value::Float(_) => text.parse().ok().map(Value::Float),
        Value::Text(_) => Some(Value::Text(text.into())),
    };
    if field.set(settings, value.ok_or_else(wrong)?) { Ok(()) } else { Err(wrong()) }
}

fn hash(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn write_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Fallible<()> {
    let mut encoder = png::Encoder::new(BufWriter::new(File::create(path)?), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.write_header()?.write_image_data(rgba)?;
    Ok(())
}

/// The hash of the screens, and the picture if it is wanted. `None` if the renderer gives none.
fn take_picture(backend: &Backend, path: Option<&Path>) -> Fallible<Option<String>> {
    let Some(shot) = backend.handle().gpu().screenshot() else { return Ok(None) };
    if let Some(path) = path {
        write_png(path, shot.width, shot.height, &shot.rgba)?;
    }
    Ok(Some(format!("{}x{} sha256 {}", shot.width, shot.height, hash(&shot.rgba))))
}

/// Counts the frame that has ended.
fn count(backend: &mut Backend, host: &Script) {
    let now = backend.machine().timing.global_ticks();
    let frames = (now - host.ticks.swap(now, Relaxed)) as f64 / FRAME_TICKS as f64;
    // The clock starts anywhere, and anew after a reset.
    let frames = if frames.abs() < 8.0 { frames.round() as i64 } else { 1 };
    host.frame.fetch_add(frames as u64, Relaxed); // Wraps for one that was taken back.
}

/// `false` if the title ended or failed before that.
fn run_frames(backend: &mut Backend, host: &Script, frames: u64) -> bool {
    let handle = backend.handle();
    let end = host.frame.load(Relaxed) + frames;
    while host.frame.load(Relaxed) < end {
        let frozen = backend.machine().with::<Hid, _>(|hid, _| hid.frozen()).flatten();
        host.seen.lock().insert(host.frame.load(Relaxed), frozen.unwrap_or_else(|| host.input()));
        match backend.run_frame() {
            RunOutcome::Frame => count(backend, host),
            RunOutcome::Paused => {}
            RunOutcome::Exited | RunOutcome::Fault => return false,
        }
        for reply in host.replies.lock().drain(..) {
            handle.send(match reply {
                HostReply::Keyboard { text, button } => HostCommand::Keyboard { text, button },
                HostReply::Mii(which) => HostCommand::Mii(which),
            });
        }
    }
    true
}

/// At the end of the next frame with nothing in flight.
fn state_of(backend: &mut Backend, host: &Script) -> Vec<u8> {
    let mut state = Vec::new();
    while !backend.is_settled() && run_frames(backend, host, 1) {}
    backend.write_state(StateMode::SaveState, &mut state);
    state
}

fn run() -> Fallible<bool> {
    let mut args = std::env::args_os().skip(1);
    let (mut dump, mut picture, mut input) = (None, None, None);
    let (mut frames, mut every, mut round_trip) = (60, u64::MAX, 0);
    let (mut other_model, mut record, mut nce_runner) = (false, None, None);
    let mut user_dir = PathBuf::from("cal3ds-user");
    let mut settings = Settings {
        use_cpu_jit: false,
        graphics_api: GraphicsApi::Software,
        output_type: SinkType::Null,
        frame_limit: 0.0,
        // What the time and the load of this PC would change from run to run.
        init_clock: InitClock::FixedTime,
        init_ticks_type: InitTicks::Fixed,
        deterministic_async_operations: true,
        enable_realtime_audio: false,
        // Which work for the right eye is left out is learnt while the game runs, so its image in memory differs.
        disable_right_eye_render: false,
        async_shader_compilation: false,
        ..Settings::default()
    };
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(USAGE);
        match arg.to_str() {
            Some("--frames") => frames = value()?.to_string_lossy().parse()?,
            Some("--every") => every = value()?.to_string_lossy().parse::<u64>()?.max(1),
            Some("--input") => input = Some(PathBuf::from(value()?)),
            Some("--screenshot") => picture = Some(PathBuf::from(value()?)),
            Some("--user") => user_dir = value()?.into(),
            Some("--set") => set(&mut settings, &value()?.to_string_lossy())?,
            Some("--round-trip") => round_trip = value()?.to_string_lossy().parse()?,
            Some("--record") => record = Some(PathBuf::from(value()?)),
            Some("--runner") => nce_runner = Some(PathBuf::from(value()?)),
            Some("--other-model") => other_model = true,
            Some(option) if option.starts_with("--") => return Err(USAGE.into()),
            _ if dump.is_none() => dump = Some(PathBuf::from(arg)),
            _ => return Err(USAGE.into()),
        }
    }
    let dump = dump.ok_or(USAGE)?;
    logging::init(LogConfig { file: None, filter: settings.log_filter.clone(), regex: String::new(), instant: false });
    logging::set_console_enabled(true);
    let steps = input.map(std::fs::read_to_string).transpose()?.map_or(Ok(Vec::new()), |text| parse_script(&text))?;
    let host = Arc::new(Script { steps, username: "Calamansi".into(), ..Script::default() });
    let request = OpenRequest {
        dump,
        game_card: None,
        cache_dir: user_dir.join("cache"),
        user_dir,
        bundled_mods: None,
        settings: Arc::new(settings.clone()),
        driver: None,
        start_state: None,
        nce_runner,
        room: None,
        movie: None,
    };
    let mut backend = Backend::open(request, host.clone(), [None, None])?;
    let mut good = true;
    while good && host.frame.load(Relaxed) < frames {
        let frame = host.frame.load(Relaxed);
        good = run_frames(&mut backend, &host, every.min(frames - frame));
        if every < frames {
            let frame = host.frame.load(Relaxed);
            let path = picture.as_ref().map(|path| path.with_extension(format!("{frame}.png")));
            let shot = take_picture(&backend, path.as_deref())?;
            println!("{frame}: {}", shot.unwrap_or_default());
        }
    }

    if let Some(path) = record {
        let mut last = InputState::default();
        let seen = host.seen.lock();
        let changes = seen.iter().filter(|(_, input)| std::mem::replace(&mut last, **input) != **input);
        std::fs::write(path, changes.map(|(frame, input)| write_step(*frame, input) + "\n").collect::<String>())?;
    }
    if good && round_trip > 0 {
        let state = state_of(&mut backend, &host);
        let at = host.frame.load(Relaxed);
        if other_model {
            backend.apply_settings(Arc::new(Settings { is_new_3ds: !settings.is_new_3ds, ..settings }));
            backend.reset()?;
            run_frames(&mut backend, &host, 1);
        }
        // Twice the same way: after a load, because that starts the clock of the DSP anew.
        let mut after = || {
            backend.read_state(StateMode::SaveState, &state)?;
            host.frame.store(at, Relaxed);
            host.ticks.store(backend.machine().timing.global_ticks(), Relaxed);
            let runs = run_frames(&mut backend, &host, round_trip);
            Ok::<_, Box<dyn Error>>((runs, hash(&state_of(&mut backend, &host)), take_picture(&backend, None)?))
        };
        let (first, second) = (after()?, after()?);
        good = first == second && first.0;
        if good {
            println!("round trip: the same");
        } else {
            println!("round trip: NOT the same\n{first:?}\n{second:?}");
        }
    }

    println!("frames: {}", host.frame.load(Relaxed));
    let shot = take_picture(&backend, picture.as_deref())?;
    println!("screens: {}", shot.unwrap_or_else(|| "the renderer gives no picture".into()));
    Ok(good)
}

fn main() -> ExitCode {
    let result = run();
    logging::stop();
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(2),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_scripts() {
        let steps = parse_script("# comment\n130 -\n\n120 a+UP circle=-1,0.5 touch=160,120\n").unwrap();
        let input = InputState {
            buttons: buttons::A | buttons::UP,
            circle: [-1.0, 0.5],
            touch: Some([160, 120]),
            ..InputState::default()
        };
        assert_eq!(steps, [(120, input), (130, InputState::default())]);
        assert_eq!(parse_step(&write_step(120, &input)), Some((120, input)));
        assert_eq!(write_step(130, &InputState::default()), "130 -");
        let host = Script { steps, ..Script::default() };
        for (frame, want) in [(119, InputState::default()), (125, input), (131, InputState::default())] {
            host.frame.store(frame, Relaxed);
            assert_eq!(host.input(), want);
        }
        for wrong in ["A", "1 Q", "1 touch=1", "1 stick=1,2"] {
            assert!(parse_script(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn settings_by_name() {
        let mut settings = Settings::default();
        set(&mut settings, "is_new_3ds=false").unwrap();
        assert!(!settings.is_new_3ds);
        assert!(set(&mut settings, "is_new_3ds=perhaps").is_err() && set(&mut settings, "nothing=1").is_err());
    }
}
