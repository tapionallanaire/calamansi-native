//! The microphone and the cameras of the console, from the phone's. Both are open only while a game
//! uses them and the player allowed it: a game that starts to shows in `wanted`, the app asks for the
//! permission then, and answers with `allow`.

use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::Arc;
use zakuro_core::camera::{Camera, Fit, Picture};
use zakuro_core::microphone::Microphone;
use zakuro_core::System;

pub const MICROPHONE: u32 = 1;
pub const CAMERA: u32 = 2;

static WANTED: AtomicU32 = AtomicU32::new(0);
static ALLOWED: AtomicU32 = AtomicU32::new(0);
static LATEST: Mutex<Option<Arc<Picture>>> = Mutex::new(None);

/// What the running game listens to or looks through right now, a bit each.
pub fn wanted() -> u32 {
    WANTED.load(Relaxed)
}

/// What the player lets games use, a bit each. What is taken back closes at once.
pub fn allow(captures: u32) {
    ALLOWED.store(captures, Relaxed);
}

fn want(capture: u32, on: bool) {
    match on {
        true => WANTED.fetch_or(capture, Relaxed),
        false => WANTED.fetch_and(!capture, Relaxed),
    };
}

/// Gives a session the phone's microphone and cameras.
pub fn attach(system: &mut System) {
    WANTED.store(0, Relaxed);
    system.microphone = Some(Box::new(PhoneMicrophone::default()));
    system.camera = Some(Box::new(PhoneCamera));
}

struct PhoneCamera;

impl Camera for PhoneCamera {
    fn capturing(&mut self, on: bool) {
        want(CAMERA, on);
        if !on {
            *LATEST.lock() = None;
        }
    }

    fn picture(&mut self) -> Option<Arc<Picture>> {
        LATEST.lock().clone()
    }
}

impl Drop for PhoneCamera {
    fn drop(&mut self) {
        self.capturing(false);
    }
}

/// A camera's picture as Android gives it, YUV_420_888: a plane of brightness and two of colour at half
/// the size, each with its own way of laying out rows, and how far it is turned.
pub struct YuvPicture<'a> {
    pub y: &'a [u8],
    pub u: &'a [u8],
    pub v: &'a [u8],
    pub y_stride: usize,
    pub uv_stride: usize,
    pub uv_step: usize,
    pub width: usize,
    pub height: usize,
    /// Degrees clockwise it has to be turned to be upright.
    pub turn: u32,
}

impl YuvPicture<'_> {
    /// Upright, in red, green and blue. None when the planes are smaller than their sizes say.
    fn upright(&self) -> Option<Picture> {
        let (width, height) = (self.width, self.height);
        if width == 0 || height == 0 || width > 4096 || height > 4096 {
            return None;
        }
        let sideways = matches!(self.turn, 90 | 270);
        let (out_width, out_height) = if sideways { (height, width) } else { (width, height) };
        let mut rgb = Vec::with_capacity(width * height * 3);
        for row in 0..out_height {
            for column in 0..out_width {
                let (x, y) = match self.turn {
                    90 => (row, height - 1 - column),
                    180 => (width - 1 - column, height - 1 - row),
                    270 => (width - 1 - row, column),
                    _ => (column, row),
                };
                let color = (y / 2).checked_mul(self.uv_stride)?.checked_add((x / 2).checked_mul(self.uv_step)?)?;
                let bright = y.checked_mul(self.y_stride)?.checked_add(x)?;
                rgb.extend(from_yuv(*self.y.get(bright)?, *self.u.get(color)?, *self.v.get(color)?));
            }
        }
        Some(Picture { width: out_width as u32, height: out_height as u32, rgb, fit: Fit::Fill })
    }
}

