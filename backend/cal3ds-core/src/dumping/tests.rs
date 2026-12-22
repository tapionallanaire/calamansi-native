// SPDX-License-Identifier: GPL-3.0-or-later
use super::convert::{OUTPUT_RATE, Planes, Resampler, video_frame};
use super::*;
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn picture(width: u32, height: u32, gray: u8) -> Screenshot {
    Screenshot { width, height, rgba: [gray, gray, gray, 255].repeat((width * height) as usize) }
}

fn folder(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("cal3ds-dumping-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

type Log = Arc<Mutex<Vec<String>>>;

/// Writes down what it gets. Every step asks `gate` first.
struct Notes {
    name: &'static str,
    log: Log,
    gate: Box<dyn FnMut() -> Result<(), String> + Send>,
}
impl Notes {
    fn note(&mut self, what: String) -> Result<(), String> {
        (self.gate)()?;
        self.log.lock().push(format!("{} {what}", self.name));
        Ok(())
    }
}
impl Stream<Screenshot> for Notes {
    fn process(&mut self, frame: Screenshot) -> Result<(), String> {
        self.note(format!("{}x{} {}", frame.width, frame.height, frame.rgba[0]))
    }
    fn flush(&mut self) -> Result<(), String> {
        self.note("end".into())
    }
}
impl Stream<Samples> for Notes {
    fn process(&mut self, samples: Samples) -> Result<(), String> {
        self.note(format!("{samples:?}"))
    }
    fn flush(&mut self) -> Result<(), String> {
        self.note("end".into())
    }
}

fn noting(
    video: impl FnMut() -> Result<(), String> + Send + 'static,
    audio: impl FnMut() -> Result<(), String> + Send + 'static,
) -> (Dumper, Log) {
    let log = Log::default();
    let closed = log.clone();
    let streams = Streams {
        video: Box::new(Notes { name: "video", log: log.clone(), gate: Box::new(video) }),
        audio: Box::new(Notes { name: "audio", log: log.clone(), gate: Box::new(audio) }),
        close: Box::new(move || {
            closed.lock().push("close".into());
            Ok(())
        }),
    };
    (Dumper::run(streams).unwrap(), log)
}

#[test]
fn everything_is_encoded_before_the_file_is_closed() {
    let slow = || {
        std::thread::sleep(Duration::from_millis(5));
        Ok(())
    };
    let (mut dumper, log) = noting(|| Ok(()), slow);
    for gray in 0..3 {
        dumper.video(picture(4, 2, gray));
        dumper.audio(&[[gray.into(), -1]]);
    }
    dumper.audio(&[]);
    dumper.finish();
    let log = log.lock();
    let of = |name| log.iter().filter(|line| line.starts_with(name)).map(String::as_str).collect::<Vec<_>>();
    assert_eq!(of("video"), ["video 4x2 0", "video 4x2 1", "video 4x2 2", "video end"]);
    assert_eq!(of("audio"), ["audio [[0, -1]]", "audio [[1, -1]]", "audio [[2, -1]]", "audio end"]);
    assert_eq!(log.last().unwrap(), "close");
    assert_eq!(log.len(), 9);
}

#[test]
fn pictures_of_another_size_are_dropped() {
    let (mut dumper, log) = noting(|| Ok(()), || Ok(()));
    dumper.video(Screenshot::default());
    dumper.video(picture(4, 2, 1));
    dumper.video(picture(2, 4, 2));
    dumper.video(Screenshot { rgba: vec![0; 3], ..picture(4, 2, 3) });
    dumper.video(picture(4, 2, 4));
    dumper.finish();
    let log = log.lock();
    let pictures: Vec<_> = log.iter().filter(|line| line.contains('x')).collect();
    assert_eq!(pictures, ["video 4x2 1", "video 4x2 4"]);
}

#[test]
fn the_emulation_is_at_most_one_picture_ahead() {
    let (open, gate) = channel::<()>();
    let (mut dumper, _) = noting(move || gate.recv().map_err(|error| error.to_string()), || Ok(()));
    let given = Arc::new(AtomicUsize::new(0));
    let count = given.clone();
    let emulation = std::thread::spawn(move || {
        for gray in 0..4 {
            dumper.video(picture(2, 2, gray));
            // Sound never waits.
            dumper.audio(&[[0; 2]; 1000]);
            count.fetch_add(1, Ordering::SeqCst);
        }
        dumper.finish();
    });
    let settles_at = |number| {
        while given.load(Ordering::SeqCst) < number {
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(given.load(Ordering::SeqCst), number);
    };
    settles_at(2); // One is encoded and one waits.
    open.send(()).unwrap();
    settles_at(3);
    (0..4).for_each(|_| open.send(()).unwrap());
    emulation.join().unwrap();
}

#[test]
fn a_broken_encoder_does_not_hold_up_the_game() {
    let (mut dumper, log) = noting(|| Err("broken".into()), || Ok(()));
    for gray in 0..20 {
        dumper.video(picture(2, 2, gray));
    }
    dumper.audio(&[[1, 2]]);
    // Not `finish`: what ends without it is saved too.
    drop(dumper);
    assert_eq!(*log.lock(), ["audio [[1, 2]]", "audio end", "close"]);
}

#[test]
fn sixty_frames_a_second() {
    assert_eq!([0, 1, 2, 3].map(video_frame), [0, 1, 2, 3]);
    // A minute of the console: 59.83 Hz become 60 without a frame left out.
    let shown: Vec<_> = (0..3590).map(|index| video_frame(index + 1) - video_frame(index)).collect();
    assert!(shown.iter().all(|&count| count == 1 || count == 2));
    assert_eq!(shown.iter().sum::<u64>(), 3600);
}

#[test]
fn colours_are_those_of_bt601() {
    let known = [
        ([255, 255, 255], [235, 128, 128]),
        ([0, 0, 0], [16, 128, 128]),
        ([255, 0, 0], [81, 90, 240]),
        ([0, 255, 0], [145, 54, 34]),
        ([0, 0, 255], [41, 240, 110]),
    ];
    for ([r, g, b], [luma, cb, cr]) in known {
        // Five by five, of which the last column and row are left out, in a buffer with room at the edges
        let rgba = [r, g, b, 255].repeat(25);
        let planes = Planes { width: 4, height: 4, stride: 8, rows: 6, interleaved: true };
        let mut out = vec![1; planes.len()];
        planes.fill(&rgba, 5, &mut out);
        let row = |values: [u8; 4]| [values, [1; 4]].concat();
        let expected = [row([luma; 4]).repeat(4), vec![1; 16], row([cb, cr, cb, cr]).repeat(2)].concat();
        assert_eq!(out, expected);

        let planes = Planes { interleaved: false, ..planes };
        let mut out = vec![1; planes.len()];
        planes.fill(&rgba, 5, &mut out);
        let row = |value| [value, value, 1, 1];
        assert_eq!(out[..48], expected[..48]);
        assert_eq!(out[48..], [row(cb), row(cb), [1; 4], row(cr), row(cr), [1; 4]].concat());
    }
    // Colour is the mean of four pixels: half red and half blue.
    let rgba = [[255, 0, 0, 255], [0, 0, 255, 255]].concat().repeat(2);
    let planes = Planes { width: 2, height: 2, stride: 2, rows: 2, interleaved: true };
    let mut out = [0; 6];
    planes.fill(&rgba, 2, &mut out);
    assert_eq!(out, [81, 41, 81, 41, 165, 175]);
}

#[test]
fn resampling_keeps_the_wave_in_place() {
    let wave = |index: usize, rate: u32, hertz: f64| {
        (index as f64 / rate as f64 * hertz * std::f64::consts::TAU).sin() * 20000.0
    };
    let input: Samples =
        (0..32728).map(|i| [wave(i, 32728, 440.0), wave(i, 32728, 9000.0)].map(|v| v as i16)).collect();
    let mut resampler = Resampler::new();
    // In pieces, also of single samples, as they come
    let (single, rest) = input.split_at(50);
    let mut out: Samples = single.chunks(1).chain(rest.chunks(547)).flat_map(|part| resampler.process(part)).collect();
    out.extend(resampler.flush());
    assert_eq!(out.len(), OUTPUT_RATE as usize);
    for (index, sample) in out.iter().enumerate().take(47900).skip(100) {
        for (channel, hertz) in [440.0, 9000.0].into_iter().enumerate() {
            let expected = wave(index, OUTPUT_RATE, hertz);
            assert!((sample[channel] as f64 - expected).abs() < 12.0, "{index}: {} for {expected}", sample[channel]);
        }
    }
    assert!(Resampler::new().flush().is_empty());
}

mod android {
    use super::super::mediacodec::*;
    use super::*;
    use std::collections::{HashMap, VecDeque};
    use std::ffi::{CStr, c_char, c_int, c_void};

    type Object = *mut c_void;
    type Fields = HashMap<String, String>;

    /// Begins with a few bytes that are not the encoder's, as its buffers may.
    const OFFSET: usize = 3;
    const SETUP: &[u8] = b"setup";

    /// Encodes by writing down the length and the first byte. It gives things back two inputs late, and takes no more
    /// while four outputs wait.
    #[derive(Default)]
    struct Codec {
        format: Fields,
        buffer: Vec<u8>,
        inputs: VecDeque<(Vec<u8>, BufferInfo)>,
        outputs: VecDeque<(Vec<u8>, BufferInfo)>,
        told_format: bool,
        ended: bool,
    }
    #[derive(Clone, Debug, PartialEq)]
    struct Sample {
        mime: String,
        size: usize,
        first: u8,
        time_us: i64,
    }
    #[derive(Default)]
    struct File {
        tracks: Vec<String>,
        started: bool,
    }
    /// What went into the last file, and the settings of its encoders.
    #[derive(Default)]
    struct Seen {
        samples: Vec<Sample>,
        formats: Vec<Fields>,
        complete: bool,
        webm: bool,
        /// Encoders refuse NV12.
        planar_only: bool,
        no_sound_encoder: bool,
        alive: isize,
    }
    static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    fn seen<R>(look: impl FnOnce(&mut Seen) -> R) -> R {
        look(SEEN.lock().get_or_insert_default())
    }
    unsafe fn text(text: *const c_char) -> String {
        unsafe { CStr::from_ptr(text) }.to_str().unwrap().to_owned()
    }
    unsafe fn to<'a, T>(object: Object) -> &'a mut T {
        unsafe { &mut *object.cast::<T>() }
    }
    fn make<T>(value: T) -> Object {
        seen(|seen| seen.alive += 1);
        Box::into_raw(Box::new(value)).cast()
    }
    unsafe extern "C" fn delete<T>(object: Object) -> c_int {
        seen(|seen| seen.alive -= 1);
        drop(unsafe { Box::from_raw(object.cast::<T>()) });
        0
    }
    unsafe extern "C" fn fine(_: Object) -> c_int {
        0
    }

    unsafe extern "C" fn format_new() -> Object {
        make(Fields::new())
    }
    unsafe extern "C" fn set_int(format: Object, name: *const c_char, value: i32) {
        unsafe { to::<Fields>(format).insert(text(name), value.to_string()) };
    }
    unsafe extern "C" fn set_float(format: Object, name: *const c_char, value: f32) {
        unsafe { to::<Fields>(format).insert(text(name), value.to_string()) };
    }
    unsafe extern "C" fn set_text(format: Object, name: *const c_char, value: *const c_char) {
        unsafe { to::<Fields>(format).insert(text(name), text(value)) };
    }
    unsafe extern "C" fn get_int(format: Object, name: *const c_char, out: *mut i32) -> bool {
        let value = unsafe { to::<Fields>(format).get(&text(name)) }.and_then(|value| value.parse().ok());
        value.map(|value| unsafe { *out = value }).is_some()
    }

    unsafe extern "C" fn codec_new(mime: *const c_char) -> Object {
        if seen(|seen| seen.no_sound_encoder) && unsafe { text(mime) }.starts_with("audio") {
            return std::ptr::null_mut();
        }
        make(Codec::default())
    }
    unsafe extern "C" fn configure(codec: Object, format: Object, _: Object, _: Object, flags: u32) -> c_int {
        let format = unsafe { to::<Fields>(format) }.clone();
        if flags != 1 || (seen(|seen| seen.planar_only) && format.get("color-format").is_some_and(|c| c == "21")) {
            return -1;
        }
        seen(|seen| seen.formats.push(format.clone()));
        unsafe { to::<Codec>(codec) }.format = format;
        0
    }
    /// Rows are 8 bytes longer than the picture, and there are two more of them.
    unsafe extern "C" fn input_format(codec: Object) -> Object {
        let mut format = unsafe { to::<Codec>(codec) }.format.clone();
        for (from, to, more) in [("width", "stride", 8), ("height", "slice-height", 2)] {
            let value: i32 = format[from].parse().unwrap();
            format.insert(to.into(), (value + more).to_string());
        }
        make(format)
    }
    unsafe extern "C" fn output_format(codec: Object) -> Object {
        make(unsafe { to::<Codec>(codec) }.format.clone())
    }
    unsafe extern "C" fn dequeue_input(codec: Object, _: i64) -> isize {
        let codec = unsafe { to::<Codec>(codec) };
        if codec.outputs.len() >= 4 { TRY_AGAIN_LATER } else { 1 }
    }
    unsafe extern "C" fn input(codec: Object, index: usize, size: *mut usize) -> *mut u8 {
        assert_eq!(index, 1);
        let codec = unsafe { to::<Codec>(codec) };
        codec.buffer = vec![0; if codec.format.contains_key("width") { 4096 } else { 1024 }];
        unsafe { *size = codec.buffer.len() };
        codec.buffer.as_mut_ptr()
    }
    unsafe extern "C" fn queue(codec: Object, _: usize, offset: isize, size: usize, time: u64, flags: u32) -> c_int {
        let codec = unsafe { to::<Codec>(codec) };
        assert!(!codec.ended && offset == 0);
        let give = |data: &[u8], time_us, flags| {
            let info = BufferInfo { offset: OFFSET as i32, size: data.len() as i32, time_us, flags };
            ([&[9; OFFSET], data].concat(), info)
        };
        if codec.outputs.is_empty() && !codec.told_format {
            codec.outputs.push_back(give(SETUP, 0, FLAG_CODEC_CONFIG));
        }
        if size > 0 {
            let data = [&(size as u32).to_le_bytes()[..], &codec.buffer[..1]].concat();
            codec.inputs.push_back(give(&data, time as i64, 0));
        }
        codec.ended = flags & FLAG_END_OF_STREAM != 0;
        while codec.inputs.len() > if codec.ended { 0 } else { 2 } {
            codec.outputs.extend(codec.inputs.pop_front());
        }
        if codec.ended {
            codec.outputs.push_back(give(&[], time as i64, FLAG_END_OF_STREAM));
        }
        0
    }
    unsafe extern "C" fn dequeue_output(codec: Object, info: *mut BufferInfo, _: i64) -> isize {
        let codec = unsafe { to::<Codec>(codec) };
        let Some(next) = codec.outputs.front() else { return TRY_AGAIN_LATER };
        if !std::mem::replace(&mut codec.told_format, true) {
            return OUTPUT_FORMAT_CHANGED;
        }
        unsafe { *info = next.1 };
        2
    }
    unsafe extern "C" fn output(codec: Object, index: usize, size: *mut usize) -> *mut u8 {
        assert_eq!(index, 2);
        let next = unsafe { to::<Codec>(codec) }.outputs.front_mut().unwrap();
        unsafe { *size = next.0.len() };
        next.0.as_mut_ptr()
    }
    unsafe extern "C" fn release(codec: Object, _: usize, _: bool) -> c_int {
        unsafe { to::<Codec>(codec) }.outputs.pop_front().map_or(-1, |_| 0)
    }

    unsafe extern "C" fn muxer_new(_: c_int, format: c_int) -> Object {
        seen(|seen| seen.webm = format == 1);
        make(File::default())
    }
    unsafe extern "C" fn add_track(file: Object, format: Object) -> isize {
        let file = unsafe { to::<File>(file) };
        assert!(!file.started);
        file.tracks.push(unsafe { to::<Fields>(format) }["mime"].clone());
        file.tracks.len() as isize - 1
    }
    unsafe extern "C" fn muxer_start(file: Object) -> c_int {
        let file = unsafe { to::<File>(file) };
        assert!(!file.started && !file.tracks.is_empty());
        file.started = true;
        0
    }
    unsafe extern "C" fn muxer_stop(file: Object) -> c_int {
        assert!(unsafe { to::<File>(file) }.started);
        seen(|seen| seen.complete = true);
        0
    }
    unsafe extern "C" fn write(file: Object, track: usize, data: *const u8, info: *const BufferInfo) -> c_int {
        let file = unsafe { to::<File>(file) };
        assert!(file.started);
        let info = unsafe { *info };
        let data = unsafe { std::slice::from_raw_parts(data.add(info.offset as usize), info.size as usize) };
        assert_ne!(data, SETUP);
        let size = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
        let sample = Sample { mime: file.tracks[track].clone(), size, first: data[4], time_us: info.time_us };
        seen(|seen| seen.samples.push(sample));
        0
    }

    static FAKE: Ndk = Ndk {
        format_new,
        format_delete: delete::<Fields>,
        format_set_int: set_int,
        format_set_float: set_float,
        format_set_text: set_text,
        format_get_int: get_int,
        codec_new,
        codec_delete: delete::<Codec>,
        codec_configure: configure,
        codec_start: fine,
        codec_stop: fine,
        codec_input_format: input_format,
        codec_output_format: output_format,
        codec_dequeue_input: dequeue_input,
        codec_input: input,
        codec_queue_input: queue,
        codec_dequeue_output: dequeue_output,
        codec_output: output,
        codec_release_output: release,
        muxer_new,
        muxer_delete: delete::<File>,
        muxer_add_track: add_track,
        muxer_start,
        muxer_stop,
        muxer_write: write,
    };

    fn record(name: &str, planar_only: bool, feed: impl FnOnce(&mut Dumper)) -> Seen {
        let _one = ONE_AT_A_TIME.lock();
        *SEEN.lock() = Some(Seen { planar_only, ..Seen::default() });
        let folder = folder(name);
        let settings = VideoEncoderSettings { video_bitrate: 7_000_000, ..Default::default() };
        // The window has another size than the pictures.
        let streams = start_with(&FAKE, &folder.join("new/a.mp4"), &settings, 64, 32).unwrap();
        let mut dumper = Dumper::run(streams).unwrap();
        feed(&mut dumper);
        dumper.finish();
        std::fs::remove_dir_all(folder).unwrap();
        let seen = SEEN.lock().take().unwrap();
        assert_eq!(seen.alive, 0);
        seen
    }

    #[test]
    fn a_recording() {
        let seen = record("codec", false, |dumper| {
            for index in 0..400 {
                dumper.video(picture(33, 16, 255));
                // 100 frames without sound at first
                if index >= 100 {
                    dumper.audio(&[[0x101; 2]; 547]);
                }
            }
        });
        assert!(seen.complete && !seen.webm);
        let of = |mime: &str| seen.samples.iter().filter(|sample| sample.mime == mime).cloned().collect::<Vec<_>>();

        let video = of("video/avc");
        assert_eq!(video.len() as u64, video_frame(400));
        assert_eq!(video.len(), 401);
        let bytes = (32 + 8) * (16 + 2) + (32 + 8) * 8;
        for (index, sample) in video.iter().enumerate() {
            let expected =
                Sample { mime: "video/avc".into(), size: bytes, first: 235, time_us: index as i64 * 1_000_000 / 60 };
            assert_eq!(*sample, expected);
        }

        let audio = of("audio/mp4a-latm");
        let mut fed = 0;
        for sample in &audio {
            assert_eq!(sample.time_us, fed * 1_000_000 / 48000);
            fed += sample.size as i64 / 4;
        }
        assert_eq!(fed, (300 * 547 * 6000_i64 + 4090) / 4091);

        let last = |mime: &str| seen.formats.iter().rfind(|format| format["mime"] == mime).unwrap();
        let format = last("video/avc");
        let value = |name: &str| format[name].as_str();
        assert_eq!(["width", "height", "bitrate", "frame-rate"].map(value), ["32", "16", "7000000", "60"]);
        assert_eq!(["i-frame-interval", "color-format"].map(value), ["0.2", "21"]);
        assert_eq!(last("audio/mp4a-latm")["bitrate"], "64000");
    }

    #[test]
    fn one_stream_alone_and_other_colours() {
        let seen = record("alone", true, |dumper| (0..5).for_each(|_| dumper.video(picture(64, 32, 0))));
        assert!(seen.complete);
        assert_eq!(seen.samples.len(), 5);
        assert_eq!(seen.samples[0].size, 72 * 34 + 72 * 17);
        assert_eq!(seen.formats.last().unwrap()["mime"], "audio/mp4a-latm");

        let seen = record("sound", false, |dumper| dumper.audio(&[[5; 2]; 4000]));
        assert!(seen.complete);
        assert!(seen.samples.iter().all(|sample| sample.mime == "audio/mp4a-latm"));

        // Nothing at all: there is no file to complete.
        assert!(!record("nothing", false, |_| ()).complete);
    }

    #[test]
    fn a_long_wait_for_sound_ends() {
        let count = Arc::new(AtomicUsize::new(0));
        let written = count.clone();
        let seen = record("silent", false, |dumper| {
            for _ in 0..3700 {
                dumper.video(picture(2, 2, 0));
            }
            written.store(seen(|seen| seen.samples.len()), Ordering::SeqCst);
            // Too late: the file has begun.
            dumper.audio(&[[5; 2]; 4000]);
        });
        assert!(count.load(Ordering::SeqCst) > 3600);
        assert!(seen.complete);
        assert_eq!(seen.samples.len() as u64, video_frame(3700));
        assert!(seen.samples.iter().enumerate().all(|(i, s)| s.time_us == i as i64 * 1_000_000 / 60));
    }

    #[test]
    fn a_failed_start_changes_no_file() {
        let _one = ONE_AT_A_TIME.lock();
        *SEEN.lock() = Some(Seen { no_sound_encoder: true, ..Seen::default() });
        let folder = folder("failed");
        let path = folder.join("a.mp4");
        let start = || start_with(&FAKE, &path, &VideoEncoderSettings::default(), 64, 32);
        assert!(start().is_err());
        assert!(!path.exists());
        std::fs::write(&path, "older").unwrap();
        assert!(start().is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"older");
        seen(|seen| seen.no_sound_encoder = false);
        drop(start().unwrap());
        assert!(std::fs::read(&path).unwrap().is_empty());
        assert_eq!(seen(|seen| seen.alive), 0);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn settings_become_what_android_has() {
        let choose = |format: &str, encoder: &str, path: &str| {
            let settings = VideoEncoderSettings {
                output_format: format.into(),
                video_encoder: encoder.into(),
                ..Default::default()
            };
            let Choice { webm, video, audio } = choose(&settings, Path::new(path));
            (webm, video.to_str().unwrap(), audio.to_str().unwrap())
        };
        let mp4 = |video| (false, video, "audio/mp4a-latm");
        let webm = |video| (true, video, "audio/opus");
        assert_eq!(choose("", "", "a.mp4"), mp4("video/avc"));
        assert_eq!(choose("", "", "a.WebM"), webm("video/x-vnd.on2.vp9"));
        assert_eq!(choose("webm", "libvpx-vp9", "a"), webm("video/x-vnd.on2.vp9"));
        assert_eq!(choose("webm", "libvpx", "a"), webm("video/x-vnd.on2.vp8"));
        assert_eq!(choose("mp4", "libx265", "a.webm"), mp4("video/hevc"));
        assert_eq!(choose("avi", "ffv1", "a"), mp4("video/avc"));
    }
}

#[cfg(not(target_os = "android"))]
mod program {
    use super::super::ffmpeg::{parse_abilities, parse_encoders, sample_rate};
    use super::*;
    use std::process::Command;

    #[test]
    fn what_ffmpeg_says() {
        let list = "Encoders:\n V..... = Video\n A..... = Audio\n ------\n \
                    V....D libx264              libx264 H.264 / AVC (codec h264)\n A....D aac                  AAC\n";
        assert_eq!(parse_encoders(list, false), [("libx264".into(), "libx264 H.264 / AVC (codec h264)".into())]);
        assert_eq!(parse_encoders(list, true), [("aac".into(), "AAC".into())]);

        let help = "Encoder libopus [libopus Opus]:\n    General capabilities: dr1 delay small \n    \
                    Supported sample rates: 48000 24000\n    Supported sample formats: s16 flt\nlibopus AVOptions:\n";
        let opus = parse_abilities(help, "libopus").unwrap();
        assert_eq!(opus.sample_rates, [48000, 24000]);
        assert_eq!(opus.sample_formats, ["s16", "flt"]);
        assert!(opus.pixel_formats.is_empty());
        // The name of a codec is not one of an encoder.
        assert_eq!(parse_abilities(help, "opus"), None);

        assert_eq!(sample_rate(&[]), 32728);
        assert_eq!(sample_rate(&[48000, 24000]), 48000);
        assert_eq!(sample_rate(&[48000, 32728]), 32728);
    }

    fn run(program: &str, args: &[&str], file: &Path) -> Vec<u8> {
        let output = Command::new(program).args(["-v", "error", "-i"]).arg(file).args(args).output().unwrap();
        assert!(output.status.success() && output.stderr.is_empty(), "{}", String::from_utf8_lossy(&output.stderr));
        output.stdout
    }
    fn installed() -> bool {
        let there = !Dumper::encoders(false).is_empty();
        if !there {
            eprintln!("skipped: no FFmpeg");
        }
        there
    }
    fn settings(format: &str, video: &str, audio: &str) -> VideoEncoderSettings {
        VideoEncoderSettings {
            output_format: format.into(),
            video_encoder: video.into(),
            audio_encoder: audio.into(),
            ..Default::default()
        }
    }

    /// Lossless, so that every frame and sample can be looked at. The frames tell whether [`video_frame`] does what the
    /// filter of FFmpeg does.
    #[test]
    fn a_lossless_recording() {
        if !installed() {
            return;
        }
        let folder = folder("lossless");
        let path = folder.join("new/a b.mkv");
        let gray = |index: u64| (index % 60 * 4) as u8;
        // Twice, because the second one must not have anything of the first.
        for frames in [50, 1000] {
            let mut dumper = Dumper::start(&path, &settings("matroska", "ffv1", "pcm_s16le"), 10, 10).unwrap();
            for index in 0..frames {
                dumper.video(picture(17, 16, gray(index)));
                dumper.audio(&[[index as i16, -7]; 547]);
            }
            dumper.finish();

            let raw = run("ffmpeg", &["-map", "0:v", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"], &path);
            let shown: Vec<u8> = raw.chunks_exact(16 * 16 * 3).map(|frame| frame[0]).collect();
            let expected: Vec<u8> = (0..frames)
                .flat_map(|index| (video_frame(index)..video_frame(index + 1)).map(move |_| gray(index)))
                .collect();
            assert_eq!(shown.len(), expected.len());
            assert!(shown.iter().zip(&expected).all(|(shown, expected)| shown.abs_diff(*expected) <= 1));

            let raw = run("ffmpeg", &["-map", "0:a", "-f", "s16le", "-"], &path);
            let expected: Samples = (0..frames).flat_map(|index| [[index as i16, -7]; 547]).collect();
            assert!(raw == bytemuck::cast_slice::<_, u8>(&expected));
        }
        // Nothing else is left.
        assert_eq!(std::fs::read_dir(folder.join("new")).unwrap().count(), 1);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn usual_recordings() {
        if !installed() {
            return;
        }
        let folder = folder("usual");
        // The first two are what no settings give.
        let cases = [
            ("", "", "", "a.webm", "vp9", "vorbis", 32728),
            ("", "", "", "no extension", "vp9", "vorbis", 32728),
            ("mp4", "libx264", "aac", "a.mp4", "h264", "aac", 96000),
            ("no such format", "libx264", "libopus", "b.mkv", "h264", "opus", 48000),
            ("mpegts", "libx264", "aac", "a.ts", "h264", "aac", 96000),
        ];
        let encoders = [Dumper::encoders(false), Dumper::encoders(true)].concat();
        for (format, video, audio, name, video_codec, audio_codec, rate) in cases {
            if [video, audio].iter().any(|name| !name.is_empty() && !encoders.iter().any(|encoder| encoder.0 == *name))
            {
                eprintln!("skipped: {video} with {audio}");
                continue;
            }
            let path = folder.join(name);
            let mut settings = settings(format, video, audio);
            if video == "libx264" {
                settings.video_encoder_options = "preset:ultrafast,no such option:1,pixel_format:yuv444p".into();
                settings.format_options = "neither:2".into();
            }
            let mut dumper = Dumper::start(&path, &settings, 401, 480).unwrap();
            for index in 0..120 {
                dumper.video(picture(400, 480, index));
                dumper.audio(&[[index as i16 * 50; 2]; 547]);
            }
            dumper.finish();
            let fields = "stream=codec_name,width,height,pix_fmt,sample_rate,channels,r_frame_rate";
            let probe = run("ffprobe", &["-show_entries", fields, "-of", "default=nw=1"], &path);
            let probe = String::from_utf8(probe).unwrap();
            let pixel_format = if video == "libx264" { "yuv444p" } else { "yuv420p" };
            for line in [
                format!("codec_name={video_codec}"),
                format!("codec_name={audio_codec}"),
                "width=400".into(),
                "height=480".into(),
                format!("pix_fmt={pixel_format}"),
                format!("sample_rate={rate}"),
                "channels=2".into(),
                "r_frame_rate=60/1".into(),
            ] {
                assert!(probe.contains(&line), "{name}: {line} in\n{probe}");
            }
            let raw = run("ffmpeg", &["-map", "0:v", "-f", "rawvideo", "-pix_fmt", "gray", "-"], &path);
            assert_eq!(raw.len(), 400 * 480 * 120, "{name}");
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// They depend on the graphics card, so this only runs when asked for.
    #[test]
    #[ignore]
    fn encoders_that_take_surfaces() {
        let folder = folder("hardware");
        for encoder in ["h264_vulkan", "h264_d3d12va", "h264_vaapi", "h264_nvenc"] {
            let path = folder.join(format!("{encoder}.mkv"));
            let mut dumper = match Dumper::start(&path, &settings("matroska", encoder, "flac"), 400, 480) {
                Ok(dumper) => dumper,
                Err(error) => {
                    println!("{encoder}: {error}");
                    continue;
                }
            };
            (0..60).for_each(|index| dumper.video(picture(400, 480, index * 4)));
            dumper.finish();
            let raw = run("ffmpeg", &["-f", "rawvideo", "-pix_fmt", "rgb24", "-"], &path);
            let shown: Vec<_> = raw.chunks_exact(400 * 480 * 3).map(|frame| frame[400 * 240 * 3]).collect();
            println!("{encoder}: {shown:?}");
            assert_eq!(shown.len(), 60);
            assert!(shown.iter().zip(0..).all(|(gray, index)| gray.abs_diff(index * 4) < 12));
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn mistakes_are_told_at_the_start() {
        if !installed() {
            return;
        }
        let folder = folder("mistakes");
        let start = |settings: &VideoEncoderSettings, name: &str| {
            let result = Dumper::start(&folder.join(name), settings, 16, 16);
            result.err().expect("an error")
        };
        assert!(start(&settings("", "nope", ""), "a.webm").contains("nope"));
        assert!(start(&settings("", "", "nope"), "a.webm").contains("nope"));
        // WebM does not take it.
        start(&settings("webm", "ffv1", ""), "a.webm");
        let options =
            VideoEncoderSettings { video_encoder_options: "profile:nonsense".into(), ..settings("", "ffv1", "") };
        start(&options, "a.mkv");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);

        // Sound without a picture is a recording too.
        let path = folder.join("sound.mkv");
        let mut dumper = Dumper::start(&path, &settings("matroska", "ffv1", "flac"), 16, 16).unwrap();
        dumper.audio(&[[1, 2]; 5000]);
        dumper.finish();
        assert_eq!(run("ffmpeg", &["-f", "s16le", "-"], &path), bytemuck::cast_slice::<[i16; 2], u8>(&[[1, 2]; 5000]));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
