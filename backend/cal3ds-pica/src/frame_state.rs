// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-rasterizer-base`: Rasterizer trait, shared draw-state uniforms, PICA float types, Morton helpers and the frame text dump.
//!
//! Text dump of everything the emulated GPU is asked to do in a frame (`frame_state_dump`): command lists, every draw
//! with its PICA state, fills, transfers, traffic of the surface cache and host render passes, in order. Only in
//! profiling builds ([`PROFILING`]); in others the calls cost nothing.
//!
//! Set the system property `debug.azahar.dump_frame` to a new value while a game runs. The next VBlank periods go to
//! `/sdcard/Android/data/<package>/files/frame-dump-<value>.txt` and into the log.
//!
//! With a value that starts with `gpu` the dump also says how long the GPU took over each render pass, copy and
//! transfer. The renderer waits for the GPU after each of them, so the frame takes much longer than usual. With `gpud`
//! it waits after every draw, which then is a render pass of its own: the times tell the draws of a pass apart, and add
//! up to more than the pass takes as a whole.
//!
//! Dumps are also taken at the times that `diag.txt` gives, and unasked when a game has been slow for a while.
//!
//! Callers: [`line`] with a closure, [`draw`]; the scheduler asks [`times_gpu`] and [`times_draws`]; the GPU calls
//! [`on_vblank`] and [`on_game_start`], which stand for those of `diagnostics` as well.

use crate::F24;
use crate::core::PicaState;
use crate::regs::{DepthBuffering, RegsInternal};
use cal3ds_common::logging::{PROFILING, diagnostics};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const TRIGGER_PROPERTY: &str = "debug.azahar.dump_frame";
const VBLANKS_PER_DUMP: u32 = 5;
/// With GPU times a game frame is wanted that starts with the GPU idle, which the first is not.
const VBLANKS_PER_TIMED_DUMP: u32 = 4;
const TIMED_PREFIX: &str = "gpu";
const TIMED_DRAWS_PREFIX: &str = "gpud";
const AUTOMATIC_PREFIX: &str = "gpu-slow-";
const VBLANK_LINE: &str = "=== vblank\n";

/// 120 VBlanks take 2.0 s at full speed. Five such stretches in a row below 95% of it make a game slow.
const SPEED_WINDOW_VBLANKS: u32 = 120;
const SLOW_WINDOW: Duration = Duration::from_millis(2105);
const SLOW_WINDOWS: u32 = 5;
/// Dumps taken unasked: how many, how far into the game the first is, and how far apart they are.
const AUTOMATIC_DUMPS: u32 = 3;
const AUTOMATIC_FIRST: Duration = Duration::from_secs(45);
const AUTOMATIC_APART: Duration = Duration::from_secs(120);
/// How soon after a dump that caught nothing the next may be taken.
const AUTOMATIC_AGAIN: Duration = Duration::from_secs(20);

static ACTIVE: AtomicBool = AtomicBool::new(false);
static TIMES_GPU: AtomicBool = AtomicBool::new(false);
static TIMES_DRAWS: AtomicBool = AtomicBool::new(false);
static RECORDER: Mutex<Recorder> = Mutex::new(Recorder::new());

fn recorder() -> MutexGuard<'static, Recorder> {
    RECORDER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a dump is being recorded.
