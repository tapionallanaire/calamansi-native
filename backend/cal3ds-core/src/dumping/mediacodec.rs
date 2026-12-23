// SPDX-License-Identifier: GPL-3.0-or-later
//! Records with `AMediaCodec` and `AMediaMuxer` of Android. `libmediandk.so` is opened when a recording starts.
//!
//! The settings have names of FFmpeg. A recording is WebM with VP9 (or VP8) and Opus if they or the name of the file ask
//! for WebM, and MP4 with H.264 (or HEVC) and AAC otherwise. Options for encoders of FFmpeg mean nothing here.
//!
//! It is also built for tests elsewhere, which give it a system of their own.

use super::convert::{OUTPUT_RATE, Planes, Resampler, video_frame};
use super::{AUDIO_BITRATE, FRAME_RATE, KEY_FRAME_INTERVAL, Samples, Stream, Streams, VIDEO_BITRATE};
use cal3ds_api::gpu::Screenshot;
use cal3ds_api::settings::VideoEncoderSettings;
use cal3ds_common::files::{self, HostFile, OpenMode};
use parking_lot::Mutex;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::fs::File;
use std::path::Path;
use std::ptr::null_mut;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

type Object = *mut c_void;

/// `AMediaCodecBufferInfo`
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BufferInfo {
    pub offset: i32,
    pub size: i32,
    pub time_us: i64,
    pub flags: u32,
}

/// The functions of the library. They take a time in microseconds and return 0 or an error where nothing else is said.
macro_rules! ndk {
    ($($name:ident = $symbol:ident($($arg:ty),*) $(-> $result:ty)?;)*) => {
        pub struct Ndk {
            $(pub $name: unsafe extern "C" fn($($arg),*) $(-> $result)?,)*
        }
        impl Ndk {
            fn load(library: &'static libloading::Library) -> Result<Self, libloading::Error> {
                // SAFETY: the types are those of the NDK headers, and the library is never closed.
                Ok(Self { $($name: *unsafe { library.get(concat!(stringify!($symbol), "\0").as_bytes()) }?,)* })
            }
        }
    };
}
ndk! {
    format_new = AMediaFormat_new() -> Object;
    format_delete = AMediaFormat_delete(Object) -> c_int;
    format_set_int = AMediaFormat_setInt32(Object, *const c_char, i32);
    format_set_float = AMediaFormat_setFloat(Object, *const c_char, f32);
    format_set_text = AMediaFormat_setString(Object, *const c_char, *const c_char);
    format_get_int = AMediaFormat_getInt32(Object, *const c_char, *mut i32) -> bool;
    codec_new = AMediaCodec_createEncoderByType(*const c_char) -> Object;
    codec_delete = AMediaCodec_delete(Object) -> c_int;
    codec_configure = AMediaCodec_configure(Object, Object, Object, Object, u32) -> c_int;
    codec_start = AMediaCodec_start(Object) -> c_int;
    codec_stop = AMediaCodec_stop(Object) -> c_int;
    codec_input_format = AMediaCodec_getInputFormat(Object) -> Object;
    codec_output_format = AMediaCodec_getOutputFormat(Object) -> Object;
    codec_dequeue_input = AMediaCodec_dequeueInputBuffer(Object, i64) -> isize;
    codec_input = AMediaCodec_getInputBuffer(Object, usize, *mut usize) -> *mut u8;
    codec_queue_input = AMediaCodec_queueInputBuffer(Object, usize, isize, usize, u64, u32) -> c_int;
    codec_dequeue_output = AMediaCodec_dequeueOutputBuffer(Object, *mut BufferInfo, i64) -> isize;
    codec_output = AMediaCodec_getOutputBuffer(Object, usize, *mut usize) -> *mut u8;
    codec_release_output = AMediaCodec_releaseOutputBuffer(Object, usize, bool) -> c_int;
    muxer_new = AMediaMuxer_new(c_int, c_int) -> Object;
    muxer_delete = AMediaMuxer_delete(Object) -> c_int;
    muxer_add_track = AMediaMuxer_addTrack(Object, Object) -> isize;
    muxer_start = AMediaMuxer_start(Object) -> c_int;
    muxer_stop = AMediaMuxer_stop(Object) -> c_int;
    muxer_write = AMediaMuxer_writeSampleData(Object, usize, *const u8, *const BufferInfo) -> c_int;
}

