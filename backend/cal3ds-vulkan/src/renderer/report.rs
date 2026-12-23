// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-renderer`: every so many VBlanks, what the GPU does and what of it is showing frames, in the log.

use crate::pipelines::SwitchCounts;
use crate::rasterizer::{FragmentShaderChanges, LightingLookups};
use crate::scheduler::{PassSum, SpanSum};
use ash::vk;
use std::fmt::Write;
use std::time::{Duration, Instant};

const VBLANKS: u32 = 300;

/// What a window says of itself.
#[derive(Clone, Copy, Default)]
pub(super) struct WindowFigures {
    pub extent: vk::Extent2D,
    /// Frames whose image was waited for on the render thread, and for how long in all.
    pub late: (u32, Duration),
}

/// Sums since the last report.
#[derive(Default)]
pub(super) struct Report {
    start: Option<Instant>,
    vblanks: u32,
    /// The time that the GPU was at work.
    pub busy: Duration,
    draws: [SpanSum; 2],
    copies: [SpanSum; 2],
    switches: SwitchCounts,
    changes: FragmentShaderChanges,
    lookups: LightingLookups,
    passes: Vec<PassSum>,
}

fn add(to: &mut SpanSum, sum: SpanSum) {
    to.time += sum.time;
    to.spans += sum.spans;
}
fn add_all<T: Copy + std::ops::AddAssign, const N: usize>(to: &mut [T; N], more: &[T; N]) {
    to.iter_mut().zip(more).for_each(|(to, more)| *to += *more);
}
fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}
fn per_vblank(count: u32) -> f64 {
    f64::from(count) / f64::from(VBLANKS)
}

impl Report {
    /// By window.
    pub fn add_times(&mut self, draws: [SpanSum; 2], copies: [SpanSum; 2]) {
        for window in 0..2 {
            add(&mut self.draws[window], draws[window]);
            add(&mut self.copies[window], copies[window]);
        }
    }
    pub fn add_counts(&mut self, switches: &SwitchCounts, changes: &FragmentShaderChanges, lookups: &LightingLookups) {
        let to = &mut self.switches;
        to.draws += switches.draws;
        to.switches += switches.switches;
        to.same_shaders += switches.same_shaders;
        to.new_fragment += switches.new_fragment;
        to.new_vertex += switches.new_vertex;
        to.both_new += switches.both_new;
        add_all(&mut to.state_differs, &switches.state_differs);
        let to = &mut self.changes;
        to.changes += changes.changes;
        add_all(&mut to.differs, &changes.differs);
        add_all(&mut to.only, &changes.only);
        let to = &mut self.lookups;
        to.lit_draws += lookups.lit_draws;
        to.lit_pixels += lookups.lit_pixels;
        to.lookups += lookups.lookups;
        to.flat += lookups.flat;
        to.needless += lookups.needless;
        to.repeated += lookups.repeated;
        add_all(&mut to.by_table, &lookups.by_table);
        add_all(&mut to.flat_by_table, &lookups.flat_by_table);
        add_all(&mut to.by_input, &lookups.by_input);
        add_all(&mut to.by_pieces, &lookups.by_pieces);
    }
    pub fn add_pass(&mut self, sum: &PassSum) {
        let key = |sum: &PassSum| (sum.target.framebuffer, sum.target.loads, sum.target.width, sum.target.height);
        let Some(same) = self.passes.iter_mut().find(|one| key(one) == key(sum)) else {
            self.passes.push(*sum);
            return;
        };
        same.time += sum.time;
        same.passes += sum.passes;
        same.draws += sum.draws;
        same.fragments += sum.fragments;
    }