/// Red, green and blue of a camera's Y, U and V, ITU-R BT.601 with Y from 16 to 235.
fn from_yuv(y: u8, u: u8, v: u8) -> [u8; 3] {
    let (y, u, v) = (1.164 * (f32::from(y) - 16.0), f32::from(u) - 128.0, f32::from(v) - 128.0);
    let byte = |value: f32| value.round().clamp(0.0, 255.0) as u8;
    [byte(y + 1.596 * v), byte(y - 0.392 * u - 0.813 * v), byte(y + 2.017 * u)]
}

/// Takes in what the phone's camera sees, while a game looks.
pub fn camera_picture(picture: &YuvPicture<'_>) {
    if wanted() & CAMERA == 0 {
        return;
    }
    match picture.upright() {
        Some(picture) => *LATEST.lock() = Some(Arc::new(picture)),
        None => log::warn!("a picture of the camera is not what it says it is"),
    }
}

/// How far behind the microphone a game may fall, in seconds, before the oldest goes, down to KEEP.
const MOST: f64 = 0.25;
const KEEP: f64 = 0.05;

/// What the microphone heard and the game has not, one channel at the microphone's rate.
#[derive(Default)]
struct Heard {
    samples: VecDeque<f32>,
    /// Samples a second, none until it is open.
    rate: f64,
}

#[derive(Default)]
struct PhoneMicrophone {
    sampling: bool,
    heard: Arc<Mutex<Heard>>,
    /// Whether the thread listening should go on, while there is one.
    listening: Option<Arc<AtomicBool>>,
    /// Where between the first two samples heard the next one read falls.
    position: f64,
}

impl PhoneMicrophone {
    /// Opens or closes the microphone, as the game and the player want it now.
    fn follow(&mut self) {
        let on = self.sampling && ALLOWED.load(Relaxed) & MICROPHONE != 0;
        // the thread closed it itself when the player went elsewhere or the microphone went away
        self.listening.take_if(|running| !running.load(Relaxed));
        match (on, &self.listening) {
            (true, None) => {
                let running = Arc::new(AtomicBool::new(true));
                let (heard, keep) = (self.heard.clone(), running.clone());
                match std::thread::Builder::new().name("microphone".into()).spawn(move || listen(&heard, &keep)) {
                    Ok(_) => self.listening = Some(running),
                    Err(error) => log::warn!("could not start listening to the microphone, {error}"),
                }
            }
            (false, Some(running)) => {
                running.store(false, Relaxed);
                self.listening = None;
                // the thread still going keeps the old one
                self.heard = Arc::default();
                self.position = 0.0;
            }
            _ => {}
        }
    }
}

impl Microphone for PhoneMicrophone {
    fn sampling(&mut self, on: bool) {
        self.sampling = on;
        want(MICROPHONE, on);
        self.follow();
    }

    fn read(&mut self, rate: f64, out: &mut [f32]) {
        self.follow();
        self.position = take(&mut self.heard.lock(), self.position, rate, out);
    }
}

impl Drop for PhoneMicrophone {
    fn drop(&mut self) {
        self.sampling(false);
    }
}

/// Fills `out` with what was heard at `rate` samples a second, from `position` between the first two,
/// with silence where nothing was heard yet. Drops what is used, and the oldest when the game fell too
/// far behind, and gives where it got to.
fn take(heard: &mut Heard, mut position: f64, rate: f64, out: &mut [f32]) -> f64 {
    if heard.rate <= 0.0 || rate <= 0.0 {
        out.fill(0.0);
        return 0.0;
    }
    if heard.samples.len() as f64 > heard.rate * MOST {
        let excess = heard.samples.len() - (heard.rate * KEEP) as usize;
        heard.samples.drain(..excess);
        position = 0.0;
    }
    let step = heard.rate / rate;
    for sample in out.iter_mut() {
        let first = position as usize;
        let (Some(&a), Some(&b)) = (heard.samples.get(first), heard.samples.get(first + 1)) else {
            // the game is ahead of the microphone
            *sample = 0.0;
            continue;
        };
        *sample = a + (b - a) * position.fract() as f32;
        position += step;
    }
    let used = (position as usize).min(heard.samples.len());
    heard.samples.drain(..used);
    position - used as f64
}

