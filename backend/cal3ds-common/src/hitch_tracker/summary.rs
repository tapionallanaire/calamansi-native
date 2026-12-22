// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-hitch-tracker`: the text of the overlay, which the log gets every five seconds.

use super::counters::{CALLED_LISTS, CLEARS, COMMAND_LISTS, Counts, DRAW_SITES, FULL_AREA, GPU_CALLS, LIT, MOVES};
use super::counters::{PIXELS, Reader};
use super::tracker::{Cause, GUEST_CORES, SECOND, State, Times, Tracker, USUAL_WINDOW, breakdown, median, to_ms};
use super::{GpuCall, PixelMove};
use std::cmp::Reverse;
use std::fmt::Write;

/// Windows of the hitch counts and of the tally of causes.
const RECENT: i64 = 10 * SECOND;
const CAUSE_WINDOW: i64 = 60 * SECOND;

/// Why a draw that covers all of its area is not a clear, for `note_full_area_draw`.
const WHY: [&str; 16] = [
    "taken",
    "fog or another mode",
    "alpha test",
    "stencil test",
    "depth test",
    "depth write",
    "write mask",
    "scissor excludes",
    "blending",
    "logic operation",
    "combiner op",
    "vertex colour",
    "texture",
    "other source",
    "",
    "",
];

macro_rules! put {
    ($text:expr, $($what:tt)*) => {
        // Writing to a string does not fail.
        let _ = write!($text, $($what)*);
    };
}

fn comma(first: bool) -> &'static str {
    if first { "" } else { ", " }
}

impl Tracker {
    pub fn overlay_text(&self, now: i64) -> String {
        self.summarize(&mut self.state.lock(), Reader::Overlay, now)
    }
    /// The next summary for `reader` is about what is counted from now on.
    pub fn forget_counts(&self, reader: Reader) {
        self.take_counts(&mut self.state.lock(), reader);
    }
    /// What was counted since the last summary for `reader`, and over how many VBlanks: all of them, not only those the
    /// window holds.
    fn take_counts(&self, state: &mut State, reader: Reader) -> (Counts, f64) {
        let seen = &mut state.seen[reader as usize];
        let vblanks = state.vblank_count - std::mem::replace(&mut seen.vblanks, state.vblank_count);
        (self.counters.since(reader, &mut seen.counts), vblanks.max(1) as f64)
    }

    pub fn summarize(&self, state: &mut State, reader: Reader, now: i64) -> String {
        if state.vblanks.0.is_empty() {
            return "hitches: waiting for frames".to_owned();
        }
        let (counts, vblanks) = self.take_counts(state, reader);
        let mut text = String::new();
        put_hitches(&mut text, state, now);
        put_screen(&mut text, state, now);
        let wall_mean = put_emulation(&mut text, state, now);
        put_calls_and_lists(&mut text, &counts, vblanks);
        put_pixels(&mut text, &counts, vblanks);
        self.put_textures(&mut text, reader, &counts, vblanks);
        put_draws(&mut text, &counts, vblanks);
        if let Some(load) = state.host_gpu.load {
            let gpu = &state.host_gpu;
            let load = f64::from(load);
            put!(
                text,
                "\nhost gpu: at work {:.0}% of the time ({:.1} ms a vblank), waited for {:.0}%, scale {}x",
                100.0 * load,
                load * wall_mean,
                100.0 * f64::from(gpu.waited),
                gpu.scale
            );
            if gpu.scale != gpu.asked_scale {
                put!(text, " of the {}x asked for", gpu.asked_scale);
            }
        }
        self.audio.summarize(&mut text, now);
        text
    }

    /// What the draws sample, by format: the console's formats other than RGBA8 and the 16-bit ones are held by the host
    /// as RGBA8, and the host's texture caches see that.
    fn put_textures(&self, text: &mut String, reader: Reader, counts: &Counts, vblanks: f64) {
        let mib = |bytes: u64| bytes as f64 / f64::from(1 << 20);
        for (index, used) in self.counters.textures(reader, counts).enumerate() {
            if index == 0 {
                text.push_str(
                    "\ntextures sampled, by format: draws a vblank (textures since the last summary, their size as held, \
                     as on the console): ",
                );
            }
            put!(
                text,
                "{}{} {:.1} ({} textures, {:.2} MiB, {:.2} on the console)",
                comma(index == 0),
                used.name,
                used.binds as f64 / vblanks,
                used.textures,
                mib(used.host_bytes),
                mib(used.guest_bytes)
            );
        }
    }
}