    /// A VBlank is over. Whether it is time for [`Self::lines`].
    pub fn vblank(&mut self, now: Instant) -> bool {
        self.start.get_or_insert(now);
        self.vblanks += 1;
        self.vblanks >= VBLANKS
    }
    /// The report, and the sums begin anew. `windows`: the main one and the second one, if they are shown. `drawn_at`: the
    /// scale and the upscaling.
    pub fn lines(&mut self, now: Instant, windows: [Option<WindowFigures>; 2], drawn_at: &str) -> Vec<String> {
        let Self { start, busy, draws, copies, switches, changes, lookups, passes, .. } =
            std::mem::replace(self, Self { start: Some(now), ..Self::default() });
        let wall = ms(now - start.unwrap_or(now));
        let window = |index: usize| {
            windows[index].map_or("none".into(), |figures| window_text(&figures, draws[index], copies[index]))
        };
        let second = if windows[1].is_some() { format!("; second window: {}", window(1)) } else { String::new() };
        let mut lines = vec![format!(
            "Host GPU, the last {VBLANKS} VBlanks in {:.1} s: at work {:.0}% of the time, {:.2} ms a VBlank, without the \
             copies; main window: {}{second}; {drawn_at}",
            wall / 1000.0,
            100.0 * ms(busy) / wall,
            ms(busy) / f64::from(VBLANKS),
            window(0)
        )];
        lines.extend((switches.draws != 0).then(|| switches_text(&switches)));
        lines.extend((changes.changes != 0).then(|| changes_text(&changes)));
        lines.extend((lookups.lit_pixels != 0).then(|| lookups_text(&lookups)));
        lines.extend((!passes.is_empty()).then(|| passes_text(passes, &gpu_clock())));
        lines
    }
}

