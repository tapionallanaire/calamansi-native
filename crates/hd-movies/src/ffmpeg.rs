//! What the import needs of FFmpeg: a video's size, rate and length, whether it is really interlaced, and its
//! pictures from a time on through a filter chain, as RGB24 or NV12.
//!
//! FFmpeg (https://ffmpeg.org, LGPL-2.1-or-later) is loaded at run time: libavformat, libavcodec, libavfilter,
//! libswscale and libavutil ship beside the app's own library, built from unmodified source by
//! `tools/build_ffmpeg.py`, and can be replaced. Its functions are reached by name and the few structure fields used
//! by their offsets (`layout`), so nothing of it is needed to build this crate.
//!
//! A video is always read through an open file, never a path: one the player picked is reached only through the
//! picker's descriptor, and opening it again by a path is refused for another app's or a cloud provider's file.

mod layout;

use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::fs::File;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use layout::*;
use libloading::Library;

type Ptr = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct Rational {
    num: c_int,
    den: c_int,
}

impl Rational {
    /// none when either part is 0, which is how FFmpeg says it doesn't know.
    fn value(self) -> Option<f64> {
        (self.num != 0 && self.den != 0).then(|| self.num as f64 / self.den as f64)
    }
}

const NO_TIMESTAMP: i64 = i64::MIN;
const END_OF_FILE: c_int = -(u32::from_le_bytes(*b"EOF ") as c_int);
const AGAIN: c_int = -11;
const IO_ERROR: c_int = -5;
const INVALID: c_int = -22;
const VIDEO: c_int = 0;
const SEEK_BACKWARD: c_int = 1;
/// AVSEEK_SIZE and AVSEEK_FORCE, beside the C library's whence.
const WHENCE_SIZE: c_int = 0x10000;
const WHENCE_FORCE: c_int = 0x20000;
/// AVFieldOrder's interlaced values, AV_FIELD_TT to AV_FIELD_BT.
const INTERLACED: std::ops::RangeInclusive<c_int> = 2..=5;
/// FF_THREAD_FRAME | FF_THREAD_SLICE
const THREADS: c_int = 3;
const KEEP_REFERENCE: c_int = 8;
const READ_BUFFER: usize = 1 << 16;

type ReadFn = unsafe extern "C" fn(Ptr, *mut u8, c_int) -> c_int;
type SeekFn = unsafe extern "C" fn(Ptr, i64, c_int) -> i64;

