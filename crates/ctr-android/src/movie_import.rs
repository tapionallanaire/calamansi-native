//! The HD movie import (`hd_movies` crate) for the app: the device's own H.264 encoder, and
//! `org.calamansi.native3ds.movies.HdMovies`' native side.

use std::mem::MaybeUninit;
use std::os::fd::BorrowedFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use hd_movies::{ClipWriter, Encoder, Progress, PICTURE};
use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jint, jstring};
use jni::JNIEnv;
use ndk::media::media_codec::{DequeuedInputBufferResult, DequeuedOutputBufferInfoResult, MediaCodec, MediaCodecDirection};
use ndk::media::media_format::MediaFormat;
use parking_lot::Mutex;

use crate::{android_log, jstr, ret_jstr};

/// MediaCodec's buffer flags and NV12.
const KEY_FRAME: u32 = 1;
const CODEC_CONFIG: u32 = 2;
const END_OF_STREAM: u32 = 4;
const YUV420_SEMI_PLANAR: i32 = 21;
const FRAME_US: u64 = 33_333;
/// waits of 20 ms with nothing coming out, 10 s, before a finishing encoder is given up on.
const IDLE_WAITS: u32 = 500;

struct Codec {
    codec: MediaCodec,
    stride: usize,
    slice: usize,
    clip: ClipWriter,
    queued: u64,
}

fn open_encoder(clip: ClipWriter) -> Result<Box<dyn Encoder>, String> {
    let codec = MediaCodec::from_encoder_type("video/avc").ok_or("This device has no H.264 encoder.")?;
    let mut format = MediaFormat::new();
    format.set_str("mime", "video/avc");
    format.set_i32("width", PICTURE.0 as i32);
    format.set_i32("height", PICTURE.1 as i32);
    format.set_i32("color-format", YUV420_SEMI_PLANAR);
    format.set_i32("bitrate", 10_000_000);
    format.set_i32("bitrate-mode", 1); // variable
    format.set_i32("frame-rate", 30);
    format.set_i32("i-frame-interval", 1);
    format.set_i32("max-bframes", 0);
    codec.configure(&format, None, MediaCodecDirection::Encoder).map_err(|e| format!("The H.264 encoder can't be set up: {e:?}"))?;
    codec.start().map_err(|e| format!("The H.264 encoder won't start: {e:?}"))?;
    let input = codec.input_format();
    let stride = input.i32("stride").unwrap_or(0).max(PICTURE.0 as i32) as usize;
    let slice = input.i32("slice-height").unwrap_or(0).max(PICTURE.1 as i32) as usize;
    log::info!("HD movie import: encoding with {} (input stride {stride}, slice {slice})", codec.name().unwrap_or_default());
    Ok(Box::new(Codec { codec, stride, slice, clip, queued: 0 }))
}

fn failed(error: impl std::fmt::Debug) -> String {
    format!("encoding: {error:?}")
}

/// copies a packed picture's rows into a buffer where they are `stride` apart; how many bytes of it are used.
fn fill(room: &mut [MaybeUninit<u8>], nv12: &[u8], stride: usize, slice: usize) -> Result<usize, String> {
    let (w, h) = PICTURE;
    // the last row need only be as wide as the picture
    let needed = stride * slice + stride * (h / 2 - 1) + w;
    if room.len() < needed {
        return Err(format!("the encoder's buffer is {} bytes, a picture needs {needed}", room.len()));
    }
    for (y, row) in nv12.chunks_exact(w).enumerate() {
        let at = if y < h { y * stride } else { (slice + y - h) * stride };
        for (to, &from) in room[at..at + w].iter_mut().zip(row) {
            to.write(from);
        }
    }
    Ok((stride * (slice + h / 2)).min(room.len()))
}

impl Codec {
    /// queues a picture or, with none, the end of the stream.
    fn queue(&mut self, nv12: Option<&[u8]>) -> Result<(), String> {
        for _ in 0..1000 {
            match self.codec.dequeue_input_buffer(Duration::from_millis(5)).map_err(failed)? {
                DequeuedInputBufferResult::Buffer(mut buffer) => {
                    let (size, flags) = match nv12 {
                        Some(picture) => (fill(buffer.buffer_mut(), picture, self.stride, self.slice)?, 0),
                        None => (0, END_OF_STREAM),
                    };
                    self.codec.queue_input_buffer(buffer, 0, size, self.queued * FRAME_US, flags).map_err(failed)?;
                    self.queued += 1;
                    return Ok(());
                }
                DequeuedInputBufferResult::TryAgainLater => {
                    self.drain(Duration::ZERO)?;
                }
            }
        }
        Err("the encoder takes no more pictures".into())
    }

