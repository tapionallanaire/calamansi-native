// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-cheats-movie-y2r`: Gateway cheats, CTM movies and the Y2R converter.
// Ported from azahar-rf src/core/movie.cpp and movie.h. Copyright Citra / Azahar Emulator Project contributors.
//!
//! CTM movies: records what `hid` and `ir` give the guest, or replaces it. An extension of the machine; the services
//! call the `handle_*` methods with what they are about to write.
//!
//! The clock and the first tick are part of a movie, and they are needed before there is a machine. So a movie starts in
//! two steps: [`Movie::prepare_recording`] or [`Movie::prepare_playback`] before the boot, which asks for
//! [`Movie::start_time`], and [`Movie::record`] or [`Movie::play`] once the title is loaded.

use bytemuck::{Pod, Zeroable};
use cal3ds_api::settings::InitClock;
use cal3ds_api::{Settings, State, StateError, StateReader, StateWriter};
use cal3ds_common::files;
use cal3ds_common::math::unix_time;
use cal3ds_common::settings::build;
use cal3ds_kernel::timing::{REFRESH_HZ, initial_ticks};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u32)]
pub enum PlayMode {
    #[default]
    None,
    Recording,
    Playing,
    Finished,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Validation {
    Ok,
    OtherRevision,
    OtherInputCount,
    Invalid,
}

#[derive(Clone, Debug)]
pub struct Metadata {
    pub program_id: u64,
    pub author: String,
    pub rerecords: u32,
    pub inputs: u64,
}

const MAGIC: [u8; 4] = *b"CTM\x1B";
const HEADER_SIZE: usize = 256;

#[repr(C, packed)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Header {
    magic: [u8; 4],
    program_id: u64,
    /// Commit of the build that made the movie.
    revision: [u8; 20],
    /// What the console's clock shows at the start.
    clock_init_time: u64,
    /// Names the save states that belong to the movie.
    id: u64,
    author: [u8; 32],
    rerecords: u32,
    /// Updates of the pad. 0 in movies of old versions.
    inputs: u64,
    base_ticks: i64,
    reserved: [[u8; 12]; 13],
}
const _: () = assert!(size_of::<Header>() == HEADER_SIZE);

impl Header {
    /// `None` also for a file with nothing behind the header.
    fn read(file: &[u8]) -> Option<(Self, &[u8])> {
        let (header, input) = file.split_at_checked(HEADER_SIZE)?;
        let header: Self = bytemuck::pod_read_unaligned(header);
        (header.magic == MAGIC && !input.is_empty()).then_some((header, input))
    }
    fn author(&self) -> String {
        let end = self.author.iter().position(|&byte| byte == 0).unwrap_or(self.author.len());
        String::from_utf8_lossy(&self.author[..end]).into_owned()
    }
    /// A build that does not know its commit cannot say that it is the same.
    fn is_of(&self, revision: Option<[u8; 20]>) -> bool {
        let same = Some(self.revision) == revision;
        if !same {
            // Not the name of this emulator: the movie may be one of Citra.
            log::warn!("This movie was created on a different version of Citra, playback may desync");
        }
        same
    }
}
fn own_revision() -> Option<[u8; 20]> {
    parse_revision(build::REVISION)
}
fn parse_revision(hex: &str) -> Option<[u8; 20]> {
    let mut bytes = [0; 20];
    if hex.len() != 40 || !hex.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..][..2], 16).ok()?;
    }
    Some(bytes)
}
fn read_header(path: &Path) -> io::Result<Header> {
    let file = files::read(path)?;
    let (header, _) = Header::read(&file).ok_or(io::ErrorKind::InvalidData)?;
    Ok(header)
}

/// Type of a record, its first byte. Six bytes follow, little endian; what a type does not use is 0.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
enum Kind {
    /// Buttons as in HID, circle pad x and y. This one counts as an input.
    PadAndCircle,
    /// x, y, and a byte for whether the screen is touched.
    Touch,
    /// x, y, z.
    Accelerometer,
    Gyroscope,
    /// C-stick x and y, a byte each for ZL and ZR.
    IrRst,
    /// The buttons' byte of the answer in place of its header, then the C-stick as in the answer.
    ExtraHid,
}
const RECORD_SIZE: usize = 7;
type Record = [u8; RECORD_SIZE - 1];

fn words([a, b, c]: [u16; 3]) -> Record {
    bytemuck::cast([a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes()])
}
fn from_words(record: Record) -> [u16; 3] {
    bytemuck::cast::<_, [[u8; 2]; 3]>(record).map(u16::from_le_bytes)
}