fn system() -> Result<&'static Ndk, String> {
    static NDK: OnceLock<Result<Ndk, String>> = OnceLock::new();
    let loaded = NDK.get_or_init(|| {
        // SAFETY: a library of the system, whose constructors expect to be run so.
        let library = unsafe { libloading::Library::new("libmediandk.so") }.map_err(|error| error.to_string())?;
        Ndk::load(Box::leak(Box::new(library))).map_err(|error| error.to_string())
    });
    loaded.as_ref().map_err(Clone::clone)
}

const CONFIGURE_ENCODE: u32 = 1;
pub const FLAG_CODEC_CONFIG: u32 = 2;
pub const FLAG_END_OF_STREAM: u32 = 4;
pub const TRY_AGAIN_LATER: isize = -1;
pub const OUTPUT_FORMAT_CHANGED: isize = -2;
pub const OUTPUT_BUFFERS_CHANGED: isize = -3;
const COLOR_PLANAR: i32 = 19;
const COLOR_SEMI_PLANAR: i32 = 21;
/// How long one call waits for the encoder, and how long the encoder may do nothing before it counts as hung.
const WAIT: i64 = 10_000;
const PATIENCE: Duration = Duration::from_secs(5);
/// How much of one stream waits in memory for the other's format, in microseconds.
const LONGEST_HOLD: i64 = 60_000_000;

fn check(what: &str, status: c_int) -> Result<(), String> {
    if status == 0 { Ok(()) } else { Err(format!("{what}: media error {status}")) }
}

struct Format {
    ndk: &'static Ndk,
    object: Object,
}

impl Format {
    fn new(ndk: &'static Ndk, mime: &CStr, numbers: &[(&CStr, i32)]) -> Self {
        // SAFETY: the texts live through the calls, which copy them.
        unsafe {
            let object = (ndk.format_new)();
            (ndk.format_set_text)(object, c"mime".as_ptr(), mime.as_ptr());
            numbers.iter().for_each(|(name, value)| (ndk.format_set_int)(object, name.as_ptr(), *value));
            Self { ndk, object }
        }
    }
    /// Takes over what a codec made.
    fn of_codec(ndk: &'static Ndk, object: Object) -> Result<Self, String> {
        if object.is_null() { Err("the encoder tells no format".into()) } else { Ok(Self { ndk, object }) }
    }
    fn number(&self, name: &CStr) -> Option<i32> {
        let mut value = 0;
        // SAFETY: as in `new`; `value` outlives the call.
        unsafe { (self.ndk.format_get_int)(self.object, name.as_ptr(), &mut value) }.then_some(value)
    }
}

impl Drop for Format {
    fn drop(&mut self) {
        // SAFETY: made by the library, and deleted once.
        unsafe { (self.ndk.format_delete)(self.object) };
    }
}

/// The file. It cannot begin before the format of every track is known, which an encoder tells with its first output.
/// What comes earlier waits here.
struct Muxer {
    ndk: &'static Ndk,
    object: Object,
    /// The muxer writes to its descriptor.
    file: File,
    /// Of the picture and of the sound.
    tracks: [Option<usize>; 2],
    started: bool,
    /// The DSP makes sound all the time, silence too, so this is a few frames. But it may be off, or an encoder may have
    /// given up: then, after [`LONGEST_HOLD`], the file goes on without that stream.
    held: Vec<(usize, Vec<u8>, BufferInfo)>,
}

// SAFETY: the muxer is not bound to a thread, and `Mutex` lets one in at a time.
unsafe impl Send for Muxer {}

impl Muxer {
    fn new(ndk: &'static Ndk, file: File, webm: bool) -> Result<Self, String> {
        #[cfg(unix)]
        let descriptor = std::os::fd::AsRawFd::as_raw_fd(&file);
        #[cfg(not(unix))]
        let descriptor = -1; // Only in tests.
        // SAFETY: the descriptor stays open as long as the muxer.
        let object = unsafe { (ndk.muxer_new)(descriptor, webm.into()) };
        if object.is_null() {
            return Err("no muxer for the file".into());
        }
        Ok(Self { ndk, object, file, tracks: [None; 2], started: false, held: Vec::new() })
    }