/// Counts, the worst and the last hitch, and the causes.
fn put_hitches(text: &mut String, state: &State, now: i64) {
    let (mut on_screen, mut emulation, mut worst) = (0, 0, 0);
    let mut causes = [0u32; Cause::COUNT];
    for hitch in state.hitches.0.iter().take_while(|hitch| now - hitch.when <= CAUSE_WINDOW) {
        // A hitch on screen that the emulation caused is counted once, as that emulation hitch.
        if !hitch.on_screen || hitch.cause.is_presentation() {
            causes[hitch.cause.index()] += 1;
        }
        if now - hitch.when <= RECENT {
            *(if hitch.on_screen { &mut on_screen } else { &mut emulation }) += 1;
            worst = worst.max(hitch.excess);
        }
    }
    text.push_str("hitches 10s: ");
    if state.screen.timed {
        put!(text, "{on_screen} on screen, ");
    }
    put!(text, "{emulation} in emulation");
    if worst > 0 {
        put!(text, ", worst +{:.0} ms", to_ms(worst));
    }

    if let Some(hitch) = state.hitches.0.front() {
        let (place, periods) = if hitch.on_screen { ("on screen", "refreshes") } else { ("emulation", "vblanks") };
        put!(
            text,
            "\nlast {:.1}s ago: {place} {:.1} ms (+{:.1}) over {} {periods}, {}",
            (now - hitch.when) as f64 / SECOND as f64,
            to_ms(hitch.duration),
            to_ms(hitch.excess),
            hitch.periods,
            hitch.cause.name()
        );
        if hitch.cause_time > 0 && matches!(hitch.cause, Cause::Category(_)) {
            put!(text, " +{:.1} ms", to_ms(hitch.cause_time));
        }
    } else {
        text.push_str("\nlast: none");
    }

    // Most frequent first.
    text.push_str("\ncauses 60s: ");
    let mut order: Vec<_> = causes.into_iter().zip(Cause::NAMES).filter(|&(count, _)| count != 0).collect();
    order.sort_by_key(|&(count, _)| Reverse(count));
    if order.is_empty() {
        text.push_str("none");
    }
    for (index, (count, name)) in order.into_iter().enumerate() {
        put!(text, "{}{name} {count}", comma(index == 0));
    }
}

fn put_screen(text: &mut String, state: &State, now: i64) {
    let screen = &state.screen;
    if !screen.timed {
        text.push_str("\nscreen: no timing from the display");
        return;
    }
    // The last stands for 5 refreshes or more.
    let mut held = [0u32; 6];
    let mut last_second = 0;
    for frame in screen.frames.0.iter().take_while(|frame| now - frame.when <= RECENT) {
        held[frame.refreshes.min(5) as usize] += 1;
        last_second += u32::from(now - frame.when <= SECOND);
    }
    let frames: u32 = held.iter().sum();
    let hertz = if screen.refresh_period > 0 { 1e9 / screen.refresh_period as f64 } else { 0.0 };
    put!(text, "\nscreen {hertz:.1} Hz {}: {last_second} fps", screen.present_mode);
    let mut order: Vec<_> = held.into_iter().enumerate().filter(|&(_, count)| count != 0).collect();
    order.sort_by_key(|&(_, count)| Reverse(count));
    for (index, &(refreshes, count)) in order.iter().take(4).enumerate() {
        let before = if index == 0 { ", held" } else { "," };
        let more = if refreshes == 5 { "+" } else { "" };
        put!(text, "{before} {refreshes}{more}x {:.0}%", 100.0 * f64::from(count) / f64::from(frames));
    }
    let drops = || screen.drops.0.iter().take_while(|drop| now - drop.when <= RECENT);
    let new = drops().filter(|drop| drop.first_of_frame).count();
    put!(text, ", {} dropped ({new} new)", drops().count());
    if let Some((latency, _)) = median(screen.latencies.0.iter().copied()) {
        put!(text, ", latency {:.0} ms", to_ms(latency));
    }

    let pacing = &state.pacing;
    if !pacing.active {
        text.push_str("\npacing: off");
        return;
    }
    let how = match pacing {
        pacing if pacing.overloaded => "cannot keep up, images shown as they come",
        pacing if pacing.locked => "in step with the display",
        _ => "by vblank number",
    };
    put!(
        text,
        "\npacing: {how}, speed {:+.2}%, lead {:.0} ms (aim {:.0}, {:.0} of it to be queued), ready {:.0} ms early at the \
         least, {} late, {} missed",
        (pacing.speed - 1.0) * 100.0,
        pacing.lead_ms,
        pacing.target_ms,
        pacing.work_ms,
        pacing.ready_ms,
        pacing.slips,
        pacing.misses
    );
}

