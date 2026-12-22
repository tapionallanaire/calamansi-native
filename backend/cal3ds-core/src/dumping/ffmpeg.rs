// SPDX-License-Identifier: GPL-3.0-or-later
//! Records with the program FFmpeg.
//!
//! Picture and sound go to one process each, over its standard input, and into one file each next to the recording. At
//! the end a third process puts the two together without encoding them again. A single process with two inputs would stop
//! reading pictures while it waits for sound, and the emulation, which waits for the pictures, would never make any.

use super::{AUDIO_BITRATE, FRAME_RATE, KEY_FRAME_INTERVAL, Samples, Stream, Streams, VIDEO_BITRATE};
use cal3ds_api::dsp::SAMPLE_RATE;
use cal3ds_api::gpu::{FRAME_TICKS, Screenshot};
use cal3ds_api::settings::VideoEncoderSettings;
use cal3ds_common::math::ParamPackage;
use cal3ds_kernel::timing::CLOCK_HZ;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::thread::JoinHandle;

const PROGRAM: &str = "ffmpeg";
/// The defaults of the C++ frontend.
const FORMAT: &str = "webm";
const VIDEO_ENCODER: &str = "libvpx-vp9";
const VIDEO_OPTIONS: &str = "quality:realtime,speed:6,tile-columns:4,frame-parallel:1,threads:8,row-mt:1";
const AUDIO_ENCODER: &str = "libvorbis";

/// Pixel formats that are a surface of a graphics API, and the device each needs.
const HARDWARE_FORMATS: [(&str, &str); 12] = [
    ("vaapi", "vaapi"),
    ("vdpau", "vdpau"),
    ("qsv", "qsv"),
    ("cuda", "cuda"),
    ("d3d11", "d3d11va"),
    ("d3d12", "d3d12va"),
    ("dxva2_vld", "dxva2"),
    ("videotoolbox_vld", "videotoolbox"),
    ("vulkan", "vulkan"),
    ("opencl", "opencl"),
    ("drm_prime", "drm"),
    ("amf", "amf"),
];