#[inline]
pub fn is_active() -> bool {
    PROFILING && ACTIVE.load(Relaxed)
}
/// Whether the dump also wants the GPU time of each piece of work.
#[inline]
pub fn times_gpu() -> bool {
    PROFILING && TIMES_GPU.load(Relaxed)
}
/// Whether it wants the GPU time of each draw on its own.
#[inline]
pub fn times_draws() -> bool {
    PROFILING && TIMES_DRAWS.load(Relaxed)
}
/// Adds a line to the dump. `text` is only called while there is one.
#[inline]
pub fn line(text: impl FnOnce() -> String) {
    if is_active() {
        // Made before the lock is taken: it may take a while, or say something here itself.
        let text = text();
        if let Some(dump) = &mut recorder().dump {
            dump.line(&text);
        }
    }
}
/// Adds the state of a draw. `vs_hash` is only called while there is a dump.
#[inline]
pub fn draw(regs: &RegsInternal, hardware_shader: bool, indexed: bool, vs_hash: impl FnOnce() -> u64) {
    if is_active() {
        let hash = vs_hash();
        if let Some(dump) = &mut recorder().dump {
            dump.add_draw(regs, if hardware_shader { "hw" } else { "sw" }, indexed, hash);
        }
    }
}
/// Writes a file next to the dumps, such as a generated shader.
pub fn save_file(name: &str, data: &[u8]) {
    if PROFILING && let Some(dir) = diagnostics::files_dir() {
        write_file(&dir.join("shaders").join(name), data);
    }
}
/// Once per emulated VBlank: ends the dump that is being recorded, or starts one that is wanted.
pub fn on_vblank() {
    if !PROFILING {
        return;
    }
    diagnostics::on_vblank();
    let mut recorder = recorder();
    let ended =
        recorder.vblank(Instant::now(), &diagnostics::frame_dump_times(), diagnostics::automatic_frame_dumps(), || {
            diagnostics::property(TRIGGER_PROPERTY)
        });
    let name = recorder.dump.as_ref().map(|dump| dump.name.as_str());
    TIMES_GPU.store(name.is_some_and(|name| name.starts_with(TIMED_PREFIX)), Relaxed);
    TIMES_DRAWS.store(name.is_some_and(|name| name.starts_with(TIMED_DRAWS_PREFIX)), Relaxed);
    ACTIVE.store(name.is_some(), Relaxed);
    drop(recorder);

    if let Some(mut dump) = ended {
        dump.file = diagnostics::files_dir().map(|dir| dir.join(format!("frame-dump-{}.txt", dump.name)));
        // By a thread of its own: this one is the game's, the file goes to storage that may hold a write up for
        // seconds, and the lines for the log are more than its queue takes at once.
        let writer = std::thread::Builder::new().name("FrameDump".into());
        if let Err(error) = writer.spawn(move || dump.write()) {
            log::warn!(target: "HW.GPU", "FrameDump: no thread to write it ({error})");
        }
    }
}
/// A game starts, or a state was loaded, which makes the emulated GPU anew: the times of dumps count from here, and
/// so does the number of those taken unasked. Otherwise the second game of a session gets its first dump a second in,
/// and the third none.
pub fn on_game_start() {
    if PROFILING {
        diagnostics::on_game_start();
        recorder().game_start();
    }
}