    fn add_track(&mut self, stream: usize, format: &Format) -> Result<(), String> {
        // Only the first format counts, and a track cannot be added to a file that has begun.
        if self.tracks[stream].is_some() || self.started {
            return Ok(());
        }
        // SAFETY: both objects are alive.
        let track = unsafe { (self.ndk.muxer_add_track)(self.object, format.object) };
        self.tracks[stream] = Some(track.try_into().map_err(|_| format!("the file takes no such track: {track}"))?);
        if self.tracks.iter().all(Option::is_some) { self.start() } else { Ok(()) }
    }

    fn start(&mut self) -> Result<(), String> {
        // SAFETY: the object is alive.
        check("start of the file", unsafe { (self.ndk.muxer_start)(self.object) })?;
        self.started = true;
        std::mem::take(&mut self.held).iter().try_for_each(|(stream, data, info)| self.write(*stream, data, *info))
    }

    /// `data` is what `info` describes, without the offset.
    fn write(&mut self, stream: usize, data: &[u8], info: BufferInfo) -> Result<(), String> {
        let info = BufferInfo { offset: 0, size: data.len() as i32, ..info };
        if !self.started {
            self.held.push((stream, data.to_vec(), info));
            if info.time_us < LONGEST_HOLD || self.tracks == [None; 2] {
                return Ok(());
            }
            log::warn!("The recording has no {}", if stream == 0 { "sound" } else { "picture" });
            return self.start();
        }
        // The other stream gave up before it had a format.
        let Some(track) = self.tracks[stream] else { return Ok(()) };
        // SAFETY: `info` has the length of `data`.
        check("write", unsafe { (self.ndk.muxer_write)(self.object, track, data.as_ptr(), &info) })
    }

    /// What the file had before is only given up now, when a recording is sure to follow.
    fn clear(&mut self) -> Result<(), String> {
        self.file.set_len(0).map_err(|error| error.to_string())
    }

    fn close(&mut self) -> Result<(), String> {
        if !self.started {
            if self.tracks == [None; 2] {
                return Err("nothing was recorded".into());
            }
            self.start()?;
        }
        self.started = false;
        // SAFETY: the object is alive and was started.
        check("end of the file", unsafe { (self.ndk.muxer_stop)(self.object) })
    }
}

impl Drop for Muxer {
    fn drop(&mut self) {
        // SAFETY: made by the library, and deleted once.
        unsafe { (self.ndk.muxer_delete)(self.object) };
    }
}

struct Encoder {
    ndk: &'static Ndk,
    object: Object,
    stream: usize,
    muxer: Arc<Mutex<Muxer>>,
}

// SAFETY: a codec is not bound to a thread, and there is no shared access.
unsafe impl Send for Encoder {}

impl Encoder {
    fn new(mime: &CStr, format: &Format, stream: usize, muxer: &Arc<Mutex<Muxer>>) -> Result<Self, String> {
        let ndk = format.ndk;
        // SAFETY: the text lives through the call.
        let object = unsafe { (ndk.codec_new)(mime.as_ptr()) };
        if object.is_null() {
            return Err(format!("no encoder for {}", mime.to_string_lossy()));
        }
        let encoder = Self { ndk, object, stream, muxer: muxer.clone() };
        // SAFETY: both objects are alive. There is no surface and no key.
        unsafe {
            check(
                "settings of the encoder",
                (ndk.codec_configure)(object, format.object, null_mut(), null_mut(), CONFIGURE_ENCODE),
            )?;
            check("start of the encoder", (ndk.codec_start)(object))?;
        }
        Ok(encoder)
    }