fn command() -> Command {
    let mut command = Command::new(PROGRAM);
    command.args(["-hide_banner", "-loglevel", "error", "-y"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// What FFmpeg says about itself.
fn ask(question: &[&str]) -> Result<String, String> {
    let answer = command().args(question).stdin(Stdio::null()).output();
    let answer = answer.map_err(|error| format!("FFmpeg cannot be started: {error}"))?;
    Ok(String::from_utf8_lossy(&answer.stdout).into_owned())
}

pub fn encoders(audio: bool) -> Vec<(String, String)> {
    ask(&["-encoders"]).map(|list| parse_encoders(&list, audio)).unwrap_or_else(|error| {
        log::warn!("{error}");
        Vec::new()
    })
}

/// Lines like ` V....D libx264              libx264 H.264 / AVC (codec h264)`, below one of dashes.
pub(super) fn parse_encoders(list: &str, audio: bool) -> Vec<(String, String)> {
    let kind = if audio { 'A' } else { 'V' };
    let lines = list.lines().map(str::trim).skip_while(|line| !line.starts_with("---")).skip(1);
    lines
        .filter(|line| line.starts_with(kind))
        .filter_map(|line| {
            let (name, description) = line.split_once(' ')?.1.trim_start().split_once(' ')?;
            Some((name.to_owned(), description.trim().to_owned()))
        })
        .collect()
}

/// What an encoder takes, from `-h encoder=name`.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Abilities {
    pub pixel_formats: Vec<String>,
    pub sample_formats: Vec<String>,
    pub sample_rates: Vec<u32>,
}

/// `None` if the text is not about that encoder. FFmpeg also answers for the name of a codec, with its encoders.
pub(super) fn parse_abilities(help: &str, encoder: &str) -> Option<Abilities> {
    let heading = format!("Encoder {encoder} [");
    help.lines().find(|line| line.starts_with(&heading))?;
    let list = |name: &str| {
        let line = help.lines().find_map(|line| line.trim_start().strip_prefix(name));
        line.unwrap_or_default().split_whitespace()
    };
    Some(Abilities {
        pixel_formats: list("Supported pixel formats:").map(str::to_owned).collect(),
        sample_formats: list("Supported sample formats:").map(str::to_owned).collect(),
        sample_rates: list("Supported sample rates:").filter_map(|rate| rate.parse().ok()).collect(),
    })
}

fn abilities(encoder: &str) -> Result<Abilities, String> {
    parse_abilities(&ask(&["-h", &format!("encoder={encoder}")])?, encoder)
        .ok_or_else(|| format!("FFmpeg has no encoder {encoder}"))
}

/// Options of the user. Those that FFmpeg does not know are taken out.
#[derive(Clone, Default)]
struct Options(Vec<(String, String)>);

impl Options {
    fn parse(text: &str, suffix: &str) -> Self {
        Self(ParamPackage::parse(text).0.into_iter().map(|(key, value)| (key + suffix, value)).collect())
    }
    fn args(&self) -> impl Iterator<Item = String> {
        self.0.iter().flat_map(|(key, value)| [format!("-{key}"), value.clone()])
    }
    /// Whether the error is about one of these.
    fn forget(&mut self, error: &str) -> bool {
        let unknown = |key: &str| error.contains(&format!("Unrecognized option '{key}'"));
        let count = self.0.len();
        self.0.retain(|(key, _)| !unknown(key));
        self.0.len() != count
    }
}

pub(super) struct Recipe {
    path: PathBuf,
    /// In front of the first input.
    device: Vec<String>,
    filters: String,
    video: Vec<String>,
    video_options: Options,
    audio: Vec<String>,
    audio_options: Options,
    format: Option<String>,
    format_options: Options,
}

fn strings<const N: usize>(args: [&str; N]) -> Vec<String> {
    args.map(str::to_owned).to_vec()
}

/// A path that begins with a dash is no option, and one with a colon names no protocol.
fn file_arg(path: &Path) -> OsString {
    let mut arg = OsString::from("file:");
    arg.push(path);
    arg
}

impl Recipe {
    fn new(path: &Path, settings: &VideoEncoderSettings) -> Result<Self, String> {
        fn or<'a>(value: &'a str, default: &'a str) -> &'a str {
            if value.is_empty() { default } else { value }
        }
        let video_encoder = or(&settings.video_encoder, VIDEO_ENCODER);
        let audio_encoder = or(&settings.audio_encoder, AUDIO_ENCODER);
        let bitrate = |value: u64, default: u64| if value == 0 { default } else { value }.to_string();

        // The default options are for the default encoder.
        let video_options = match settings.video_encoder.as_str() {
            "" => or(&settings.video_encoder_options, VIDEO_OPTIONS),
            _ => &settings.video_encoder_options,
        };
        let mut video_options = Options::parse(video_options, ":v");
        let mut pixel_format = None;
        video_options.0.retain(|(key, value)| {
            let is_it = key == "pixel_format:v";
            if is_it {
                pixel_format = Some(value.clone());
            }
            !is_it
        });

        let takes = abilities(video_encoder)?;
        // Of formats with an odd number of rows or columns most encoders make nothing.
        let mut filters = format!("crop=trunc(iw/2)*2:trunc(ih/2)*2,fps={FRAME_RATE}");
        let mut device = Vec::new();
        let hardware = |format: &str| HARDWARE_FORMATS.iter().find(|entry| entry.0 == format).map(|entry| entry.1);
        let format = pixel_format.or_else(|| match &takes.pixel_formats[..] {
            [] => Some("yuv420p".into()),
            formats => formats.iter().find(|format| hardware(format).is_none()).cloned(),
        });
        let mut video = strings(["-c:v", video_encoder]);
        if let Some(format) = format {
            video.extend(strings(["-pix_fmt", &format]));
        } else {
            // The encoder only takes surfaces, so pictures are uploaded. All such encoders take NV12.
            let name = takes.pixel_formats.iter().find_map(|format| hardware(format));
            let name = name.ok_or("no pixel format of the encoder is usable")?;
            device = strings(["-init_hw_device", &format!("{name}=dump"), "-filter_hw_device", "dump"]);
            filters += ",format=nv12,hwupload";
        }
        video.extend(strings(["-b:v", &bitrate(settings.video_bitrate, VIDEO_BITRATE)]));
        video.extend(strings(["-g:v", &KEY_FRAME_INTERVAL.to_string()]));

        let takes = abilities(audio_encoder)?;
        let mut audio = strings(["-c:a", audio_encoder, "-ac", "2"]);
        audio.extend(strings(["-ar", &sample_rate(&takes.sample_rates).to_string()]));
        audio.extend(strings(["-sample_fmt", takes.sample_formats.first().map_or("s16p", String::as_str)]));
        audio.extend(strings(["-b:a", &bitrate(settings.audio_bitrate, AUDIO_BITRATE)]));

        // An unknown name leaves the choice to the name of the file, and so does no name.
        let format = match settings.output_format.as_str() {
            "" if path.extension().is_none() => Some(FORMAT),
            "" => None,
            format if ask(&["-h", &format!("muxer={format}")])?.contains(&format!("Muxer {format} [")) => Some(format),
            format => {
                log::warn!("FFmpeg has no format {format}");
                None
            }
        };
        Ok(Self {
            path: path.to_owned(),
            device,
            filters,
            video,
            video_options,
            audio,
            audio_options: Options::parse(&settings.audio_encoder_options, ":a"),
            format: format.map(str::to_owned),
            format_options: Options::parse(&settings.format_options, ""),
        })
    }

    /// Where one of the streams is kept until the end. NUT takes nearly every codec and keeps exact times.
    pub(super) fn part(&self, name: &str) -> PathBuf {
        let mut path = self.path.clone().into_os_string();
        path.push(format!(".{name}.nut"));
        path.into()
    }

    fn video(&self, width: u32, height: u32) -> Result<Process, String> {
        let mut command = command();
        command.args(&self.device);
        command.args(["-f", "rawvideo", "-pixel_format", "rgba", "-video_size", &format!("{width}x{height}")]);
        command.args(["-framerate", &format!("{CLOCK_HZ}/{FRAME_TICKS}"), "-i", "pipe:0", "-vf", &self.filters]);
        command.args(&self.video).args(self.video_options.args());
        Process::start(command.args(["-f", "nut"]).arg(file_arg(&self.part("video"))))
    }
    fn audio(&self) -> Result<Process, String> {
        let mut command = command();
        command.args(["-f", "s16le", "-ar", &SAMPLE_RATE.to_string(), "-ac", "2", "-i", "pipe:0"]);
        command.args(&self.audio).args(self.audio_options.args());
        Process::start(command.args(["-f", "nut"]).arg(file_arg(&self.part("audio"))))
    }

    /// Puts together what there is. If that fails the parts stay, as they can still be played.
    fn close(&self) -> Result<(), String> {
        let parts = [self.part("video"), self.part("audio")];
        let there = |path: &&PathBuf| path.metadata().is_ok_and(|data| data.len() > 0);
        let parts: Vec<_> = parts.iter().filter(there).collect();
        if parts.is_empty() {
            return Err("nothing was recorded".into());
        }
        let mut command = command();
        for part in &parts {
            command.arg("-i").arg(file_arg(part));
        }
        for index in 0..parts.len() {
            command.args(["-map", &index.to_string()]);
        }
        command.args(["-c", "copy"]).args(self.format_options.args());
        if let Some(format) = &self.format {
            command.args(["-f", format]);
        }
        Process::start(command.arg(file_arg(&self.path)))?.end()?;
        for part in parts {
            let _ = std::fs::remove_file(part);
        }
        Ok(())
    }

    fn remove_parts(&self) {
        for name in ["video", "audio"] {
            let _ = std::fs::remove_file(self.part(name));
        }
    }

    /// Makes a very short recording, because FFmpeg finds out about most mistakes only when it has data.
    fn rehearse(&self, width: u32, height: u32) -> Result<(), String> {
        let mut video = self.video(width, height)?;
        let picture = [0, 0, 0, 255].repeat(width as usize * height as usize);
        (0..4).try_for_each(|_| video.write(&picture))?;
        video.end()?;
        let mut audio = self.audio()?;
        audio.write(&[0; 4 * 4096])?;
        audio.end()?;
        let closed = self.close();
        let _ = std::fs::remove_file(&self.path);
        closed
    }
}

/// The rate of the console if the encoder takes it, else the first of the encoder's.
pub(super) fn sample_rate(rates: &[u32]) -> u32 {
    rates.first().copied().filter(|_| !rates.contains(&SAMPLE_RATE)).unwrap_or(SAMPLE_RATE)
}

struct Process {
    child: Child,
    input: Option<ChildStdin>,
    /// Read all the time, or the process would wait for a full pipe.
    errors: Option<JoinHandle<String>>,
}

impl Process {
    fn start(command: &mut Command) -> Result<Self, String> {
        log::debug!("{command:?}");
        let command = command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|error| format!("FFmpeg cannot be started: {error}"))?;
        let errors = child.stderr.take().map(|mut pipe| {
            std::thread::spawn(move || {
                let mut text = Vec::new();
                let _ = pipe.read_to_end(&mut text);
                String::from_utf8_lossy(&text).trim().to_owned()
            })
        });
        Ok(Self { input: child.stdin.take(), child, errors })
    }

    /// The error is what the process had to say, if it has ended.
    fn write(&mut self, data: &[u8]) -> Result<(), String> {
        let written = self.input.as_mut().map(|input| input.write_all(data));
        match written {
            Some(Ok(())) => Ok(()),
            _ => Err(self.end().err().unwrap_or_else(|| "FFmpeg stopped early".into())),
        }
    }

    /// Lets the process finish.
    fn end(&mut self) -> Result<(), String> {
        self.input = None;
        let status = self.child.wait().map_err(|error| error.to_string())?;
        let errors = self.errors.take().and_then(|thread| thread.join().ok()).unwrap_or_default();
        if !status.success() {
            return Err(format!("FFmpeg failed ({status}): {errors}"));
        }
        if !errors.is_empty() {
            log::warn!("FFmpeg: {errors}");
        }
        Ok(())
    }
}

struct Video {
    recipe: Arc<Recipe>,
    process: Option<Process>,
}

impl Stream<Screenshot> for Video {
    fn process(&mut self, frame: Screenshot) -> Result<(), String> {
        if self.process.is_none() {
            self.process = Some(self.recipe.video(frame.width, frame.height)?);
        }
        self.process.as_mut().map_or(Ok(()), |process| process.write(&frame.rgba))
    }
    fn flush(&mut self) -> Result<(), String> {
        self.process.as_mut().map_or(Ok(()), Process::end)
    }
}

struct Audio {
    recipe: Arc<Recipe>,
    process: Option<Process>,
}

impl Stream<Samples> for Audio {
    fn process(&mut self, samples: Samples) -> Result<(), String> {
        if self.process.is_none() {
            self.process = Some(self.recipe.audio()?);
        }
        self.process.as_mut().map_or(Ok(()), |process| process.write(bytemuck::cast_slice(&samples)))
    }
    fn flush(&mut self) -> Result<(), String> {
        self.process.as_mut().map_or(Ok(()), Process::end)
    }
}

pub(super) fn start(path: &Path, settings: &VideoEncoderSettings, width: u32, height: u32) -> Result<Streams, String> {
    let mut recipe = Recipe::new(path, settings)?;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|error| format!("{}: {error}", folder.display()))?;
    }
    while let Err(error) = recipe.rehearse(width, height) {
        recipe.remove_parts();
        let options = [&mut recipe.video_options, &mut recipe.audio_options, &mut recipe.format_options];
        if !options.into_iter().any(|options| options.forget(&error)) {
            return Err(error);
        }
        log::warn!("Option not found: {error}");
    }
    let recipe = Arc::new(recipe);
    Ok(Streams {
        video: Box::new(Video { recipe: recipe.clone(), process: None }),
        audio: Box::new(Audio { recipe: recipe.clone(), process: None }),
        close: Box::new(move || recipe.close()),
    })
}
