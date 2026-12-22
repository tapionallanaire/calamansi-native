//! A run's inputs recorded to a file, or played back from one, for repeatable performance runs and
//! A/B checks: `ZAKURO_RECORD=<file>` and `ZAKURO_REPLAY=<file>`, usually as rows of
//! `<data_dir>/env/<TITLE_ID>.txt`. A relative path is in `data_dir`. A replay goes first when both are set.
//!
//! Both start at the game's boot with a known clock. Text typed in the software keyboard is not recorded.

use std::path::{Path, PathBuf};
use zakuro_core::replay::{Recorder, Replay};
use zakuro_core::services::hid::InputState;

enum Mode {
    Live,
    Playing(Replay),
    Recording(Recorder),
}

pub struct RunInputs {
    mode: Mode,
    frame: u64,
}

impl RunInputs {
    /// What the switches ask for, and the clock the console has to start at for it.
    pub fn from_env(data_dir: &Path) -> (Self, Option<u64>) {
        let file = |value: Option<std::ffi::OsString>| value.filter(|v| !v.is_empty()).map(|v| data_dir.join(v));
        Self::open(file(std::env::var_os("ZAKURO_REPLAY")), file(std::env::var_os("ZAKURO_RECORD")))
    }

    fn open(replay: Option<PathBuf>, record: Option<PathBuf>) -> (Self, Option<u64>) {
        let (mode, clock) = match (replay, record) {
            (Some(path), _) => match Replay::open(&path) {
                Ok(replay) => {
                    log::info!("replay: playing back {}", path.display());
                    let clock = replay.clock();
                    (Mode::Playing(replay), Some(clock))
                }
                Err(error) => {
                    log::warn!("replay: could not read {}, {error}", path.display());
                    (Mode::Live, None)
                }
            },
            (None, Some(path)) => {
                let clock = zakuro_core::memory::config::host_clock();
                match Recorder::create(&path, clock) {
                    Ok(recorder) => {
                        log::info!("replay: recording to {}", path.display());
                        (Mode::Recording(recorder), Some(clock))
                    }
                    Err(error) => {
                        log::warn!("replay: could not record to {}, {error}", path.display());
                        (Mode::Live, None)
                    }
                }
            }
            (None, None) => (Mode::Live, None),
        };
        (Self { mode, frame: 0 }, clock)
    }

    /// The input of the frame about to run: the recording's while one plays, else `live`.
    pub fn next(&mut self, live: InputState) -> InputState {
        let input = match &mut self.mode {
            Mode::Live => return live,
            Mode::Recording(recorder) => {
                recorder.record(live);
                live
            }
            Mode::Playing(replay) => {
                let input = replay.input(self.frame);
                if replay.finished() {
                    self.stop("the recording ended");
                }
                input
            }
        };
        self.frame += 1;
        input
    }

    /// Back to live input. A run that loaded a save state is not the one from boot any more.
    pub fn stop(&mut self, why: &str) {
        if !matches!(self.mode, Mode::Live) {
            log::info!("replay: stopped at frame {}, {why}; live input from here", self.frame);
            self.mode = Mode::Live;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zakuro_core::services::hid::PadState;

    fn pressing(buttons: PadState) -> InputState {
        InputState { buttons, ..InputState::default() }
    }

    #[test]
    fn a_recorded_run_plays_back_then_goes_live() {
        let path = std::env::temp_dir().join(format!("calamansi-inputs-{}.replay", std::process::id()));
        let (mut recording, clock) = RunInputs::open(None, Some(path.clone()));
        let run = [PadState::empty(), PadState::A, PadState::A, PadState::empty()];
        for buttons in run {
            assert_eq!(recording.next(pressing(buttons)).buttons, buttons);
        }
        recording.stop("a save state was loaded");
        recording.next(pressing(PadState::START));

        // a replay goes first, so the recording is not written over
        let (mut playing, played_clock) = RunInputs::open(Some(path.clone()), Some(path.clone()));
        assert!(clock.is_some());
        assert_eq!(played_clock, clock);
        for buttons in run {
            assert_eq!(playing.next(pressing(PadState::B)).buttons, buttons);
        }
        assert_eq!(playing.next(pressing(PadState::B)).buttons, PadState::B);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_recording_that_cannot_be_read_leaves_the_run_live() {
        let (mut inputs, clock) = RunInputs::open(Some(PathBuf::from("no such recording")), None);
        assert_eq!(clock, None);
        assert_eq!(inputs.next(pressing(PadState::X)).buttons, PadState::X);
    }
}