#[cfg(not(target_os = "android"))]
fn listen(_heard: &Mutex<Heard>, _running: &AtomicBool) {
    log::warn!("there is no way to open a microphone on this system");
}

/// Opens the phone's microphone and keeps what it hears while `running` stays set.
#[cfg(target_os = "android")]
fn listen(heard: &Mutex<Heard>, running: &AtomicBool) {
    let Some(stream) = aaudio::Input::open() else {
        log::warn!("the microphone can't be opened");
        return;
    };
    let rate = f64::from(stream.rate());
    heard.lock().rate = rate;
    log::info!("the microphone is on, at {rate} Hz");
    let mut buffer = [0i16; 1024];
    while running.load(Relaxed) {
        // a game paused in the background reads nothing, and the microphone must not stay open for it
        if ALLOWED.load(Relaxed) & MICROPHONE == 0 {
            running.store(false, Relaxed);
            break;
        }
        let Some(read) = stream.read(&mut buffer) else {
            // unplugged or taken by another app: the game's next read opens the one there is now
            log::warn!("the microphone stopped");
            running.store(false, Relaxed);
            break;
        };
        let mut heard = heard.lock();
        heard.samples.extend(buffer[..read].iter().map(|&sample| f32::from(sample) / 32768.0));
        // a second at most waits, the game takes it far sooner
        let excess = heard.samples.len().saturating_sub(rate as usize);
        heard.samples.drain(..excess);
    }
    log::info!("the microphone is off");
}

#[cfg(target_os = "android")]
mod aaudio {
    use libloading::Library;
    use std::ffi::c_void;
    use std::ptr::null_mut;

    const INPUT: i32 = 1;
    const PCM_I16: i32 = 1;
    const SHARED: i32 = 1;

    type Get = unsafe extern "C" fn(*mut c_void) -> i32;
    type Set = unsafe extern "C" fn(*mut c_void, i32);
    type Open = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32;
    type Read = unsafe extern "C" fn(*mut c_void, *mut c_void, i32, i64) -> i32;

    /// The phone's microphone, one channel of 16 bit samples.
    pub struct Input {
        stream: *mut c_void,
        rate: Get,
        read: Read,
        close: Get,
        _library: Library,
    }

    impl Input {
        pub fn open() -> Option<Input> {
            // SAFETY: the system's library, whose functions have these signatures since Android 8
            unsafe {
                let library = Library::new("libaaudio.so").ok()?;
                let create = *library.get::<unsafe extern "C" fn(*mut *mut c_void) -> i32>(b"AAudio_createStreamBuilder\0").ok()?;
                let direction = *library.get::<Set>(b"AAudioStreamBuilder_setDirection\0").ok()?;
                let format = *library.get::<Set>(b"AAudioStreamBuilder_setFormat\0").ok()?;
                let channels = *library.get::<Set>(b"AAudioStreamBuilder_setChannelCount\0").ok()?;
                let sharing = *library.get::<Set>(b"AAudioStreamBuilder_setSharingMode\0").ok()?;
                let open = *library.get::<Open>(b"AAudioStreamBuilder_openStream\0").ok()?;
                let delete = *library.get::<Get>(b"AAudioStreamBuilder_delete\0").ok()?;
                let start = *library.get::<Get>(b"AAudioStream_requestStart\0").ok()?;
                let rate = *library.get::<Get>(b"AAudioStream_getSampleRate\0").ok()?;
                let read = *library.get::<Read>(b"AAudioStream_read\0").ok()?;
                let close = *library.get::<Get>(b"AAudioStream_close\0").ok()?;
                let mut builder = null_mut();
                if create(&mut builder) != 0 || builder.is_null() {
                    return None;
                }
                direction(builder, INPUT);
                format(builder, PCM_I16);
                channels(builder, 1);
                sharing(builder, SHARED);
                let mut stream = null_mut();
                let opened = open(builder, &mut stream);
                delete(builder);
                if opened != 0 || stream.is_null() {
                    log::warn!("AAudio could not open an input stream: {opened}");
                    return None;
                }
                let input = Input { stream, rate, read, close, _library: library };
                (start(stream) == 0).then_some(input)
            }
        }