macro_rules! api {
    ($($library:literal $major:literal { $(fn $name:ident($($arg:ty),*) $(-> $ret:ty)?;)* })*) => {
        struct Api {
            $($($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*)*
            _libraries: Vec<Library>,
        }

        impl Api {
            fn load() -> Result<Api, String> {
                let mut libraries = Vec::new();
                $(
                    let library = open_library($library, $major)?;
                    $(
                        // SAFETY: the name and type are FFmpeg's, of the major version just checked
                        let $name = unsafe {
                            *library
                                .get::<unsafe extern "C" fn($($arg),*) $(-> $ret)?>(concat!(stringify!($name), "\0").as_bytes())
                                .map_err(|e| e.to_string())?
                        };
                    )*
                    libraries.push(library);
                )*
                Ok(Api { $($($name,)*)* _libraries: libraries })
            }
        }
    };
}

api! {
    "avutil" 59 {
        fn av_strerror(c_int, *mut c_char, usize) -> c_int;
        fn av_malloc(usize) -> Ptr;
        fn av_free(Ptr);
        fn av_strdup(*const c_char) -> *mut c_char;
        fn av_dict_get(Ptr, *const c_char, Ptr, c_int) -> Ptr;
        fn av_frame_alloc() -> Ptr;
        fn av_frame_unref(Ptr);
        fn av_frame_free(*mut Ptr);
    }
    "avcodec" 61 {
        fn avcodec_find_decoder(c_int) -> Ptr;
        fn avcodec_alloc_context3(Ptr) -> Ptr;
        fn avcodec_free_context(*mut Ptr);
        fn avcodec_parameters_to_context(Ptr, Ptr) -> c_int;
        fn avcodec_open2(Ptr, Ptr, *mut Ptr) -> c_int;
        fn avcodec_send_packet(Ptr, Ptr) -> c_int;
        fn avcodec_receive_frame(Ptr, Ptr) -> c_int;
        fn av_packet_alloc() -> Ptr;
        fn av_packet_unref(Ptr);
        fn av_packet_free(*mut Ptr);
    }
    "avformat" 61 {
        fn avformat_alloc_context() -> Ptr;
        fn avformat_open_input(*mut Ptr, *const c_char, Ptr, *mut Ptr) -> c_int;
        fn avformat_find_stream_info(Ptr, *mut Ptr) -> c_int;
        fn avformat_close_input(*mut Ptr);
        fn av_find_best_stream(Ptr, c_int, c_int, c_int, *mut Ptr, c_int) -> c_int;
        fn av_read_frame(Ptr, Ptr) -> c_int;
        fn av_seek_frame(Ptr, c_int, i64, c_int) -> c_int;
        fn avio_alloc_context(Ptr, c_int, c_int, Ptr, Option<ReadFn>, Option<ReadFn>, Option<SeekFn>) -> Ptr;
        fn avio_context_free(*mut Ptr);
    }
    "avfilter" 10 {
        fn avfilter_get_by_name(*const c_char) -> Ptr;
        fn avfilter_graph_alloc() -> Ptr;
        fn avfilter_graph_free(*mut Ptr);
        fn avfilter_graph_create_filter(*mut Ptr, Ptr, *const c_char, *const c_char, Ptr, Ptr) -> c_int;
        fn avfilter_graph_parse_ptr(Ptr, *const c_char, *mut Ptr, *mut Ptr, Ptr) -> c_int;
        fn avfilter_graph_config(Ptr, Ptr) -> c_int;
        fn avfilter_inout_alloc() -> Ptr;
        fn avfilter_inout_free(*mut Ptr);
        fn av_buffersrc_add_frame_flags(Ptr, Ptr, c_int) -> c_int;
        fn av_buffersink_get_frame(Ptr, Ptr) -> c_int;
        fn av_buffersink_get_time_base(Ptr) -> Rational;
    }
}

/// one of FFmpeg's libraries, of the major version `layout` and the signatures above are of.
fn open_library(name: &str, major: u32) -> Result<Library, String> {
    // Android's are built without a version in their names
    let file = if cfg!(target_os = "android") {
        format!("lib{name}.so")
    } else if cfg!(windows) {
        format!("{name}-{major}.dll")
    } else {
        format!("lib{name}.so.{major}")
    };
    // SAFETY: FFmpeg's libraries run nothing of note when loaded, and `<name>_version` takes nothing
    let (library, version) = unsafe {
        let library = Library::new(&file).map_err(|e| format!("This build has no video decoding ({e})."))?;
        let version = library.get::<unsafe extern "C" fn() -> c_uint>(format!("{name}_version\0").as_bytes()).map_err(|e| e.to_string())?();
        (library, version)
    };
    match version >> 16 == major {
        true => Ok(library),
        false => Err(format!("{file} is version {}, not the {major} this build decodes with.", version >> 16)),
    }
}

fn api() -> Result<&'static Api, String> {
    static LOADED: OnceLock<Result<Api, String>> = OnceLock::new();
    LOADED.get_or_init(Api::load).as_ref().map_err(Clone::clone)
}

/// why this build can't decode video, when it can't.
pub fn unavailable() -> Option<String> {
    api().err()
}

impl Api {
    /// what went wrong, with FFmpeg's words for its error code.
    fn error(&self, what: &str, code: c_int) -> String {
        let mut text = [0 as c_char; 128];
        // SAFETY: the buffer is of the length given, and av_strerror ends what it writes
        let words = unsafe {
            (self.av_strerror)(code, text.as_mut_ptr(), text.len());
            CStr::from_ptr(text.as_ptr())
        };
        format!("{what}: {}", words.to_string_lossy())
    }
}