/// Says when to dump, and holds the dump that is being recorded.
struct Recorder {
    dump: Option<FrameStateDump>,
    /// What the property held when it was last looked at. `None` until then.
    last_property: Option<String>,
    game: Game,
    last_automatic: Option<Instant>,
}
/// What begins again with each game.
struct Game {
    first_vblank: Option<Instant>,
    /// How many of the dumps asked for ahead of time are done.
    scheduled: usize,
    window_start: Option<Instant>,
    window_vblanks: u32,
    slow_windows: u32,
    automatic_dumps: u32,
}
impl Game {
    const NEW: Self = Self {
        first_vblank: None,
        scheduled: 0,
        window_start: None,
        window_vblanks: 0,
        slow_windows: 0,
        automatic_dumps: 0,
    };
}
impl Recorder {
    const fn new() -> Self {
        Self { dump: None, last_property: None, game: Game::NEW, last_automatic: None }
    }
    fn game_start(&mut self) {
        self.game = Game::NEW;
    }
    /// Returns the dump if it ends here.
    fn vblank(
        &mut self,
        now: Instant,
        times: &[u32],
        automatic: bool,
        property: impl FnOnce() -> Option<String>,
    ) -> Option<FrameStateDump> {
        if let Some(dump) = &mut self.dump {
            if !dump.vblank() {
                return None;
            }
            let dump = self.dump.take()?;
            // One taken unasked that caught nothing being drawn (a game still starting, a menu that stands still) does
            // not count as one of the few, and another may follow soon.
            if dump.name.starts_with(AUTOMATIC_PREFIX)
                && self.game.automatic_dumps > 0
                && !dump.text.contains("vk renderpass begin")
            {
                self.game.automatic_dumps -= 1;
                self.last_automatic =
                    self.last_automatic.and_then(|at| at.checked_sub(AUTOMATIC_APART - AUTOMATIC_AGAIN));
            }
            return Some(dump);
        }
        let name = self.wanted(now, times, automatic, property)?;
        let vblanks = if name.starts_with(TIMED_PREFIX) { VBLANKS_PER_TIMED_DUMP } else { VBLANKS_PER_DUMP };
        self.dump = Some(FrameStateDump::new(name, None, vblanks));
        None
    }
    /// Name of the dump to start: one asked for ahead of time, by the time since the game's first VBlank, else one
    /// for a slow game, else one asked for now by changing the property.
    fn wanted(
        &mut self,
        now: Instant,
        times: &[u32],
        automatic: bool,
        property: impl FnOnce() -> Option<String>,
    ) -> Option<String> {
        let game = &mut self.game;
        let in_game = now - *game.first_vblank.get_or_insert(now);

        // The pace, a stretch of VBlanks at a time. A pause makes one stretch long and no more.
        let window_start = game.window_start.get_or_insert(now);
        game.window_vblanks += 1;
        if game.window_vblanks == SPEED_WINDOW_VBLANKS {
            game.slow_windows = if now - *window_start > SLOW_WINDOW { game.slow_windows + 1 } else { 0 };
            game.window_vblanks = 0;
            *window_start = now;
        }

        if let Some(&time) = times.get(game.scheduled)
            && in_game >= Duration::from_secs(time.into())
        {
            game.scheduled += 1;
            return Some(format!("gpu-at-{time}s"));
        }
        // What a frame of a slow game costs the GPU, pass by pass, is what whoever gets the log needs. A game at its
        // speed is left alone, as a dump holds it up for a moment.
        if automatic
            && game.automatic_dumps < AUTOMATIC_DUMPS
            && game.slow_windows >= SLOW_WINDOWS
            && in_game >= AUTOMATIC_FIRST
            && (game.automatic_dumps == 0 || self.last_automatic.is_none_or(|last| now - last >= AUTOMATIC_APART))
        {
            game.automatic_dumps += 1;
            game.slow_windows = 0;
            self.last_automatic = Some(now);
            return Some(format!("{AUTOMATIC_PREFIX}{}s", in_game.as_secs()));
        }
        match (property(), &self.last_property) {
            (None, last) => {
                if last.is_none() {
                    self.last_property = Some(String::new());
                }
                None
            }
            // Left over from before this process started.
            (Some(value), None) => {
                self.last_property = Some(value);
                None
            }
            (Some(value), Some(last)) if value == *last => None,
            (Some(value), Some(_)) => {
                self.last_property = Some(value.clone());
                Some(value)
            }
        }
    }
}

/// A dump that is being recorded. [`on_vblank`] makes them; a program that wants one of its own can start it here.
pub struct FrameStateDump {
    name: String,
    file: Option<PathBuf>,
    vblanks_left: u32,
    draws: u32,
    text: String,
}
impl FrameStateDump {
    fn new(name: String, file: Option<PathBuf>, vblanks: u32) -> Self {
        Self { name, file, vblanks_left: vblanks, draws: 0, text: VBLANK_LINE.into() }
    }
    /// Records `frames` calls of [`Self::frame`]. The last one writes the file, which is made here.
    pub fn start(file: &Path, frames: u32) -> std::io::Result<Self> {
        fs::File::create(file)?;
        let name = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        Ok(Self::new(name, Some(file.into()), frames))
    }
    /// Adds a draw of which it is not known who shades its vertices.
    pub fn draw(&mut self, pica: &PicaState, indexed: bool) {
        self.add_draw(&pica.regs.internal, "?", indexed, 0);
    }
    pub fn line(&mut self, text: &str) {
        if self.vblanks_left != 0 {
            self.text.push_str(text);
            self.text.push('\n');
        }
    }
    /// At each VBlank.
    pub fn frame(&mut self) {
        if self.vblank() {
            self.write();
        }
    }
    /// Whether the dump ends here.
    fn vblank(&mut self) -> bool {
        let running = self.vblanks_left != 0;
        self.vblanks_left = self.vblanks_left.saturating_sub(1);
        if self.vblanks_left != 0 {
            self.text.push_str(VBLANK_LINE);
        }
        running && self.vblanks_left == 0
    }
    fn add_draw(&mut self, regs: &RegsInternal, shaded: &str, indexed: bool, vs_hash: u64) {
        let text = describe_draw(regs, self.draws, shaded, indexed, vs_hash);
        self.draws += 1;
        self.line(&text);
    }
    fn write(&self) {
        if let Some(file) = &self.file {
            write_file(file, self.text.as_bytes());
        }
        // And into the log, which is the one file a user shares.
        log::info!(target: "HW.GPU", "FrameDump begin {}", self.name);
        self.text.lines().for_each(|line| log::info!(target: "HW.GPU", "FrameDump: {line}"));
        log::info!(target: "HW.GPU", "FrameDump end {}", self.name);
    }
}
fn write_file(file: &Path, data: &[u8]) {
    let result = file.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::write(file, data));
    match result {
        Ok(()) => log::info!(target: "HW.GPU", "wrote {} ({} bytes)", file.display(), data.len()),
        Err(error) => log::warn!(target: "HW.GPU", "cannot write {} ({error})", file.display()),
    }
}