fn window_text(figures: &WindowFigures, drawn: SpanSum, copied: SpanSum) -> String {
    let each = |sum: SpanSum| ms(sum.time) / f64::from(sum.spans.max(1));
    let vk::Extent2D { width, height } = figures.extent;
    let mut text = format!("{} frames of {width}x{height} drawn in {:.2} ms each", drawn.spans, each(drawn));
    if copied.spans != 0 {
        let _ = write!(text, " and copied in {:.2} ms", each(copied));
    }
    let (late, waited) = figures.late;
    if late != 0 {
        let _ = write!(
            text,
            ", {late} of them with the display's image waited for on the render thread, {:.2} ms each",
            ms(waited) / f64::from(late)
        );
    }
    text
}
fn switches_text(counts: &SwitchCounts) -> String {
    let [blending, attachments, vertices, raster, depth] = counts.state_differs.map(per_vblank);
    format!(
        "Pipelines, a VBlank: {:.1} draws, {:.1} switches; of the switches {:.1} with the same shaders (state differing: \
         blending {blending:.1}, attachments {attachments:.1}, vertex layout {vertices:.1}, rasterization {raster:.1}, \
         depth and stencil {depth:.1}), {:.1} with a new fragment shader only, {:.1} a new vertex shader only, {:.1} both \
         new",
        per_vblank(counts.draws),
        per_vblank(counts.switches),
        per_vblank(counts.same_shaders),
        per_vblank(counts.new_fragment),
        per_vblank(counts.new_vertex),
        per_vblank(counts.both_new)
    )
}
fn changes_text(changes: &FragmentShaderChanges) -> String {
    const PARTS: [&str; 11] = [
        "framebuffer",
        "texture bits",
        "single level",
        "rows from top",
        "border/wrap",
        "combiner",
        "lighting",
        "lights",
        "light zeros",
        "proctex",
        "hardware lod",
    ];
    let mut text = format!("Fragment shader changes, a VBlank: {:.1}; parts that differ:", per_vblank(changes.changes));
    for ((part, &differs), &only) in PARTS.iter().zip(&changes.differs).zip(&changes.only) {
        if differs != 0 {
            let _ = write!(text, " {part} {:.1} ({:.1} alone)", per_vblank(differs), per_vblank(only));
        }
    }
    text
}
fn lookups_text(lookups: &LightingLookups) -> String {
    const TABLES: [&str; 8] = ["D0", "D1", "SP", "FR", "RB", "RG", "RR", "DA"];
    const INPUTS: [&str; 8] = ["NH", "VH", "NV", "LN", "SP", "CP", "?", "distance"];
    // Lookups a pixel of the lit draws, over all their rectangles.
    let per_pixel = |value: u64| value as f64 / lookups.lit_pixels as f64;
    let (mut tables, mut inputs) = (String::new(), String::new());
    for ((name, &count), &flat) in TABLES.iter().zip(&lookups.by_table).zip(&lookups.flat_by_table) {
        if count != 0 {
            let _ = write!(tables, " {name} {:.2} ({:.2} flat)", per_pixel(count), per_pixel(flat));
        }
    }
    for (name, &count) in INPUTS.iter().zip(&lookups.by_input) {
        if count != 0 {
            let _ = write!(inputs, " {name} {:.2}", per_pixel(count));
        }
    }
    let [curves, one, two, three] = lookups.by_pieces.map(per_pixel);
    format!(
        "Lighting lookups: {:.1} lit draws a VBlank, {:.1} Mpixels; a pixel {:.2} lookups, {:.2} of them into flat tables, \
         {:.2} needless (a flat zero), {:.2} repeats of one for an earlier light;{tables}; by input:{inputs}; into tables \
         of one straight piece {one:.2}, of two {two:.2}, of three {three:.2}, curves {curves:.2}",
        per_vblank(lookups.lit_draws),
        lookups.lit_pixels as f64 / f64::from(VBLANKS) / 1e6,
        per_pixel(lookups.lookups),
        per_pixel(lookups.flat),
        per_pixel(lookups.needless),
        per_pixel(lookups.repeated)
    )
}
fn passes_text(mut passes: Vec<PassSum>, clock: &str) -> String {
    use ash::vk::Handle;
    passes.sort_by_key(|sum| std::cmp::Reverse(sum.time));
    let count = passes.iter().map(|sum| sum.passes).sum();
    let whole: Duration = passes.iter().map(|sum| sum.time).sum();
    let mut text = format!(
        "Render passes, a VBlank: {:.1} in {:.2} ms{clock}, into {} targets:",
        per_vblank(count),
        ms(whole) / f64::from(VBLANKS),
        passes.len()
    );
    for (index, PassSum { target, time, passes, draws, fragments }) in passes.iter().take(9).enumerate() {
        let does = [(1, " loads colour"), (2, " loads depth"), (4, " stores depth")];
        let does: String = does.iter().filter(|(bit, _)| target.loads & bit != 0).map(|(_, what)| *what).collect();
        let _ = write!(
            text,
            "{} {:X} {}x{} formats {}/{}{does}: {:.2} passes of {:.0} draws, {:.2} ms",
            if index == 0 { "" } else { ";" },
            target.framebuffer.as_raw() & 0xFFFFF,
            target.width,
            target.height,
            target.color,
            target.depth,
            per_vblank(*passes),
            f64::from(*draws) / f64::from((*passes).max(1)),
            ms(*time) / f64::from(VBLANKS)
        );
        if *fragments != 0 && *passes != 0 {
            // Only while they are counted: how often a pixel of the area is shaded in a pass, the work that a pass with
            // the depth laid down first could leave out.
            let area = f64::from(target.width) * f64::from(target.height);
            let _ = write!(text, ", a pixel shaded {:.2} times a pass", *fragments as f64 / f64::from(*passes) / area);
        }
    }
    text
}