/// The emulation thread and the emulated cores. Returns the mean length of a VBlank period in milliseconds.
fn put_emulation(text: &mut String, state: &State, now: i64) -> f64 {
    let count = state.vblanks.0.len().min(USUAL_WINDOW);
    let vblanks = || state.vblanks.0.iter().take(count);
    let mean = |sum: f64| sum / count as f64;
    let mut sums = Times::default();
    for vblank in vblanks() {
        for (sum, time) in sums.iter_mut().zip(vblank.times) {
            *sum += time;
        }
    }
    let wall_mean = mean(to_ms(vblanks().map(|vblank| vblank.wall).sum()));
    let longest = vblanks().map(|vblank| vblank.wall).max().unwrap_or(0);
    // How unevenly images are handed over: the deviation of the periods from their mean.
    let jitter = mean(vblanks().map(|vblank| (to_ms(vblank.wall) - wall_mean).powi(2)).sum()).sqrt();
    let game_frames = state.frames.0.iter().take_while(|frame| now - frame.finished <= SECOND).count();
    put!(
        text,
        "\nemu {game_frames} fps, vblank {wall_mean:.1} +-{jitter:.1} ms (max {:.1}): {}",
        to_ms(longest),
        breakdown(&sums, count as f64)
    );

    // The emulated system: how much of its own time each of its cores was busy for.
    let loads = |core: usize| vblanks().map(move |vblank| vblank.guest_load[core]);
    text.push_str("\nemulated cores busy:");
    for core in 0..GUEST_CORES {
        put!(text, " {}%", loads(core).map(usize::from).sum::<usize>() / count);
    }
    text.push_str(", at most");
    for core in 0..GUEST_CORES {
        put!(text, " {}%", loads(core).max().unwrap_or(0));
    }
    text.push_str(", all of a vblank in");
    for core in 0..GUEST_CORES {
        put!(text, " {}", loads(core).filter(|&load| load >= 99).count());
    }
    // What of the game's work runs between a command list and its thread's next wait.
    put!(
        text,
        " of {count}\nafter a command list: its thread runs on for {}% of the game's work before it waits ({}% with the \
         other threads meanwhile)",
        vblanks().map(|vblank| usize::from(vblank.after_list_own)).sum::<usize>() / count,
        vblanks().map(|vblank| usize::from(vblank.after_list_all)).sum::<usize>() / count
    );
    wall_mean
}