/// One line. The words are those of the C++, so that its dumps can be compared with ours.
fn describe_draw(regs: &RegsInternal, number: u32, shaded: &str, indexed: bool, vs_hash: u64) -> String {
    let mut out = String::with_capacity(1024);
    // Writing to a `String` does not fail.
    let _ = write_draw(&mut out, regs, number, shaded, indexed, vs_hash);
    out
}
fn write_draw(
    out: &mut String,
    regs: &RegsInternal,
    number: u32,
    shaded: &str,
    indexed: bool,
    vs_hash: u64,
) -> std::fmt::Result {
    let bit = u32::from;
    let pipeline = &regs.pipeline;
    write!(
        out,
        "draw {number} {shaded} idx={indexed} verts={} topo={} gs={} vs={vs_hash:016X}@{:X} vsb={:04X}",
        pipeline.num_vertices(),
        pipeline.triangle_topology().0,
        pipeline.use_gs().0,
        regs.vs.main_offset(),
        regs.vs.bool_uniforms(),
    )?;

    let target = regs.framebuffer.framebuffer();
    write!(
        out,
        " | fb c={:08X} cf={} d={:08X} df={} {}x{}",
        target.color_buffer_physical_address().0,
        target.color_format().0,
        target.depth_buffer_physical_address().0,
        target.depth_format().0,
        target.width(),
        target.height(),
    )?;

    let rasterizer = &regs.rasterizer;
    let (view, scissor) = (rasterizer.viewport_rect(), rasterizer.scissor_test());
    write!(
        out,
        " | vp {},{}-{},{} sc m={} {},{}-{},{}",
        view.left,
        view.bottom,
        view.right,
        view.top,
        scissor.mode().0,
        scissor.x1(),
        scissor.y1(),
        scissor.x2(),
        scissor.y2(),
    )?;

    let merger = regs.framebuffer.output_merger();
    write!(
        out,
        " | z test={} f={} wr={} wbuf={} scale={} off={}",
        bit(merger.depth_test_enable()),
        merger.depth_test_func().0,
        bit(merger.depth_write_enable()),
        rasterizer.depthmap_enable() == DepthBuffering::W_BUFFERING,
        float_text(F24::from_raw(rasterizer.viewport_depth_range()).get()),
        float_text(F24::from_raw(rasterizer.viewport_depth_near_plane()).get()),
    )?;

    let (alpha, blending, stencil) = (merger.alpha_test(), merger.alpha_blending(), merger.stencil_test());
    write!(
        out,
        " | mask={}{}{}{} atest={}/{}/{} blend={} eq={}/{} f={},{},{},{} lop={} st={} cull={} fop={}",
        bit(merger.red_enable()),
        bit(merger.green_enable()),
        bit(merger.blue_enable()),
        bit(merger.alpha_enable()),
        bit(alpha.enable()),
        alpha.func().0,
        alpha.reference(),
        bit(merger.alphablend_enable()),
        blending.blend_equation_rgb().0,
        blending.blend_equation_a().0,
        blending.factor_source_rgb().0,
        blending.factor_dest_rgb().0,
        blending.factor_source_a().0,
        blending.factor_dest_a().0,
        merger.logic_op().0,
        bit(stencil.enable()),
        rasterizer.cull_mode().0,
        merger.fragment_operation_mode().0,
    )?;
    if stencil.enable() {
        write!(
            out,
            " sten f={} ref={:02X} in={:02X} wr={:02X} ops={}{}{}",
            stencil.func().0,
            stencil.reference_value(),
            stencil.input_mask(),
            stencil.write_mask(),
            stencil.action_stencil_fail().0,
            stencil.action_depth_fail().0,
            stencil.action_depth_pass().0,
        )?;
    }

    let lighting = &regs.lighting;
    let config = lighting.config0();
    let lights = if lighting.disable() { 0 } else { lighting.max_light_index() as usize + 1 };
    write!(
        out,
        " | light n={lights} cfg={} bump={} shadow={} c0={:08X} c1={:08X}",
        config.config().0,
        config.bump_mode().0,
        bit(config.enable_shadow()),
        config.0[0],
        lighting.config1().raw(),
    )?;
    if lights != 0 {
        write!(out, " ga={:06X}", lighting.global_ambient().0[0])?;
    }
    for (number, light) in lighting.light()[..lights].iter().enumerate() {
        write!(
            out,
            " L{number}[s0={:06X} s1={:06X} d={:06X} a={:06X} c={:X} p={:04X},{:04X},{:04X}]",
            light.specular_0().0[0],
            light.specular_1().0[0],
            light.diffuse().0[0],
            light.ambient().0[0],
            light.config().0[0] & 0xF,
            light.x(),
            light.y(),
            light.z(),
        )?;
    }

    let texturing = &regs.texturing;
    for (unit, texture) in texturing.textures().iter().enumerate().filter(|(_, texture)| texture.enabled) {
        let config = texture.config;
        write!(
            out,
            " | t{unit} {:08X} {}x{} f={} type={} wrap={},{} filt={},{}",
            config.physical_address().0,
            config.width(),
            config.height(),
            texture.format.0,
            config.texture_type().0,
            config.wrap_s().0,
            config.wrap_t().0,
            config.mag_filter().0,
            config.min_filter().0,
        )?;
    }

    write!(out, " | proctex={} fog={} tev", bit(texturing.main_config().texture3_enable()), texturing.fog_mode().0)?;
    for stage in texturing.tev_stages() {
        let (sources, modifiers) = (stage.sources_raw(), stage.modifiers_raw());
        write!(out, " {sources:X}:{modifiers:X}:{:X}:{:X}", stage.ops_raw(), stage.scales_raw())?;
    }
    Ok(())
}