/// reads a field of one of FFmpeg's structures.
///
/// # Safety
/// `base` points at the structure `at` (from `layout`) is of, and `T` is the field's type.
unsafe fn get<T: Copy>(base: Ptr, at: usize) -> T {
    unsafe { base.cast::<u8>().add(at).cast::<T>().read() }
}

/// writes one, as `get` reads it.
///
/// # Safety
/// as for `get`.
unsafe fn set<T>(base: Ptr, at: usize, value: T) {
    unsafe { base.cast::<u8>().add(at).cast::<T>().write(value) }
}

// ---- reading ----

/// a video, or a movie inside a game file: a stretch of an open file.
pub struct Source {
    file: File,
    start: u64,
    size: u64,
}

impl Source {
    /// a whole file the import can seek through: a stream, as some providers give, can't be read that way.
    pub fn whole(file: &File) -> Result<Source, String> {
        let meta = file.metadata().map_err(|e| format!("can't open the file: {e}"))?;
        if !meta.is_file() {
            return Err("the file can only be streamed from where it is; copy it to this device and choose the copy".into());
        }
        Source::part(file, 0, meta.len())
    }

    pub fn part(file: &File, start: u64, size: u64) -> Result<Source, String> {
        let file = file.try_clone().map_err(|e| format!("can't open the file: {e}"))?;
        Ok(Source { file, start, size })
    }

    fn again(&self) -> Result<Source, String> {
        Source::part(&self.file, self.start, self.size)
    }

    /// reads at an offset of the source, never moving the position the descriptor's other holders share.
    fn read(&self, out: &mut [u8], at: u64) -> std::io::Result<usize> {
        let room = self.size.saturating_sub(at).min(out.len() as u64) as usize;
        #[cfg(unix)]
        return std::os::unix::fs::FileExt::read_at(&self.file, &mut out[..room], self.start + at);
        #[cfg(windows)]
        return std::os::windows::fs::FileExt::seek_read(&self.file, &mut out[..room], self.start + at);
    }
}

/// a source and how far FFmpeg has read it.
struct Reader {
    source: Source,
    at: u64,
}