        pub fn rate(&self) -> i32 {
            // SAFETY: the stream is open until the drop
            unsafe { (self.rate)(self.stream) }
        }

        /// Waits up to 20 ms for samples, and gives how many came. None once the stream is gone.
        pub fn read(&self, into: &mut [i16]) -> Option<usize> {
            // SAFETY: the stream is open, and the buffer holds as many samples as it is told
            let read = unsafe { (self.read)(self.stream, into.as_mut_ptr().cast(), into.len() as i32, 20_000_000) };
            usize::try_from(read).ok()
        }
    }

    impl Drop for Input {
        fn drop(&mut self) {
            // SAFETY: opened in open, and closed only here
            unsafe { (self.close)(self.stream) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(samples: &[f32], rate: f64) -> Heard {
        Heard { samples: samples.iter().copied().collect(), rate }
    }

    #[test]
    fn the_microphone_is_read_at_the_games_rate() {
        let mut even = heard(&[0.0, 0.1, 0.2, 0.3, 0.4, 0.5], 32000.0);
        let mut out = [0.0; 2];
        assert_eq!(take(&mut even, 0.0, 16000.0, &mut out), 0.0);
        assert_eq!((out, even.samples.len()), ([0.0, 0.2], 2));
        // a rate between, whose samples fall between the microphone's
        let mut between = heard(&[0.0, 1.0, 0.0, 1.0, 0.0], 48000.0);
        let mut out = [0.0; 3];
        assert_eq!(take(&mut between, 0.0, 32000.0, &mut out), 0.5);
        assert_eq!((out, between.samples.len()), ([0.0, 0.5, 1.0], 1));
    }

    #[test]
    fn a_game_ahead_hears_silence_and_one_far_behind_only_the_latest() {
        let mut out = [1.0; 3];
        take(&mut heard(&[0.5], 100.0), 0.0, 100.0, &mut out);
        assert_eq!(out, [0.0; 3]);
        let mut behind = heard(&[0.0; 100].map(|_| 0.25), 100.0);
        take(&mut behind, 0.0, 100.0, &mut out);
        assert!(behind.samples.len() <= 5);
    }

    #[test]
    fn a_camera_picture_comes_out_upright_and_in_its_colours() {
        assert_eq!(from_yuv(16, 128, 128), [0; 3]);
        assert_eq!(from_yuv(235, 128, 128), [255; 3]);
        let [r, g, b] = from_yuv(81, 90, 240);
        assert!(r > 250 && g < 5 && b < 5, "{r} {g} {b}");
        // 4 by 2, white in its top left corner, rows of 6 and colours two apart
        let mut y = [16u8; 12];
        y[0] = 235;
        let picture = |turn| YuvPicture { y: &y, u: &[128; 4], v: &[128; 4], y_stride: 6, uv_stride: 4, uv_step: 2, width: 4, height: 2, turn };
        for (turn, size, white) in [(0, (4, 2), 0), (90, (2, 4), 1), (180, (4, 2), 7), (270, (2, 4), 6)] {
            let made = picture(turn).upright().unwrap();
            assert_eq!((made.width, made.height), size);
            let found: Vec<_> = made.rgb.chunks(3).enumerate().filter(|(_, p)| p[0] == 255).map(|(i, _)| i).collect();
            assert_eq!(found, [white], "turned by {turn}");
        }
        assert!(YuvPicture { y: &y[..7], ..picture(0) }.upright().is_none());
    }
}