/// A float as fmt writes it: the shortest text that gives the same float, with an exponent if it is very small or large.
fn float_text(value: f32) -> String {
    let mut text = format!("{value:e}");
    // Half way between two shortest texts fmt takes the even one, and so does Rust if it is told how many digits.
    let decimals = text.split_once('e').map_or(0, |(digits, _)| digits.split_once('.').map_or(0, |(_, d)| d.len()));
    let even = format!("{value:.decimals$e}");
    if even.parse() == Ok(value) {
        text = even;
    }
    match text.split_once('e').and_then(|(digits, exponent)| Some((digits, exponent.parse::<i32>().ok()?))) {
        Some((digits, exponent)) if !(-4..MOST_DIGITS).contains(&exponent) => {
            format!("{digits}e{}{:02}", if exponent < 0 { '-' } else { '+' }, exponent.abs())
        }
        Some((digits, exponent)) => {
            // Rust writes a number of decimals to the even side as well.
            let decimals = digits.split_once('.').map_or(0, |(_, d)| d.len()) as i32 - exponent;
            format!("{value:.0$}", decimals.max(0) as usize)
        }
        None if value.is_nan() => if value.is_sign_negative() { "-nan" } else { "nan" }.into(),
        None => text,
    }
}
/// From this exponent on fmt writes a float with an exponent.
const MOST_DIGITS: i32 = 7;

#[cfg(test)]
mod tests;