unsafe extern "C" fn read(reader: Ptr, out: *mut u8, size: c_int) -> c_int {
    // SAFETY: `Input` gives FFmpeg its Reader and keeps it until the context is closed; the buffer is `size` long
    let (reader, out) = unsafe { (&mut *reader.cast::<Reader>(), std::slice::from_raw_parts_mut(out, size.max(0) as usize)) };
    loop {
        match reader.source.read(out, reader.at) {
            Ok(0) => return END_OF_FILE,
            Ok(count) => {
                reader.at += count as u64;
                return count as c_int;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return IO_ERROR,
        }
    }
}

unsafe extern "C" fn seek(reader: Ptr, offset: i64, whence: c_int) -> i64 {
    // SAFETY: as in `read`
    let reader = unsafe { &mut *reader.cast::<Reader>() };
    let base = match whence & !WHENCE_FORCE {
        WHENCE_SIZE => return reader.source.size as i64,
        0 => 0,
        1 => reader.at,
        2 => reader.source.size,
        _ => return INVALID as i64,
    };
    match base.checked_add_signed(offset) {
        Some(at) => {
            reader.at = at;
            at as i64
        }
        None => INVALID as i64,
    }
}

/// an opened container and its video stream.
struct Input {
    api: &'static Api,
    format: Ptr,
    io: Ptr,
    reader: *mut Reader,
    index: c_int,
    /// AVStream and its AVCodecParameters, the container's.
    stream: Ptr,
    parameters: Ptr,
}

impl Input {
    fn open(source: Source) -> Result<Input, String> {
        let api = api()?;
        let reader = Box::into_raw(Box::new(Reader { source, at: 0 }));
        // whatever is made is let go by Drop, on every way out
        let mut input = Input { api, format: null_mut(), io: null_mut(), reader, index: 0, stream: null_mut(), parameters: null_mut() };
        // SAFETY: each call takes what the ones before it made, checked not to be null
        unsafe {
            let buffer = (api.av_malloc)(READ_BUFFER);
            if buffer.is_null() {
                return Err("out of memory".into());
            }
            input.io = (api.avio_alloc_context)(buffer, READ_BUFFER as c_int, 0, reader.cast(), Some(read), None, Some(seek));
            if input.io.is_null() {
                (api.av_free)(buffer);
                return Err("out of memory".into());
            }
            input.format = (api.avformat_alloc_context)();
            if input.format.is_null() {
                return Err("out of memory".into());
            }
            set(input.format, FORMAT_PB, input.io);
            // on an error it frees the context and leaves null, but not our reader
            let code = (api.avformat_open_input)(&mut input.format, null(), null_mut(), null_mut());
            if code < 0 {
                return Err(api.error("can't open the file", code));
            }
            let code = (api.avformat_find_stream_info)(input.format, null_mut());
            if code < 0 {
                return Err(api.error("can't read the file's streams", code));
            }
            input.index = (api.av_find_best_stream)(input.format, VIDEO, -1, -1, null_mut(), 0);
            if input.index < 0 || input.index as c_uint >= get::<c_uint>(input.format, FORMAT_NB_STREAMS) {
                return Err("the file has no video".into());
            }
            input.stream = get::<*const Ptr>(input.format, FORMAT_STREAMS).add(input.index as usize).read();
            input.parameters = get(input.stream, STREAM_CODECPAR);
        }
        Ok(input)
    }

    /// pictures a second, by the container.
    fn rate(&self) -> Option<f64> {
        // SAFETY: the stream is open
        let (average, real) = unsafe { (get::<Rational>(self.stream, STREAM_AVG_FRAME_RATE), get::<Rational>(self.stream, STREAM_R_FRAME_RATE)) };
        average.value().or(real.value())
    }

    /// seconds a timestamp step is, and the stream's first timestamp.
    fn clock(&self) -> (f64, i64) {
        // SAFETY: the stream is open
        let (base, start) = unsafe { (get::<Rational>(self.stream, STREAM_TIME_BASE), get::<i64>(self.stream, STREAM_START_TIME)) };
        (base.value().unwrap_or(1.0), if start == NO_TIMESTAMP { 0 } else { start })
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        // SAFETY: each was made by `open`, or is null; FFmpeg may have replaced the reading buffer, so the context's
        // own is what is freed, and the Reader goes once nothing can call it
        unsafe {
            (self.api.avformat_close_input)(&mut self.format);
            if !self.io.is_null() {
                (self.api.av_free)(get(self.io, IO_BUFFER));
                (self.api.avio_context_free)(&mut self.io);
            }
            drop(Box::from_raw(self.reader));
        }
    }
}

// ---- what a video is ----

pub struct Info {
    pub width: usize,
    pub height: usize,
    /// pictures a second: fields, for interlaced video, which is deinterlaced to them
    pub fps: f64,
    pub interlaced: bool,
    pub seconds: f64,
}

/// pictures from the video's middle that idet looks at, when it is flagged interlaced
const IDET_PICTURES: usize = 300;

/// the most pictures a second a video is taken to have: matching holds a table that grows with it, and a container
/// that says more is giving its clock's rate, not its pictures'.
const MAX_FPS: f64 = 480.0;

/// size, rate and length, and whether it is interlaced: flagged so, and idet agrees.
pub fn info(video: &Source) -> Result<Info, String> {
    let input = Input::open(video.again()?).map_err(|e| format!("The video can't be read: {e}"))?;
    // SAFETY: the container and its stream are open
    let (width, height, order, duration) = unsafe {
        (
            get::<c_int>(input.parameters, PARAMETERS_WIDTH),
            get::<c_int>(input.parameters, PARAMETERS_HEIGHT),
            get::<c_int>(input.parameters, PARAMETERS_FIELD_ORDER),
            get::<i64>(input.format, FORMAT_DURATION),
        )
    };
    let fps = input.rate().unwrap_or(0.0);
    let seconds = duration.max(0) as f64 / 1e6;
    drop(input);
    if width < 2 || height < 2 || !(fps > 0.0 && fps <= MAX_FPS) {
        return Err("The video's size or frame rate can't be read.".into());
    }
    let interlaced = INTERLACED.contains(&order) && combed(video, seconds, fps)?;
    Ok(Info { width: width as usize, height: height as usize, fps: if interlaced { 2.0 * fps } else { fps }, interlaced, seconds })
}

/// whether video flagged as interlaced really is: idet over IDET_PICTURES pictures from its middle. a Blu-ray of
/// progressive pictures stored as interlaced (PsF) says progressive, and bobbing it would only soften it.
fn combed(video: &Source, seconds: f64, fps: f64) -> Result<bool, String> {
    // idet first, before anything changes the fields; the scale only keeps the copies out small
    let mut pictures = Pictures::open(video, seconds / 2.0, "idet,scale=16:16", 16, 16, Format::Rgb)?;
    let mut count = 0;
    while count < IDET_PICTURES && pictures.next()?.is_some() {
        count += 1;
    }
    let [top, bottom, progressive] = pictures.idet;
    let interlaced = top + bottom;
    if interlaced + progressive <= 0.0 {
        return Err(format!("The video can't be checked for interlacing: idet gave no answer over {count} pictures."));
    }
    log::info!("HD movie import: flagged interlaced, idet says {interlaced:.0} interlaced and {progressive:.0} progressive of {count} pictures at {fps:.3} a second");
    Ok(interlaced > progressive)
}

// ---- pictures ----

#[derive(Clone, Copy, PartialEq)]
pub enum Format {
    Rgb,
    Nv12,
}

/// a video's pictures from a time on, through a filter chain ending at width x height.
pub struct Pictures {
    api: &'static Api,
    input: Input,
    codec: Ptr,
    graph: Ptr,
    /// the graph's ends, which it frees.
    source: Ptr,
    sink: Ptr,
    packet: Ptr,
    decoded: Ptr,
    filtered: Ptr,
    width: usize,
    height: usize,
    format: Format,
    start: f64,
    /// seconds a picture lasts, by the container's rate.
    step: f64,
    /// pictures out of the decoder and out of the filters, which time those without a timestamp (raw H.264).
    decoded_count: u64,
    filtered_count: u64,
    /// the file is read to its end, and the filters told so.
    ended: bool,
    flushed: bool,
    /// an idet filter's totals so far: top first, bottom first and progressive pictures.
    idet: [f64; 3],
    /// the last picture `next` gave: RGB24, or NV12's two planes one after the other.
    pub picture: Vec<u8>,
}

impl Pictures {
    /// `filters` is "" for none, else an FFmpeg filter chain ending at the size given.
    pub fn open(video: &Source, start: f64, filters: &str, width: usize, height: usize, format: Format) -> Result<Pictures, String> {
        let failed = |e: String| format!("The video can't be decoded: {e}");
        let input = Input::open(video.again()?).map_err(failed)?;
        let size = match format {
            Format::Rgb => width * height * 3,
            Format::Nv12 => width * height * 3 / 2,
        };
        let mut pictures = Pictures {
            api: input.api,
            codec: null_mut(),
            graph: null_mut(),
            source: null_mut(),
            sink: null_mut(),
            packet: null_mut(),
            decoded: null_mut(),
            filtered: null_mut(),
            width,
            height,
            format,
            start,
            step: input.rate().map_or(0.002, f64::recip),
            decoded_count: 0,
            filtered_count: 0,
            ended: false,
            flushed: false,
            idet: [0.0; 3],
            picture: vec![0; size],
            input,
        };
        pictures.start_decoder().and_then(|()| pictures.make_filters(filters)).map_err(failed)?;
        Ok(pictures)
    }

    fn start_decoder(&mut self) -> Result<(), String> {
        let (api, input) = (self.api, &self.input);
        // SAFETY: the stream is open, and each call takes what the ones before it made, checked not to be null
        unsafe {
            let decoder = (api.avcodec_find_decoder)(get(input.parameters, PARAMETERS_CODEC_ID));
            if decoder.is_null() {
                return Err("this build can't decode the file's video".into());
            }
            self.codec = (api.avcodec_alloc_context3)(decoder);
            self.packet = (api.av_packet_alloc)();
            self.decoded = (api.av_frame_alloc)();
            self.filtered = (api.av_frame_alloc)();
            if [self.codec, self.packet, self.decoded, self.filtered].contains(&null_mut()) {
                return Err("out of memory".into());
            }
            let code = (api.avcodec_parameters_to_context)(self.codec, input.parameters);
            if code < 0 {
                return Err(api.error("can't start the decoder", code));
            }
            set::<c_int>(self.codec, CODEC_THREAD_COUNT, 0);
            set::<c_int>(self.codec, CODEC_THREAD_TYPE, THREADS);
            set::<Rational>(self.codec, CODEC_PKT_TIMEBASE, get(input.stream, STREAM_TIME_BASE));
            let code = (api.avcodec_open2)(self.codec, decoder, null_mut());
            if code < 0 {
                return Err(api.error("can't start the decoder", code));
            }
            if self.start > 0.0 {
                let (tick, first) = input.clock();
                // where it can't seek it decodes from the beginning, and `next` drops what comes before the start
                (api.av_seek_frame)(input.format, input.index, (self.start / tick) as i64 + first, SEEK_BACKWARD);
            }
        }
        Ok(())
    }

    /// buffer -> the filters -> the format -> buffersink
    fn make_filters(&mut self, filters: &str) -> Result<(), String> {
        let api = self.api;
        let format = if self.format == Format::Nv12 { "nv12" } else { "rgb24" };
        let comma = if filters.is_empty() { "" } else { "," };
        let chain = CString::new(format!("{filters}{comma}format={format}")).map_err(|e| e.to_string())?;
        // SAFETY: the stream and codec are open, and each call takes what the ones before it made, checked not to be null
        unsafe {
            let (base, aspect) = (get::<Rational>(self.input.stream, STREAM_TIME_BASE), get::<Rational>(self.input.parameters, PARAMETERS_SAMPLE_ASPECT_RATIO));
            let aspect = if aspect.num == 0 { Rational { num: 1, den: 1 } } else { aspect };
            let args = format!(
                "video_size={}x{}:pix_fmt={}:time_base={}/{}:pixel_aspect={}/{}",
                get::<c_int>(self.codec, CODEC_WIDTH),
                get::<c_int>(self.codec, CODEC_HEIGHT),
                get::<c_int>(self.codec, CODEC_PIX_FMT),
                base.num,
                base.den,
                aspect.num,
                aspect.den
            );
            let args = CString::new(args).map_err(|e| e.to_string())?;
            self.graph = (api.avfilter_graph_alloc)();
            if self.graph.is_null() {
                return Err("out of memory".into());
            }
            let ends = [(&mut self.source, c"buffer", c"in", args.as_ptr()), (&mut self.sink, c"buffersink", c"out", null())];
            for (end, filter, name, args) in ends {
                let code = (api.avfilter_graph_create_filter)(end, (api.avfilter_get_by_name)(filter.as_ptr()), name.as_ptr(), args, null_mut(), self.graph);
                if code < 0 {
                    return Err(api.error("can't make the filters", code));
                }
            }
            // what the chain leaves open: its input is fed by our source, its output feeds our sink
            let (mut outputs, mut inputs) = ((api.avfilter_inout_alloc)(), (api.avfilter_inout_alloc)());
            let code = if outputs.is_null() || inputs.is_null() {
                INVALID
            } else {
                for (list, name, end) in [(outputs, c"in", self.source), (inputs, c"out", self.sink)] {
                    set(list, INOUT_NAME, (api.av_strdup)(name.as_ptr()));
                    set(list, INOUT_FILTER_CTX, end);
                    set::<c_int>(list, INOUT_PAD_IDX, 0);
                    set::<Ptr>(list, INOUT_NEXT, null_mut());
                }
                (api.avfilter_graph_parse_ptr)(self.graph, chain.as_ptr(), &mut inputs, &mut outputs, null_mut())
            };
            (api.avfilter_inout_free)(&mut inputs);
            (api.avfilter_inout_free)(&mut outputs);
            let code = if code < 0 { code } else { (api.avfilter_graph_config)(self.graph, null_mut()) };
            if code < 0 {
                return Err(api.error("the filters don't fit", code));
            }
        }
        Ok(())
    }

    /// the next picture into `self.picture`, and its time in seconds; none at the end. those before the start are
    /// dropped.
    pub fn next(&mut self) -> Result<Option<f64>, String> {
        let api = self.api;
        let failed = |code| api.error("decoding the video failed", code);
        // SAFETY: `open` made all of these, and FFmpeg fills `filtered` with a picture of the size its fields say
        unsafe {
            let tick = (api.av_buffersink_get_time_base)(self.sink).value().unwrap_or(1.0);
            let (stream_tick, first) = self.input.clock();
            loop {
                match (api.av_buffersink_get_frame)(self.sink, self.filtered) {
                    END_OF_FILE => return Ok(None),
                    AGAIN => {
                        if !self.feed().map_err(failed)? {
                            return Ok(None);
                        }
                    }
                    code if code < 0 => return Err(failed(code)),
                    _ => {
                        let at = match get::<i64>(self.filtered, FRAME_PTS) {
                            NO_TIMESTAMP => self.filtered_count as f64 * self.step,
                            pts => pts as f64 * tick - first as f64 * stream_tick,
                        };
                        self.filtered_count += 1;
                        let size = (get::<c_int>(self.filtered, FRAME_WIDTH) as usize, get::<c_int>(self.filtered, FRAME_HEIGHT) as usize);
                        let wanted = at + self.step / 2.0 >= self.start;
                        if size != (self.width, self.height) {
                            (api.av_frame_unref)(self.filtered);
                            return Err(format!("a picture came out as {}x{}, not {}x{}", size.0, size.1, self.width, self.height));
                        }
                        if wanted {
                            self.keep_idet();
                            self.copy_out();
                        }
                        (api.av_frame_unref)(self.filtered);
                        if wanted {
                            return Ok(Some(at));
                        }
                    }
                }
            }
        }
    }

    /// gives the filters one more decoded picture, or the end; false once everything has come out.
    fn feed(&mut self) -> Result<bool, c_int> {
        let (api, checked) = (self.api, |code: c_int| if code < 0 { Err(code) } else { Ok(true) });
        // SAFETY: as in `next`; a null frame or packet is how FFmpeg is told of the end
        unsafe {
            loop {
                match (api.avcodec_receive_frame)(self.codec, self.decoded) {
                    AGAIN if self.ended => return Ok(false),
                    AGAIN => match (api.av_read_frame)(self.input.format, self.packet) {
                        code if code < 0 => {
                            self.ended = true;
                            (api.avcodec_send_packet)(self.codec, null_mut());
                        }
                        _ => {
                            // a broken packet is left out, as players do
                            if get::<c_int>(self.packet, PACKET_STREAM_INDEX) == self.input.index {
                                (api.avcodec_send_packet)(self.codec, self.packet);
                            }
                            (api.av_packet_unref)(self.packet);
                        }
                    },
                    END_OF_FILE if self.flushed => return Ok(false),
                    END_OF_FILE => {
                        self.flushed = true;
                        return checked((api.av_buffersrc_add_frame_flags)(self.source, null_mut(), 0));
                    }
                    code if code < 0 => return Err(code),
                    _ => {
                        let mut pts = get::<i64>(self.decoded, FRAME_BEST_EFFORT_TIMESTAMP);
                        if pts == NO_TIMESTAMP {
                            pts = (self.decoded_count as f64 * self.step / self.input.clock().0).round() as i64;
                        }
                        set(self.decoded, FRAME_PTS, pts);
                        self.decoded_count += 1;
                        let code = (api.av_buffersrc_add_frame_flags)(self.source, self.decoded, KEEP_REFERENCE);
                        (api.av_frame_unref)(self.decoded);
                        return checked(code);
                    }
                }
            }
        }
    }

    /// idet's multi-frame totals, when the chain has it: they ride on each picture's metadata ("123.00"), each the
    /// count so far, so the last picture's are the whole run's.
    ///
    /// # Safety
    /// `filtered` holds a picture.
    unsafe fn keep_idet(&mut self) {
        let keys = [c"lavfi.idet.multiple.tff", c"lavfi.idet.multiple.bff", c"lavfi.idet.multiple.progressive"];
        for (total, key) in self.idet.iter_mut().zip(keys) {
            unsafe {
                let entry = (self.api.av_dict_get)(get(self.filtered, FRAME_METADATA), key.as_ptr(), null_mut(), 0);
                if !entry.is_null() {
                    let text = CStr::from_ptr(get::<*const c_char>(entry, ENTRY_VALUE));
                    *total = text.to_str().ok().and_then(|t| t.trim().parse().ok()).unwrap_or(*total);
                }
            }
        }
    }

    /// copies the picture out row by row, the planes one after the other.
    ///
    /// # Safety
    /// `filtered` holds a picture of the size and format this was opened for.
    unsafe fn copy_out(&mut self) {
        let (width, height) = (self.width, self.height);
        let planes: &[(usize, usize)] = match self.format {
            Format::Rgb => &[(width * 3, height)],
            Format::Nv12 => &[(width, height), (width, height / 2)],
        };
        let mut out = self.picture.as_mut_slice();
        for (plane, &(row, rows)) in planes.iter().enumerate() {
            let (data, stride) = unsafe { (get::<*const u8>(self.filtered, FRAME_DATA + plane * 8), get::<c_int>(self.filtered, FRAME_LINESIZE + plane * 4)) };
            for y in 0..rows {
                let (to, rest) = out.split_at_mut(row);
                to.copy_from_slice(unsafe { std::slice::from_raw_parts(data.offset(y as isize * stride as isize), row) });
                out = rest;
            }
        }
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        // SAFETY: each was made by `open`, or is null, which these take; `input` closes after them
        unsafe {
            (self.api.avfilter_graph_free)(&mut self.graph);
            (self.api.av_frame_free)(&mut self.decoded);
            (self.api.av_frame_free)(&mut self.filtered);
            (self.api.av_packet_free)(&mut self.packet);
            (self.api.avcodec_free_context)(&mut self.codec);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_reads_and_seeks_only_in_its_stretch_of_the_file() {
        let path = std::env::temp_dir().join(format!("hd-movies-source-{}", std::process::id()));
        std::fs::write(&path, b"before MOVIE after").unwrap();
        let file = File::open(&path).unwrap();
        let mut reader = Reader { source: Source::part(&file, 7, 5).unwrap(), at: 0 };
        let handle: Ptr = (&raw mut reader).cast();
        let mut out = [0u8; 16];
        // SAFETY: the reader and buffer outlive the calls, as FFmpeg's would
        unsafe {
            assert_eq!(read(handle, out.as_mut_ptr(), 16), 5);
            assert_eq!(&out[..5], b"MOVIE");
            assert_eq!(read(handle, out.as_mut_ptr(), 16), END_OF_FILE);
            assert_eq!(seek(handle, 0, WHENCE_SIZE), 5);
            assert_eq!(seek(handle, -2, 2), 3);
            assert_eq!(read(handle, out.as_mut_ptr(), 16), 2);
            assert_eq!(&out[..2], b"IE");
            assert_eq!(seek(handle, -1, 0), INVALID as i64);
        }
        drop((reader, file));
        std::fs::remove_file(&path).unwrap();
    }
}