/// A torn record at the end does not count.
fn count_inputs(input: &[u8]) -> u64 {
    input.as_chunks::<RECORD_SIZE>().0.iter().filter(|record| record[0] == Kind::PadAndCircle as u8).count() as u64
}

/// The buttons that a movie has. The others, such as the directions of the circle pad, follow from the rest.
const PAD_BUTTONS: u32 = 0x3FFF;
const ZL: u32 = 1 << 14;
const ZR: u32 = 1 << 15;

pub struct Movie {
    mode: PlayMode,
    path: Option<PathBuf>,
    /// As in the file, cut off after 32 bytes.
    author: [u8; 32],
    /// Seconds since 1970. 0: none.
    init_time: u64,
    /// -1: none.
    base_ticks: i64,
    input: Vec<u8>,
    /// Place in `input` of the next record.
    next: usize,
    current_input: u64,
    /// Of a movie that is played.
    total_input: u64,
    /// 0: none.
    id: u64,
    program_id: u64,
    rerecords: u32,
    read_only: bool,
    on_finished: Option<Box<dyn FnMut() + Send>>,
}

impl State for Movie {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"MOVI", 1, |w| {
            // What makes save states useful for tool-assisted runs.
            w.pod(&(self.next as u64));
            w.pod(&self.current_input);
            w.slice(&self.input);
            w.pod(&self.init_time);
            w.pod(&self.base_ticks);
            w.pod(&self.id);
            w.flag(self.mode == PlayMode::Finished);
        });
    }
    /// In read-only mode the movie goes on from the state. Otherwise recording does, which makes it a rerecording. The
    /// state has to be one of this movie.
    ///
    /// As in the C++, a state from the playback of a read-only movie does not load: it holds the whole movie, which counts
    /// as being from the future. Those of its recording do.
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let (next, current_input, input, init_time, base_ticks, id, finished) = r.section(*b"MOVI", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            Ok((r.pod::<u64>()?, r.pod()?, r.vec::<u8>()?, r.pod()?, r.pod()?, r.pod::<u64>()?, r.flag()?))
        })?;
        if id != self.id {
            return Err(StateError::Invalid(if id == 0 {
                "You must close your movie to load this state"
            } else {
                "You must load the same movie to load this state"
            }));
        }
        let next = usize::try_from(next).ok().filter(|next| *next <= input.len());
        let next = next.ok_or(StateError::Invalid("the movie in the state ends too early"))?;

        if id != 0 && !finished && self.read_only {
            if self.mode == PlayMode::Recording {
                // The error is in the log. Loading goes on, as in the C++.
                let _ = self.save_file();
            }
            if input.len() >= self.input.len() {
                return Err(StateError::Invalid("Future event savestate not allowed in R/O mode"));
            }
            if !self.input.starts_with(&input) {
                return Err(StateError::Invalid("Timeline mismatch not allowed in R/O mode"));
            }
        }

        (self.next, self.current_input) = (next, current_input);
        (self.init_time, self.base_ticks) = (init_time, base_ticks);
        if id == 0 {
            return Ok(());
        }
        if !self.read_only {
            self.input = input;
        }
        if finished {
            self.mode = PlayMode::Finished;
        } else if self.read_only {
            self.mode = PlayMode::Playing;
            self.total_input = count_inputs(&self.input);
        } else {
            self.mode = PlayMode::Recording;
            self.rerecords = self.rerecords.wrapping_add(1);
        }
        Ok(())
    }
}

impl Movie {
    pub fn new() -> Self {
        Self {
            mode: PlayMode::None,
            path: None,
            author: [0; 32],
            init_time: 0,
            base_ticks: -1,
            input: Vec::new(),
            next: 0,
            current_input: 0,
            total_input: 0,
            id: 0,
            program_id: 0,
            rerecords: 1,
            read_only: true,
            on_finished: None,
        }
    }
    pub fn metadata(path: &Path) -> io::Result<Metadata> {
        let header = read_header(path)?;
        Ok(Metadata {
            program_id: header.program_id,
            author: header.author(),
            rerecords: header.rerecords,
            inputs: header.inputs,
        })
    }
    pub fn validate(path: &Path) -> Validation {
        log::info!("Validating Movie file '{}'", path.display());
        files::read(path).map_or(Validation::Invalid, |file| Self::validate_file(&file, own_revision()))
    }
    fn validate_file(file: &[u8], revision: Option<[u8; 20]>) -> Validation {
        let Some((header, input)) = Header::read(file) else {
            log::error!("Playback file does not have valid header");
            return Validation::Invalid;
        };
        if !header.is_of(revision) {
            Validation::OtherRevision
        } else if header.inputs != 0 && header.inputs != count_inputs(input) {
            Validation::OtherInputCount
        } else {
            Validation::Ok
        }
    }