    /// writes out what the encoder has done, waiting up to `wait` for each; true once the stream has ended.
    fn drain(&mut self, wait: Duration) -> Result<bool, String> {
        loop {
            match self.codec.dequeue_output_buffer(wait).map_err(failed)? {
                DequeuedOutputBufferInfoResult::TryAgainLater => return Ok(false),
                DequeuedOutputBufferInfoResult::OutputFormatChanged | DequeuedOutputBufferInfoResult::OutputBuffersChanged => {}
                DequeuedOutputBufferInfoResult::Buffer(buffer) => {
                    let info = *buffer.info();
                    let flags = info.flags();
                    let data = &buffer.buffer()[info.offset().max(0) as usize..][..info.size().max(0) as usize];
                    if flags & CODEC_CONFIG != 0 {
                        self.clip.config(data);
                    } else if !data.is_empty() {
                        self.clip.unit(data, flags & KEY_FRAME != 0)?;
                    }
                    self.codec.release_output_buffer(buffer, false).map_err(failed)?;
                    if flags & END_OF_STREAM != 0 {
                        return Ok(true);
                    }
                }
            }
        }
    }
}

impl Encoder for Codec {
    fn push(&mut self, nv12: &[u8]) -> Result<(), String> {
        self.queue(Some(nv12))?;
        self.drain(Duration::ZERO).map(|_| ())
    }

    fn finish(mut self: Box<Self>) -> Result<usize, String> {
        self.queue(None)?;
        for _ in 0..IDLE_WAITS {
            if self.drain(Duration::from_millis(20))? {
                let _ = self.codec.stop();
                return self.clip.finish();
            }
        }
        Err("the encoder never finished".into())
    }
}

// ---- JNI ----

static STATUS: Mutex<String> = Mutex::new(String::new());
static CANCEL: AtomicBool = AtomicBool::new(false);

/// Makes the HD movies into `out` from the game in `rom` and the player's video, read through the descriptor `video`
/// (the caller's, open for the whole call). "ok:" and a summary, or "error:" and what went wrong.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_movies_HdMovies_nativeImport(
    mut env: JNIEnv,
    _cls: JClass,
    rom: JString,
    video: jint,
    out: JString,
) -> jstring {
    android_log::init();
    let [rom, out] = [&rom, &out].map(|s| jstr(&mut env, s));
    let say = |text: String| {
        log::info!("HD movie import: {text}");
        *STATUS.lock() = text;
    };
    let result = if video < 0 {
        Err("The video can't be read: it has no file descriptor.".to_owned())
    } else {
        // SAFETY: HdMovies keeps the descriptor open until this returns; the File is a duplicate of our own
        unsafe { BorrowedFd::borrow_raw(video) }
            .try_clone_to_owned()
            .map_err(|e| format!("The video can't be read: {e}"))
            .and_then(|video| hd_movies::import(Path::new(&rom), &video.into(), Path::new(&out), &open_encoder, &Progress { say: &say, cancel: &CANCEL }))
    };
    STATUS.lock().clear();
    let text = match result {
        Ok(summary) => format!("ok:{summary}"),
        Err(error) => {
            log::error!("HD movie import: {error}");
            format!("error:{error}")
        }
    };
    ret_jstr(&env, &text)
}

/// What the import is doing, "" when it isn't.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_movies_HdMovies_nativeStatus(env: JNIEnv, _cls: JClass) -> jstring {
    let text = STATUS.lock().clone();
    ret_jstr(&env, &text)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_movies_HdMovies_nativeSetCancel(_env: JNIEnv, _cls: JClass, stop: jboolean) {
    CANCEL.store(stop != 0, Ordering::Release);
}

/// Why this build can't import HD movies, "" when it can.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_movies_HdMovies_nativeUnavailable(env: JNIEnv, _cls: JClass) -> jstring {
    ret_jstr(&env, &hd_movies::unavailable().unwrap_or_default())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_calamansi_native3ds_movies_HdMovies_nativeSupports(mut env: JNIEnv, _cls: JClass, title_id: JString) -> jboolean {
    hd_movies::supports(&jstr(&mut env, &title_id)) as jboolean
}