    /// Gives the encoder a buffer that `fill` puts a number of bytes into.
    fn feed(
        &mut self,
        time_us: u64,
        flags: u32,
        fill: impl FnOnce(&mut [u8]) -> Result<usize, String>,
    ) -> Result<(), String> {
        let mut waiting_since = Instant::now();
        let index = loop {
            // SAFETY: the object is alive.
            let index = unsafe { (self.ndk.codec_dequeue_input)(self.object, WAIT) };
            if let Ok(index) = usize::try_from(index) {
                break index;
            }
            if index != TRY_AGAIN_LATER {
                return Err(format!("the encoder takes no more: {index}"));
            }
            // Its output may have to be taken first.
            if self.drain(0)?.0 {
                waiting_since = Instant::now();
            } else if waiting_since.elapsed() > PATIENCE {
                return Err("the encoder hangs".into());
            }
        };
        let mut len = 0;
        // SAFETY: the library lends the buffer, of that length, until it is queued.
        let size = unsafe {
            let data = (self.ndk.codec_input)(self.object, index, &mut len);
            if data.is_null() {
                return Err("the encoder gives no buffer".into());
            }
            fill(std::slice::from_raw_parts_mut(data, len))?
        };
        // SAFETY: `fill` wrote `size` bytes into this buffer.
        let queued = unsafe { (self.ndk.codec_queue_input)(self.object, index, 0, size, time_us, flags) };
        check("input of the encoder", queued)?;
        self.drain(0).map(drop)
    }

    /// Writes what is encoded. Returns whether there was anything, and whether it was the end.
    fn drain(&mut self, wait: i64) -> Result<(bool, bool), String> {
        let mut any = false;
        loop {
            let mut info = BufferInfo::default();
            // SAFETY: the object is alive, and `info` outlives the call.
            let index = unsafe { (self.ndk.codec_dequeue_output)(self.object, &mut info, wait) };
            match index {
                TRY_AGAIN_LATER => return Ok((any, false)),
                OUTPUT_BUFFERS_CHANGED => continue,
                OUTPUT_FORMAT_CHANGED => {
                    // SAFETY: the format is the caller's to delete.
                    let object = unsafe { (self.ndk.codec_output_format)(self.object) };
                    self.muxer.lock().add_track(self.stream, &Format::of_codec(self.ndk, object)?)?;
                    any = true;
                    continue;
                }
                _ => {}
            }
            let index = usize::try_from(index).map_err(|_| format!("the encoder failed: {index}"))?;
            any = true;
            // What only sets up a decoder is in the format of the track already.
            let written = if info.flags & FLAG_CODEC_CONFIG == 0 && info.size > 0 {
                let mut len = 0;
                // SAFETY: the library lends the buffer, of that length, until it is released.
                let buffer = unsafe {
                    let data = (self.ndk.codec_output)(self.object, index, &mut len);
                    if data.is_null() { &[] } else { std::slice::from_raw_parts(data, len) }
                };
                let data = buffer.get(info.offset as usize..).and_then(|rest| rest.get(..info.size as usize));
                data.ok_or("the encoder gives no data".to_owned())
                    .and_then(|data| self.muxer.lock().write(self.stream, data, info))
            } else {
                Ok(())
            };
            // SAFETY: the buffer is not used any more.
            unsafe { (self.ndk.codec_release_output)(self.object, index, false) };
            written?;
            if info.flags & FLAG_END_OF_STREAM != 0 {
                return Ok((true, true));
            }
        }
    }