    /// Before the boot of a title that a movie will be recorded of: clock and first tick, for [`Self::start_time`].
    pub fn prepare_recording(&mut self, settings: &Settings) {
        self.init_time = match settings.init_clock {
            InitClock::SystemTime => {
                const DAY: i64 = 86_400;
                // The settings screen stores days with their sign, and the time of day goes forward from there.
                let offset = settings.init_time_offset;
                let offset = offset / DAY * DAY + (offset % DAY).abs();
                unix_time().as_secs().wrapping_add_signed(offset)
            }
            InitClock::FixedTime => settings.init_time,
        };
        self.base_ticks = initial_ticks(settings);
    }
    /// The same for a movie that will be played. A file that is none changes nothing; [`Self::play`] tells of it.
    pub fn prepare_playback(&mut self, path: &Path) {
        if let Ok(header) = read_header(path) {
            (self.init_time, self.base_ticks) = (header.clock_init_time, header.base_ticks);
        }
    }

    /// Plays a movie of another version too: [`Self::validate`] is for asking the user before.
    pub fn play(&mut self, path: &Path) -> io::Result<()> {
        log::info!("Loading Movie for playback");
        let failed = |error: &io::Error| log::error!("Failed to playback movie '{}': {error}", path.display());
        let file = files::read(path).inspect_err(failed)?;
        let read = Header::read(&file).ok_or(io::Error::from(io::ErrorKind::InvalidData));
        let (header, input) = read.inspect_err(failed)?;
        header.is_of(own_revision());

        self.mode = PlayMode::Playing;
        self.path = Some(path.into());
        self.author = header.author;
        self.rerecords = header.rerecords;
        self.total_input = header.inputs;
        self.input = input.into();
        (self.next, self.current_input) = (0, 0);
        self.id = header.id;
        self.program_id = header.program_id;
        log::info!("Loaded Movie, ID: {:016X}", { header.id });
        Ok(())
    }
    /// Nothing is written before [`Self::save_file`] or [`Self::stop`]. [`Self::set_program`] says of which title it is.
    pub fn record(&mut self, path: &Path, author: &str) {
        self.mode = PlayMode::Recording;
        self.path = Some(path.into());
        self.author = [0; 32];
        let len = author.len().min(self.author.len());
        self.author[..len].copy_from_slice(&author.as_bytes()[..len]);
        self.rerecords = 1;
        // Only has to differ from other movies, and 0 means none.
        self.id = getrandom::u64().unwrap_or_else(|_| unix_time().as_nanos() as u64).max(1);
        log::info!("Enabling Movie recording, ID: {:016X}", self.id);
    }
    /// The title of a recording, for the header.
    pub fn set_program(&mut self, title_id: u64) {
        self.program_id = title_id;
    }
    /// The default is on. See [`State::load`] of this for what it does.
    pub fn set_read_only(&mut self, on: bool) {
        self.read_only = on;
    }
    /// Called on the emulation thread when a movie has been played to its end.
    pub fn on_finished(&mut self, call: impl FnMut() + Send + 'static) {
        self.on_finished = Some(Box::new(call));
    }
    /// The movie as it is now. Errors are logged too.
    pub fn save_file(&self) -> io::Result<()> {
        let path = self.path.as_deref().ok_or(io::ErrorKind::NotFound)?;
        log::info!("Saving recorded movie to '{}'", path.display());
        let header = Header {
            magic: MAGIC,
            program_id: self.program_id,
            revision: own_revision().unwrap_or_default(),
            clock_init_time: self.init_time,
            id: self.id,
            author: self.author,
            rerecords: self.rerecords,
            inputs: count_inputs(&self.input),
            base_ticks: self.base_ticks,
            reserved: Zeroable::zeroed(),
        };
        files::write_atomic(path, &[bytemuck::bytes_of(&header), &self.input].concat())
            .inspect_err(|error| log::error!("Error saving movie: {error}"))
    }
    /// Closes the movie; a recording is saved first.
    pub fn stop(&mut self) {
        if self.mode == PlayMode::Recording {
            let _ = self.save_file();
        }
        let (read_only, on_finished) = (self.read_only, self.on_finished.take());
        *self = Self { read_only, on_finished, ..Self::new() };
    }
    pub fn mode(&self) -> PlayMode {
        self.mode
    }
    /// Of the movie that is open, for save states of its own.
    pub fn id(&self) -> Option<u64> {
        (self.id != 0).then_some(self.id)
    }
    /// Current and total input, in frames of the screen. The total is that of a movie that is played.
    pub fn progress(&self) -> (u64, u64) {
        // The pad is updated 234 times per second.
        let frames = |inputs: u64| (inputs as f64 / 234.0 * REFRESH_HZ).round_ties_even() as u64;
        (frames(self.current_input), frames(self.total_input))
    }
    /// The clock the title starts with, in seconds since 1970, and its first tick, so that a run repeats. A clock of 0 and
    /// a negative tick are in no movie that was recorded here, and mean that the settings decide.
    pub fn start_time(&self) -> Option<(u64, i64)> {
        (self.init_time != 0 || self.base_ticks >= 0).then_some((self.init_time, self.base_ticks))
    }