/// What the system says of the GPU's clock, where an app may read it.
fn gpu_clock() -> String {
    let read = |file: &str| {
        let text = std::fs::read_to_string(format!("/sys/class/kgsl/kgsl-3d0/{file}")).ok()?;
        text.lines().next().map(|line| line.trim_end().to_owned()).filter(|line| !line.is_empty())
    };
    let Some(now) = read("gpuclk").or_else(|| read("devfreq/cur_freq")) else { return String::new() };
    format!(" (GPU clock {now} of {} Hz)", read("max_gpuclk").as_deref().unwrap_or("?"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduler::PassTarget;
    use ash::vk::Handle;

    #[test]
    fn a_report_is_of_the_vblanks_since_the_last_one() {
        let mut report = Report::default();
        let start = Instant::now();
        assert!((1..VBLANKS).all(|_| !report.vblank(start)));
        let end = start + Duration::from_secs(5);
        assert!(report.vblank(end));

        report.busy = Duration::from_millis(1500);
        let spans = |ms, spans| SpanSum { time: Duration::from_millis(ms), spans };
        for _ in 0..2 {
            report.add_times([spans(150, 75), spans(10, 10)], [spans(0, 0), spans(30, 10)]);
            let switches =
                SwitchCounts { draws: 300, switches: 150, state_differs: [30, 0, 0, 0, 60], ..Default::default() };
            let mut changes = FragmentShaderChanges { changes: 150, ..Default::default() };
            (changes.differs[5], changes.only[5]) = (75, 15);
            let mut lookups = LightingLookups { lit_draws: 150, lit_pixels: 300_000_000, ..Default::default() };
            (lookups.by_table[2], lookups.by_input[7], lookups.by_pieces[0]) = (150_000_000, 75_000_000, 300_000_000);
            report.add_counts(&switches, &changes, &lookups);
            for (framebuffer, ms) in [(0x123_4567, 30), (0xABCDE, 300)] {
                let framebuffer = vk::Framebuffer::from_raw(framebuffer);
                let target = PassTarget {
                    framebuffer,
                    width: 240,
                    height: 400,
                    color: 1,
                    depth: 3,
                    loads: 5,
                    ..Default::default()
                };
                let time = Duration::from_millis(ms);
                report.add_pass(&PassSum { target, time, passes: 150, draws: 1500, fragments: 150 * 240 * 400 });
            }
        }
        let extent = vk::Extent2D { width: 1920, height: 1080 };
        let windows = [
            Some(WindowFigures { extent, late: (4, Duration::from_millis(2)) }),
            Some(WindowFigures { extent, ..Default::default() }),
        ];
        let lines = report.lines(end, windows, "scale 2x, upscaling 1 at 100%");
        let expected = [
            "Host GPU, the last 300 VBlanks in 5.0 s: at work 30% of the time, 5.00 ms a VBlank, without the copies; main \
             window: 150 frames of 1920x1080 drawn in 2.00 ms each, 4 of them with the display's image waited for on the \
             render thread, 0.50 ms each; second window: 20 frames of 1920x1080 drawn in 1.00 ms each and copied in 3.00 \
             ms; scale 2x, upscaling 1 at 100%",
            "Pipelines, a VBlank: 2.0 draws, 1.0 switches; of the switches 0.0 with the same shaders (state differing: \
             blending 0.2, attachments 0.0, vertex layout 0.0, rasterization 0.0, depth and stencil 0.4), 0.0 with a new \
             fragment shader only, 0.0 a new vertex shader only, 0.0 both new",
            "Fragment shader changes, a VBlank: 1.0; parts that differ: combiner 0.5 (0.1 alone)",
            "Lighting lookups: 1.0 lit draws a VBlank, 2.0 Mpixels; a pixel 0.00 lookups, 0.00 of them into flat tables, \
             0.00 needless (a flat zero), 0.00 repeats of one for an earlier light; SP 0.50 (0.00 flat); by input: distance \
             0.25; into tables of one straight piece 0.00, of two 0.00, of three 0.00, curves 1.00",
            "Render passes, a VBlank: 2.0 in 2.20 ms, into 2 targets: ABCDE 240x400 formats 1/3 loads colour stores depth: \
             1.00 passes of 10 draws, 2.00 ms, a pixel shaded 1.00 times a pass; 34567 240x400 formats 1/3 loads colour \
             stores depth: 1.00 passes of 10 draws, 0.20 ms, a pixel shaded 1.00 times a pass",
        ];
        assert_eq!(lines.len(), expected.len());
        for (line, expected) in lines.iter().zip(expected) {
            assert_eq!(line, expected);
        }

        // All of it begins anew.
        assert!(!report.vblank(end));
        let lines = report.lines(end + Duration::from_secs(1), [None; 2], "scale 1x");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("at work 0% of the time") && lines[0].contains("main window: none; scale 1x"));
    }
}