    fn end(&mut self, time_us: u64) -> Result<(), String> {
        self.feed(time_us, FLAG_END_OF_STREAM, |_| Ok(0))?;
        let mut last = Instant::now();
        loop {
            match self.drain(WAIT)? {
                (_, true) => return Ok(()),
                (true, _) => last = Instant::now(),
                _ if last.elapsed() > PATIENCE => return Err("the encoder does not come to an end".into()),
                _ => {}
            }
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: made by the library, and deleted once.
        unsafe {
            (self.ndk.codec_stop)(self.object);
            (self.ndk.codec_delete)(self.object);
        }
    }
}

struct Video {
    ndk: &'static Ndk,
    mime: &'static CStr,
    bitrate: i32,
    muxer: Arc<Mutex<Muxer>>,
    encoder: Option<Encoder>,
    planes: Planes,
    /// Of the console.
    frames: u64,
}

impl Video {
    /// An encoder for this size. Colours are at half the resolution, so an odd row or column at the edge is left out.
    fn open(&mut self, width: u32, height: u32) -> Result<(), String> {
        // Some encoders only exist once
        self.encoder = None;
        let (width, height) = (width & !1, height & !1);
        let mut result = Err("no format of pictures".into());
        for color in [COLOR_SEMI_PLANAR, COLOR_PLANAR] {
            let numbers = [
                (c"width", width as i32),
                (c"height", height as i32),
                (c"color-format", color),
                (c"bitrate", self.bitrate),
                (c"frame-rate", FRAME_RATE as i32),
                (c"color-standard", 4), // BT.601 NTSC
                (c"color-range", 2),    // Limited
                (c"color-transfer", 3), // SDR
            ];
            let format = Format::new(self.ndk, self.mime, &numbers);
            let seconds = KEY_FRAME_INTERVAL as f32 / FRAME_RATE as f32;
            // SAFETY: the object is alive.
            unsafe { (self.ndk.format_set_float)(format.object, c"i-frame-interval".as_ptr(), seconds) };
            result = Encoder::new(self.mime, &format, 0, &self.muxer);
            let Ok(encoder) = &result else { continue };

            // SAFETY: the format is the caller's to delete.
            let format = Format::of_codec(self.ndk, unsafe { (self.ndk.codec_input_format)(encoder.object) })?;
            let number = |name: &CStr, least: u32| format.number(name).unwrap_or(0).max(least as i32) as usize;
            self.planes = Planes {
                width: width as usize,
                height: height as usize,
                stride: number(c"stride", width),
                rows: number(c"slice-height", height),
                interleaved: color == COLOR_SEMI_PLANAR,
            };
            break;
        }
        self.encoder = Some(result?);
        Ok(())
    }
}

fn frame_time(frame: u64) -> u64 {
    frame * 1_000_000 / FRAME_RATE as u64
}

impl Stream<Screenshot> for Video {
    fn process(&mut self, frame: Screenshot) -> Result<(), String> {
        let size = [frame.width & !1, frame.height & !1].map(|side| side as usize);
        if self.encoder.is_none() || [self.planes.width, self.planes.height] != size {
            self.open(frame.width, frame.height)?;
        }
        let shown = video_frame(self.frames)..video_frame(self.frames + 1);
        self.frames += 1;
        let (planes, Some(encoder)) = (self.planes, &mut self.encoder) else { return Ok(()) };
        for index in shown {
            encoder.feed(frame_time(index), 0, |buffer| {
                if buffer.len() < planes.len() {
                    return Err(format!("a picture of {planes:?} does not fit into {} bytes", buffer.len()));
                }
                planes.fill(&frame.rgba, frame.width as usize, buffer);
                Ok(planes.len())
            })?;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<(), String> {
        let end = frame_time(video_frame(self.frames));
        self.encoder.as_mut().filter(|_| self.frames > 0).map_or(Ok(()), |encoder| encoder.end(end))
    }
}

struct Audio {
    encoder: Encoder,
    resampler: Resampler,
    /// Samples that the encoder has.
    fed: u64,
}

impl Audio {
    fn time(&self) -> u64 {
        self.fed * 1_000_000 / OUTPUT_RATE as u64
    }
    fn feed(&mut self, mut samples: &[[i16; 2]]) -> Result<(), String> {
        while !samples.is_empty() {
            let mut count = 0;
            self.encoder.feed(self.time(), 0, |buffer| {
                let bytes: &[u8] = bytemuck::cast_slice(samples);
                count = (buffer.len() / 4).min(samples.len());
                buffer[..count * 4].copy_from_slice(&bytes[..count * 4]);
                if count == 0 { Err("the encoder has no room for sound".into()) } else { Ok(count * 4) }
            })?;
            samples = &samples[count..];
            self.fed += count as u64;
        }
        Ok(())
    }
}

impl Stream<Samples> for Audio {
    fn process(&mut self, samples: Samples) -> Result<(), String> {
        let samples = self.resampler.process(&samples);
        self.feed(&samples)
    }
    fn flush(&mut self) -> Result<(), String> {
        let rest = self.resampler.flush();
        self.feed(&rest)?;
        if self.fed == 0 { Ok(()) } else { self.encoder.end(self.time()) }
    }
}

#[derive(Debug, PartialEq)]
pub struct Choice {
    pub webm: bool,
    pub video: &'static CStr,
    pub audio: &'static CStr,
}

/// What comes closest to the settings.
pub fn choose(settings: &VideoEncoderSettings, path: &Path) -> Choice {
    let extension = path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("webm"));
    let webm = match settings.output_format.as_str() {
        "" => extension,
        format => format == "webm",
    };
    let names = |parts: &[&str]| parts.iter().any(|part| settings.video_encoder.contains(part));
    let video = match webm {
        true if names(&["vp8", "libvpx"]) && !names(&["vp9"]) => c"video/x-vnd.on2.vp8",
        true => c"video/x-vnd.on2.vp9",
        false if names(&["hevc", "265"]) => c"video/hevc",
        false => c"video/avc",
    };
    Choice { webm, video, audio: if webm { c"audio/opus" } else { c"audio/mp4a-latm" } }
}

pub fn encoders(audio: bool) -> Vec<(String, String)> {
    const VIDEO: &[(&CStr, &str, &str)] = &[
        (c"video/avc", "h264", "H.264 / AVC, for MP4"),
        (c"video/hevc", "hevc", "H.265 / HEVC, for MP4"),
        (c"video/x-vnd.on2.vp9", "vp9", "VP9, for WebM"),
        (c"video/x-vnd.on2.vp8", "vp8", "VP8, for WebM"),
    ];
    const AUDIO: &[(&CStr, &str, &str)] =
        &[(c"audio/mp4a-latm", "aac", "AAC, for MP4"), (c"audio/opus", "opus", "Opus, for WebM")];
    let Ok(ndk) = system() else { return Vec::new() };
    let list = if audio { AUDIO } else { VIDEO };
    let there = list.iter().filter(|(mime, ..)| {
        // SAFETY: the text lives through the call, and what it makes is deleted once.
        unsafe {
            let codec = (ndk.codec_new)(mime.as_ptr());
            !codec.is_null() && (ndk.codec_delete)(codec) == 0
        }
    });
    there.map(|(_, name, description)| (name.to_string(), description.to_string())).collect()
}

pub(super) fn start(path: &Path, settings: &VideoEncoderSettings, width: u32, height: u32) -> Result<Streams, String> {
    start_with(system()?, path, settings, width, height)
}

pub(super) fn start_with(
    ndk: &'static Ndk,
    path: &Path,
    settings: &VideoEncoderSettings,
    width: u32,
    height: u32,
) -> Result<Streams, String> {
    let choice = choose(settings, path);
    log::info!("Recording {choice:?}");
    if [&settings.video_encoder_options, &settings.audio_encoder_options, &settings.format_options]
        .iter()
        .any(|options| !options.is_empty())
    {
        log::warn!("Encoder and format options are for FFmpeg and have no effect here");
    }
    if let Some(folder) = path.parent() {
        files::create_dir_all(folder).map_err(|error| format!("{}: {error}", folder.display()))?;
    }
    let existed = files::exists(path);
    let mode = if existed { OpenMode::ReadWrite } else { OpenMode::WriteRead };
    let file = HostFile::open(path, mode).map_err(|error| format!("{}: {error}", path.display()))?;
    let streams = open_streams(ndk, file.into_file(), &choice, settings, width, height);
    if streams.is_err() && !existed {
        let _ = files::delete(path);
    }
    streams
}

fn open_streams(
    ndk: &'static Ndk,
    file: File,
    choice: &Choice,
    settings: &VideoEncoderSettings,
    width: u32,
    height: u32,
) -> Result<Streams, String> {
    let muxer = Arc::new(Mutex::new(Muxer::new(ndk, file, choice.webm)?));

    let bitrate = |value: u64, default| if value == 0 { default } else { value }.min(i32::MAX as u64) as i32;
    let mut video = Video {
        ndk,
        mime: choice.video,
        bitrate: bitrate(settings.video_bitrate, VIDEO_BITRATE),
        muxer: muxer.clone(),
        encoder: None,
        planes: Planes { width: 0, height: 0, stride: 0, rows: 0, interleaved: true },
        frames: 0,
    };
    video.open(width, height)?;
    let numbers = [
        (c"sample-rate", OUTPUT_RATE as i32),
        (c"channel-count", 2),
        (c"bitrate", bitrate(settings.audio_bitrate, AUDIO_BITRATE)),
        (c"aac-profile", 2), // Low complexity
    ];
    let format = Format::new(ndk, choice.audio, &numbers);
    let encoder = Encoder::new(choice.audio, &format, 1, &muxer)?;
    muxer.lock().clear()?;
    Ok(Streams {
        video: Box::new(video),
        audio: Box::new(Audio { encoder, resampler: Resampler::new(), fed: 0 }),
        close: Box::new(move || muxer.lock().close()),
    })
}