    /// Records what `now` says, or returns what the movie has in its place.
    fn handle(&mut self, kind: Kind, now: impl FnOnce() -> Record) -> Option<Record> {
        match self.mode {
            PlayMode::Playing => {
                let record = self.read(kind);
                if self.next + RECORD_SIZE > self.input.len() {
                    log::info!("Playback finished");
                    self.mode = PlayMode::Finished;
                    if let Some(call) = &mut self.on_finished {
                        call();
                    }
                }
                record
            }
            PlayMode::Recording => {
                // After a state was loaded, what came later in the old recording goes.
                self.input.truncate(self.next);
                self.input.push(kind as u8);
                self.input.extend(now());
                self.next = self.input.len();
                self.current_input += u64::from(kind == Kind::PadAndCircle);
                None
            }
            PlayMode::None | PlayMode::Finished => None,
        }
    }
    fn read(&mut self, kind: Kind) -> Option<Record> {
        // Only a file without a single whole record gets here without one.
        let (&found, record) = self.input.get(self.next..self.next + RECORD_SIZE)?.split_first()?;
        self.next += RECORD_SIZE;
        self.current_input += u64::from(kind == Kind::PadAndCircle);
        if found != kind as u8 {
            log::error!("Expected to read type {kind:?}, but found {found}. Your playback will be out of sync");
            return None;
        }
        record.try_into().ok()
    }

    pub fn handle_pad(&mut self, pad: &mut u32, circle: &mut (i16, i16)) {
        let now = || words([(*pad & PAD_BUTTONS) as u16, circle.0 as u16, circle.1 as u16]);
        if let Some([buttons, x, y]) = self.handle(Kind::PadAndCircle, now).map(from_words) {
            *pad = *pad & !PAD_BUTTONS | u32::from(buttons) & PAD_BUTTONS;
            *circle = (x as i16, y as i16);
        }
    }
    /// Position and whether the screen is touched.
    pub fn handle_touch(&mut self, touch: &mut (u16, u16, bool)) {
        let now = || words([touch.0, touch.1, touch.2.into()]);
        if let Some([x, y, touched]) = self.handle(Kind::Touch, now).map(from_words) {
            // Seven bits, as in the memory that HID shares with the game.
            *touch = (x, y, touched & 0x7F != 0);
        }
    }
    pub fn handle_accelerometer(&mut self, value: &mut [i16; 3]) {
        self.handle_motion(Kind::Accelerometer, value);
    }
    pub fn handle_gyroscope(&mut self, value: &mut [i16; 3]) {
        self.handle_motion(Kind::Gyroscope, value);
    }
    fn handle_motion(&mut self, kind: Kind, value: &mut [i16; 3]) {
        if let Some(axes) = self.handle(kind, || words(value.map(|axis| axis as u16))) {
            *value = from_words(axes).map(|axis| axis as i16);
        }
    }
    pub fn handle_ir_rst(&mut self, pad: &mut u32, c_stick: &mut (i16, i16)) {
        let now = || {
            let held = |button| u16::from(*pad & button != 0);
            words([c_stick.0 as u16, c_stick.1 as u16, held(ZL) | held(ZR) << 8])
        };
        if let Some([x, y, buttons]) = self.handle(Kind::IrRst, now).map(from_words) {
            *c_stick = (x as i16, y as i16);
            *pad &= !(ZL | ZR);
            *pad |= if buttons & 1 != 0 { ZL } else { 0 } | if buttons & 0x100 != 0 { ZR } else { 0 };
        }
    }
    /// The six bytes a Circle Pad Pro answers: its header, 12 bits each of C-stick x and y, battery and buttons, and one
    /// that nobody knows. The first and the last are not in a movie.
    pub fn handle_extra_hid(&mut self, response: &mut [u8; 6]) {
        let [_, stick @ .., buttons, _] = *response;
        let now = || [buttons, stick[0], stick[1], stick[2], 0, 0];
        if let Some([buttons, a, b, c, ..]) = self.handle(Kind::ExtraHid, now) {
            response[1..5].copy_from_slice(&[a, b, c, buttons]);
        }
    }
}

impl Default for Movie {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