/// Where the game and the GPU meet, and how alike the lists and draws of two frames are.
fn put_calls_and_lists(text: &mut String, counts: &Counts, vblanks: f64) {
    let calls = |call: GpuCall| counts[GPU_CALLS + call as usize] as f64 / vblanks;
    put!(
        text,
        "\ngame to gpu, a vblank: handed over {:.1} command lists, {:.1} fills, {:.1} transfers and copies, {:.1} other; \
         has to wait for {:.1} register reads, {:.1} reads and {:.1} writes of memory the gpu keeps",
        calls(GpuCall::CommandList),
        calls(GpuCall::Fill),
        calls(GpuCall::Transfer),
        calls(GpuCall::OtherCommand),
        calls(GpuCall::RegisterRead),
        calls(GpuCall::MemoryRead),
        calls(GpuCall::MemoryWrite)
    );
    put!(
        text,
        "\nof those: {:.1} reads of what the gpu has newer, {:.1} writes into a cached surface",
        calls(GpuCall::MemoryReadNewer),
        calls(GpuCall::MemoryWriteSurface)
    );

    // KiB a VBlank, percent of the same words, lists that are the same and all lists.
    let lists = |first: usize| {
        let [words, same, lists, identical] = std::array::from_fn(|which| counts[first + which]);
        let kib = words as f64 * 4.0 / 1024.0 / vblanks;
        (words != 0 && lists != 0).then(|| (kib, 100.0 * same as f64 / words as f64, identical, lists))
    };
    if let Some((kib, same, identical, lists)) = lists(CALLED_LISTS) {
        put!(
            text,
            "\nlists called from them: {kib:.1} KiB a vblank; {same:.0}% of their words as last time at that address, \
             {identical} of {lists} the same throughout"
        );
    }
    let sites: [f64; 10] = std::array::from_fn(|which| counts[DRAW_SITES + which] as f64);
    let [draws, same, fresh, differ @ ..] = sites;
    if draws > 0.0 {
        let others = draws - same - fresh;
        let differ = differ.map(|draws| if others > 0.0 { 100.0 * draws / others } else { 0.0 });
        let [rasterizer, texturing, framebuffer, lighting, geometry, geometry_shader, vertex_shader] = differ;
        put!(
            text,
            "\ndraw sites: {:.0} draws a vblank; {:.0}% find every register as the last time at their place, {:.0}% come \
             from a new place; the others differ in rasterizer {rasterizer:.0}%, texturing {texturing:.0}%, framebuffer \
             {framebuffer:.0}%, lighting {lighting:.0}%, geometry {geometry:.0}%, geometry shader {geometry_shader:.0}%, \
             vertex shader {vertex_shader:.0}%",
            draws / vblanks,
            100.0 * same / draws,
            100.0 * fresh / draws
        );
    }
    if let Some((kib, same, identical, lists)) = lists(COMMAND_LISTS) {
        put!(
            text,
            "\ncommand lists: {kib:.1} KiB a vblank; {same:.0}% of their words are as in the list last sent from the same \
             address, {identical} of {lists} lists the same throughout"
        );
    }
}

fn put_pixels(text: &mut String, counts: &Counts, vblanks: f64) {
    let millions = |kind: usize| counts[PIXELS + kind] as f64 / 1e6 / vblanks;
    let all: f64 = (0..PixelMove::Spared as usize).map(millions).sum();
    if all > 0.0 {
        let of = |kind: PixelMove| {
            format!("{:.2} in {:.1}", millions(kind as usize), counts[MOVES + kind as usize] as f64 / vblanks)
        };
        put!(
            text,
            "\npixels moved, millions a vblank: {all:.2} (blits {}, plain copies {}, other layout {}, second image {}, \
             clears {}); blits given up unused {}",
            of(PixelMove::Blit),
            of(PixelMove::Copy),
            of(PixelMove::Relayout),
            of(PixelMove::SecondImage),
            of(PixelMove::Clear),
            of(PixelMove::Spared)
        );
    }
}

/// Lights, and draws that fill their area.
fn put_draws(text: &mut String, counts: &Counts, vblanks: f64) {
    let [draws, lights, colourless, with_colourless] = std::array::from_fn(|which| counts[LIT + which] as f64);
    if draws != 0.0 {
        put!(
            text,
            "\nlit draws: {:.1} a vblank with {:.1} lights each; {:.1} of the lights a draw have no colour (in {:.0}% of \
             the lit draws)",
            draws / vblanks,
            lights / draws,
            colourless / draws,
            100.0 * with_colourless / draws
        );
    }
    let [clears, pixels] = std::array::from_fn(|which| counts[CLEARS + which] as f64);
    if clears != 0.0 {
        put!(
            text,
            "\ndraws done as clears: {:.1} a vblank, {:.2} million pixels",
            clears / vblanks,
            pixels / 1e6 / vblanks
        );
    }
    let reasons = WHY.into_iter().zip(&counts[FULL_AREA..]).filter(|&(_, &draws)| draws != 0);
    for (index, (why, &draws)) in reasons.enumerate() {
        if index == 0 {
            text.push_str("\ndraws covering all of their area, a vblank, by why they are not a clear: ");
        }
        put!(text, "{}{why} {:.1}", comma(index == 0), draws as f64 / vblanks);
    }
}
