// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-cheats-movie-y2r`: tests of CTM movies. The C++ has none. Bytes in hexadecimal come from a program with
//! the structures and `Record` functions of `movie.cpp`.

use super::*;
use crate::hid::Hid;
use crate::services::testing::Rig;
use cal3ds_api::StateMode;
use cal3ds_api::host::{Host, HostEvent, InputState};
use cal3ds_api::settings::InitTicks;
use cal3ds_kernel::framework::install;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// A file that is gone after the test.
struct File(PathBuf);
impl File {
    fn new(name: &str) -> Self {
        Self(std::env::temp_dir().join(format!("cal3ds-movie-{}-{name}.ctm", std::process::id())))
    }
}
impl Drop for File {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn recording(file: &File) -> Movie {
    let mut movie = Movie::new();
    movie.record(&file.0, "Ann");
    movie
}
type Input = (u32, (i16, i16), (u16, u16, bool), [i16; 3], [i16; 3], u32, (i16, i16), [u8; 6]);
/// One record of each type, with values that depend on `seed`.
fn all(movie: &mut Movie, seed: u16) -> Input {
    let n = |k: u16| seed.wrapping_mul(0x9E37).wrapping_add(k.wrapping_mul(0x4321));
    let s = |k| n(k) as i16;
    let mut pad = u32::from(n(0)) & PAD_BUTTONS;
    let (mut circle, mut touch) = ((s(1), s(2)), (n(3), n(4), n(5) & 1 != 0));
    let (mut accelerometer, mut gyroscope) = ([s(6), s(7), s(8)], [s(9), s(10), s(11)]);
    let (mut shoulder, mut stick) = (u32::from(n(12)) & (ZL | ZR), (s(13), s(14)));
    let [a, b] = n(15).to_le_bytes();
    let mut answer = [0x10, a, b, a ^ b, !a, 0];
    movie.handle_pad(&mut pad, &mut circle);
    movie.handle_touch(&mut touch);
    movie.handle_accelerometer(&mut accelerometer);
    movie.handle_gyroscope(&mut gyroscope);
    movie.handle_ir_rst(&mut shoulder, &mut stick);
    movie.handle_extra_hid(&mut answer);
    (pad, circle, touch, accelerometer, gyroscope, shoulder, stick, answer)
}
fn save(movie: &Movie) -> Vec<u8> {
    let mut out = Vec::new();
    movie.save(&mut StateWriter::new(&mut out, StateMode::SaveState));
    out
}
fn load(movie: &mut Movie, state: &[u8]) -> Result<(), StateError> {
    movie.load(&mut StateReader::new(state, StateMode::SaveState))
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

#[test]
fn records_have_the_bytes_of_the_cpp() {
    let mut movie = recording(&File::new("bytes"));
    movie.handle_extra_hid(&mut [0x10, 0xBC, 0x5A, 0xF1, 0x7F, 0x99]);
    movie.handle_extra_hid(&mut [0x10, 0xBC, 0x5A, 0xF1, 0x9F, 0x99]);
    movie.handle_ir_rst(&mut 0xF000_8000, &mut (-2, 0x9C));
    movie.handle_ir_rst(&mut 0x4000, &mut (1, -1));
    // A, Y and bit 13. The directions of the circle pad are not in a movie.
    movie.handle_pad(&mut 0xF000_2801, &mut (-100, 5));
    movie.handle_touch(&mut (0x102, 0x304, true));
    movie.handle_accelerometer(&mut [1, -2, 3]);
    movie.handle_gyroscope(&mut [-1, 2, -3]);
    let records: Vec<String> = movie.input.chunks(RECORD_SIZE).map(hex).collect();
    assert_eq!(
        records,
        [
            "057FBC5AF10000",
            "059FBC5AF10000",
            "04FEFF9C000001",
            "040100FFFF0100",
            "0001289CFF0500",
            "01020104030100",
            "020100FEFF0300",
            "03FFFF0200FDFF",
        ]
    );
}

#[test]
fn the_header_has_the_layout_of_the_cpp() {
    let header = Header {
        magic: MAGIC,
        program_id: 0x0004_0000_0003_0800,
        revision: std::array::from_fn(|i| i as u8 + 1),
        clock_init_time: 0x1122_3344_5566_7788,
        id: 0xA1A2_A3A4_A5A6_A7A8,
        author: std::array::from_fn(|i| *b"Ann".get(i).unwrap_or(&0)),
        rerecords: 0xC1C2_C3C4,
        inputs: 0xD1D2_D3D4_D5D6_D7D8,
        base_ticks: 0x0102_0304_0506_0708,
        reserved: Zeroable::zeroed(),
    };
    let expected = "43544D1B00080300000004000102030405060708090A0B0C0D0E0F10111213148877665544332211A8A7A6A5A4A3A2A1\
                    416E6E0000000000000000000000000000000000000000000000000000000000C4C3C2C1D8D7D6D5D4D3D2D10807060504030201";
    assert_eq!(hex(bytemuck::bytes_of(&header)), format!("{expected:0<512}"));
}

#[test]
fn what_was_recorded_is_played() {
    let file = File::new("round-trip");
    let settings = Settings {
        init_clock: InitClock::FixedTime,
        init_time: 1_700_000_000,
        init_ticks_type: InitTicks::Fixed,
        init_ticks_override: 1234,
        ..Settings::default()
    };

    let mut movie = Movie::new();
    assert_eq!((movie.start_time(), movie.id()), (None, None));
    movie.prepare_recording(&settings);
    movie.record(&file.0, "An author with a name of more than 32 bytes");
    movie.set_program(0x0004_0000_0003_0800);
    let recorded: Vec<_> = (0..50).map(|seed| all(&mut movie, seed)).collect();
    let id = movie.id();
    assert_eq!(
        (movie.start_time(), id.is_some(), movie.mode()),
        (Some((1_700_000_000, 1234)), true, PlayMode::Recording)
    );
    movie.stop();
    assert_eq!((movie.start_time(), movie.id(), movie.mode()), (None, None, PlayMode::None));

    let written = std::fs::read(&file.0).unwrap();
    assert_eq!(written.len(), 256 + 50 * 6 * 7);
    let metadata = Movie::metadata(&file.0).unwrap();
    assert_eq!((metadata.program_id, metadata.rerecords, metadata.inputs), (0x0004_0000_0003_0800, 1, 50));
    assert_eq!(metadata.author, "An author with a name of more th");

    let ends = Arc::new(AtomicU32::new(0));
    let count = ends.clone();
    movie.on_finished(move || _ = count.fetch_add(1, Ordering::Relaxed));
    movie.prepare_playback(&file.0);
    movie.play(&file.0).unwrap();
    assert_eq!((movie.start_time(), movie.id(), movie.mode()), (Some((1_700_000_000, 1234)), id, PlayMode::Playing));
    assert_eq!(movie.progress(), (0, 13));
    // What the player does meanwhile does not matter.
    let played: Vec<_> = (0..50).map(|seed| all(&mut movie, !seed)).collect();
    assert_eq!(played, recorded);
    assert_eq!((movie.mode(), ends.load(Ordering::Relaxed), movie.progress()), (PlayMode::Finished, 1, (13, 13)));
    // The player has the pad again.
    assert_ne!(all(&mut movie, 77), all(&mut movie, 78));

    // Saved again, it is the same file.
    movie.save_file().unwrap();
    assert!(std::fs::read(&file.0).unwrap() == written);
}

/// The game sees the same pad in each update, whatever the player presses at the second run.
#[test]
fn hid_repeats_a_run() {
    struct Player(Mutex<(u64, InputState)>);
    impl Host for Player {
        fn input(&self) -> InputState {
            let (seed, input) = &mut *self.0.lock();
            *seed = seed.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
            let bits = *seed >> 32;
            input.buttons = bits as u32 & 0xFFF;
            input.circle = [(bits >> 12 & 0xFF) as f32 / 255.0, (bits >> 20 & 0xFF) as f32 / -255.0];
            *input
        }
        fn event(&self, _: HostEvent) {}
    }
    let run = |movie: Movie, seed| {
        let mut rig = Rig::new();
        rig.m.host = Arc::new(Player(Mutex::new((seed, InputState::default()))));
        rig.m.ext.insert(movie);
        install::<Hid>(&mut rig.m);
        let pads: Vec<u32> = (0..200)
            .map(|_| {
                rig.reply_after(5_000_000);
                rig.m.with::<Hid, _>(|hid, _| hid.pad()).unwrap()
            })
            .collect();
        (pads, *rig.m.ext.take::<Movie>().unwrap())
    };
    let file = File::new("hid");
    let (recorded, mut movie) = run(recording(&file), 1);
    movie.stop();
    movie.play(&file.0).unwrap();
    let (played, movie) = run(movie, 2);
    assert_eq!(played, recorded);
    assert!(recorded.windows(2).any(|pads| pads[0] != pads[1]));
    assert_eq!(movie.progress().0, movie.progress().1);
    let (other, _) = run(Movie::new(), 2);
    assert_ne!(other, recorded);
}

#[test]
fn a_record_of_another_type_is_skipped() {
    let file = File::new("types");
    let mut movie = recording(&file);
    movie.handle_touch(&mut (1, 2, true));
    movie.handle_pad(&mut 3, &mut (4, 5));
    movie.stop();
    movie.play(&file.0).unwrap();
    let (mut pad, mut circle) = (0xF000_0008, (9, 9));
    movie.handle_pad(&mut pad, &mut circle);
    assert_eq!((pad, circle, movie.mode()), (0xF000_0008, (9, 9), PlayMode::Playing));
    movie.handle_pad(&mut pad, &mut circle);
    assert_eq!((pad, circle, movie.mode()), (0xF000_0003, (4, 5), PlayMode::Finished));
}

#[test]
fn files_are_validated() {
    let file = File::new("validate");
    let mut movie = recording(&file);
    (0..3).for_each(|seed| _ = all(&mut movie, seed));
    movie.stop();
    let good = std::fs::read(&file.0).unwrap();
    let check = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut data = good.clone();
        data[12..32].fill(0xAB);
        change(&mut data);
        Movie::validate_file(&data, Some([0xAB; 20]))
    };
    assert_eq!(check(&|_| {}), Validation::Ok);
    assert_eq!(check(&|data| data[31] = 0), Validation::OtherRevision);
    assert_eq!(Movie::validate_file(&good, None), Validation::OtherRevision);
    assert_eq!(check(&|data| data[84] = 4), Validation::OtherInputCount);
    // Of an old version, which did not count.
    assert_eq!(check(&|data| data[84] = 0), Validation::Ok);
    // A torn record at the end is not counted.
    assert_eq!(check(&|data| data.extend([0, 1, 2])), Validation::Ok);
    assert_eq!(check(&|data| data[3] = 0), Validation::Invalid);
    assert_eq!(check(&|data| data.truncate(256)), Validation::Invalid);
    assert_eq!(check(&|data| data.truncate(100)), Validation::Invalid);

    let missing = File::new("missing");
    assert_eq!(Movie::validate(&missing.0), Validation::Invalid);
    assert!(Movie::metadata(&missing.0).is_err() && movie.play(&missing.0).is_err());
    movie.prepare_playback(&missing.0);
    assert_eq!((movie.mode(), movie.start_time()), (PlayMode::None, None));

    // Less than one record: the C++ ends the program.
    std::fs::write(&file.0, &good[..260]).unwrap();
    movie.play(&file.0).unwrap();
    let mut pad = 5;
    movie.handle_pad(&mut pad, &mut (0, 0));
    assert_eq!((pad, movie.mode()), (5, PlayMode::Finished));

    assert_eq!(parse_revision("UNKNOWN"), None);
    assert_eq!(parse_revision(&"0aF1".repeat(10)), Some(std::array::from_fn(|i| [0x0A, 0xF1][i % 2])));
}

#[test]
fn a_state_goes_on_with_the_movie() {
    let file = File::new("states");
    let mut movie = recording(&file);
    let recorded: Vec<_> = (0..4).map(|seed| all(&mut movie, seed)).collect();
    let state = save(&movie);
    let later: Vec<_> = (4..10).map(|seed| all(&mut movie, seed)).collect();
    let future = save(&movie);

    // Read-only: from the state on, the movie is played. The recording was saved before.
    load(&mut movie, &state).unwrap();
    assert_eq!((movie.mode(), Movie::metadata(&file.0).unwrap().inputs), (PlayMode::Playing, 10));
    assert_eq!(movie.progress(), (1, 3));
    assert_eq!((4..10).map(|_| all(&mut movie, 99)).collect::<Vec<_>>(), later);
    assert_eq!(movie.mode(), PlayMode::Finished);
    let finished = save(&movie);
    let error = StateError::Invalid("Future event savestate not allowed in R/O mode");
    assert_eq!(load(&mut movie, &future), Err(error));
    load(&mut movie, &state).unwrap();
    load(&mut movie, &finished).unwrap();
    assert_eq!(movie.mode(), PlayMode::Finished);

    // Not read-only: recorded again from there, and what came later is gone.
    movie.set_read_only(false);
    load(&mut movie, &state).unwrap();
    assert_eq!((movie.mode(), movie.rerecords), (PlayMode::Recording, 2));
    let again = all(&mut movie, 50);
    let forked = save(&movie);
    movie.save_file().unwrap();
    assert_eq!(Movie::metadata(&file.0).unwrap().inputs, 5);
    movie.play(&file.0).unwrap();
    let played: Vec<_> = (0..5).map(|_| all(&mut movie, 99)).collect();
    assert_eq!((&played[..4], &played[4]), (&recorded[..], &again));

    // A state of the first recording's later part is on another timeline now.
    movie.set_read_only(false);
    load(&mut movie, &forked).unwrap();
    (0..10).for_each(|seed| _ = all(&mut movie, seed));
    movie.set_read_only(true);
    let error = StateError::Invalid("Timeline mismatch not allowed in R/O mode");
    assert_eq!(load(&mut movie, &future), Err(error));
}

#[test]
fn a_state_belongs_to_its_movie() {
    let (none, mut movie) = (save(&Movie::new()), recording(&File::new("others")));
    all(&mut movie, 1);
    let state = save(&movie);
    let close = StateError::Invalid("You must close your movie to load this state");
    let same = StateError::Invalid("You must load the same movie to load this state");
    assert_eq!(load(&mut movie, &none), Err(close));
    assert_eq!(load(&mut Movie::new(), &state), Err(same));
    assert_eq!(load(&mut recording(&File::new("another")), &state), Err(same));
    assert_eq!(load(&mut Movie::new(), &none), Ok(()));
    // Nothing of a state that was refused stays.
    assert_eq!((movie.mode(), save(&movie)), (PlayMode::Recording, state));
}

#[test]
fn the_clock_of_a_recording_is_that_of_the_settings() {
    let now = || unix_time().as_secs();
    let mut settings = Settings::default();
    let mut movie = Movie::new();
    for (offset, seconds) in [(0, 0), (86_400 + 10, 86_410), (-86_400, -86_400), (-86_400 - 10, -86_390)] {
        settings.init_time_offset = offset;
        let before = now();
        movie.prepare_recording(&settings);
        let (time, ticks) = movie.start_time().unwrap();
        let range = before.wrapping_add_signed(seconds)..=now().wrapping_add_signed(seconds);
        assert!(range.contains(&time) && (0..1 << 32).contains(&ticks), "{offset}: {time} {ticks}");
    }
}
