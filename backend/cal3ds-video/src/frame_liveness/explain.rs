// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-liveness`: what the log says about work that nobody sees, to trace a wrong guess by.
//!
//! Most of it is for profiling builds only.

use super::State;
use crate::liveness::{Edge, Link, MemoryRange, MemoryRanges, Solver, Step, StepKind, cut_out_range};
use cal3ds_common::logging::PROFILING;
use cal3ds_pica::facts::DrawFacts;
use cal3ds_pica::regs::TextureConfig;
use std::fmt::Write;

fn kind_name(kind: StepKind) -> &'static str {
    match kind {
        StepKind::Draw => "draw",
        StepKind::Copy => "copy",
        StepKind::Transfer => "transfer",
        StepKind::Fill => "fill",
        StepKind::GuestRead => "read by the game",
    }
}
fn place(range: &MemoryRange) -> String {
    format!("{:08X}-{:08X}", range.start.0, range.end.0)
}

/// A step left out since the last wrong guess, so that a wrong guess can say which of them wrote what was then read.
struct LeftOutStep {
    key: u64,
    write: MemoryRange,
    kind: StepKind,
    rows: (u32, u32),
    frame: u32,
    /// Its place in the frame.
    index: usize,
    /// If not empty, it was not left out but carried out over this stale memory, which made what it wrote stale as well.
    from: MemoryRange,
}

#[derive(Default)]
pub(super) struct Diagnostics {
    /// The switch for [`State::explain`] was seen to be on, and answered.
    pub explained: bool,
    past_edge_told: bool,
    /// Draws, and those answered from the memo, since the last status line.
    pub draws_asked: u32,
    pub draws_repeated: u32,
    /// Draws that the memo could answer. One in 64 went the long way to compare.
    memo_hits: u32,
    /// How often that came out differently: never, unless something is missing from the signature.
    pub memo_differences: u32,
    /// Why the other draws were not answered from it: they sample what the GPU wrote, the draw before did, something
    /// else was noted in between, or the signature is another.
    memo_sampling: u32,
    memo_after_sampling: u32,
    memo_after_other: u32,
    memo_other_signature: u32,

    left_out_steps: Vec<LeftOutStep>,
    /// Whether each step of the frame under way and of the one before was left out.
    current_left: Vec<bool>,
    previous_left: Vec<bool>,
    /// Counts of vertices of the draws that renewed a depth buffer two targets share, and lines written on that.
    renewers: [u32; 8],
    renewers_next: usize,
    renews_told: u32,
    /// The last frame unlike the one before it.
    difference: Difference,
    frames_since_status: u32,
    /// Frames in a row with a transfer left out and every draw carried out, below zero while the outline was written
    /// lately; how often it was written.
    outline_streak: i32,
    outlines_logged: u32,
}

/// Where a frame first differs from the one before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Difference {
    pub steps: [usize; 2],
    pub index: usize,
    pub kind: Option<StepKind>,
    pub what: &'static str,
}
impl Default for Difference {
    fn default() -> Self {
        Self { steps: [0; 2], index: 0, kind: None, what: "none yet" }
    }
}
impl Difference {
    pub fn between(previous: &[Step], current: &[Step]) -> Option<Self> {
        let steps = [previous.len(), current.len()];
        let Some(index) = previous.iter().zip(current).position(|(a, b)| a != b) else {
            let what = "the number of steps";
            return (steps[0] != steps[1]).then_some(Self { steps, index: 0, kind: None, what });
        };
        let (a, b) = (&previous[index], &current[index]);
        let same_reads = a.reads.iter().map(|(read, _)| read).eq(b.reads.iter().map(|(read, _)| read));
        let what = if a.kind != b.kind {
            "the kind of work"
        } else if a.key != b.key {
            if a.writes != b.writes {
                "the key and what is written"
            } else if !same_reads {
                "the key and what is read"
            } else {
                "the key alone"
            }
        } else if a.shown != b.shown {
            "whether it is shown"
        } else if !same_reads {
            "what it reads"
        } else if a.reads != b.reads {
            "how its reads go with its rows"
        } else if a.writes != b.writes {
            "what it writes"
        } else if a.rows != b.rows {
            "its rows"
        } else {
            "its flags"
        };
        Some(Self { steps, index, kind: Some(b.kind), what })
    }
}

impl Diagnostics {
    pub fn forget_frames(&mut self) {
        self.current_left.clear();
        self.previous_left.clear();
    }
    pub fn end_frame(&mut self) {
        std::mem::swap(&mut self.previous_left, &mut self.current_left);
        self.current_left.clear();
    }
    pub fn note_step(&mut self, left_out: bool) {
        if PROFILING {
            self.current_left.push(left_out);
        }
    }
    /// One of each kind. `from`: see [`LeftOutStep::from`].
    pub fn note_left_out(&mut self, step: &Step, from: MemoryRange, frame: u32, index: usize) {
        let known = |left: &LeftOutStep| left.key == step.key;
        if PROFILING && self.left_out_steps.len() < 64 && !self.left_out_steps.iter().any(known) {
            let (key, write, kind, rows) = (step.key, step.writes[0], step.kind, step.rows);
            self.left_out_steps.push(LeftOutStep { key, write, kind, rows, frame, index, from });
        }
    }

    /// A draw can be answered from the memo. Whether to compare this one.
    pub fn compares_next_memo(&mut self) -> bool {
        self.memo_hits = self.memo_hits.wrapping_add(1);
        self.memo_hits.is_multiple_of(64)
    }
    pub fn note_unlike_memo(&mut self, plain: bool, valid: bool, same_events: bool) {
        *match (plain, valid, same_events) {
            (false, ..) => &mut self.memo_sampling,
            (_, false, _) => &mut self.memo_after_sampling,
            (.., false) => &mut self.memo_after_other,
            _ => &mut self.memo_other_signature,
        } += 1;
    }
    #[cold]
    pub fn note_memo_difference(&mut self, (key, carried_out): (u64, bool), (memo_key, memo_carried_out): (u64, bool)) {
        self.memo_differences += 1;
        if self.memo_differences == 1 {
            log::error!(
                target: "HW.GPU",
                "Unseen work: a draw taken for the one before it is another one (key {key:016X} against \
                 {memo_key:016X}, carried out {carried_out} against {memo_carried_out})"
            );
        }
    }

    pub fn note_past_edge(&mut self, step: &Step, link: &Link, config: &TextureConfig) {
        let Link::Mapped { scale, offset, rows, edge, .. } = *link else {
            return;
        };
        if self.past_edge_told || !link.past_edge(step.rows.0, step.rows.1) {
            return;
        }
        self.past_edge_told = true;
        let [first, last] = [step.rows.0, step.rows.1].map(|row| scale * row as f32 + offset);
        let edge = match edge {
            Edge::Stops => "stop",
            Edge::Repeats => "repeat",
            Edge::Mirrors => "mirror",
        };
        log::info!(
            target: "HW.GPU",
            "Unseen work: a draw into {:08X} takes rows {first:.2} to {last:.2} of the {rows} rows of the texture at \
             {:08X}, past its edge (where its rows {edge}); its rows are followed all the same",
            step.writes[0].start.0, config.physical_address().0
        );
    }

    /// Says why a draw that gives every pixel it covers a new depth is not taken to renew a depth buffer two targets
    /// share. Only of one that was taken to renew it before, by its count of vertices.
    pub fn note_shared_depth(&mut self, facts: &mut dyn DrawFacts, overwrites_depth: bool) {
        if !PROFILING {
            return;
        }
        let vertices = facts.regs().pipeline.num_vertices();
        let renewed_before = self.renewers.contains(&vertices);
        if overwrites_depth && !renewed_before {
            self.renewers[self.renewers_next % 8] = vertices;
            self.renewers_next += 1;
        }
        if overwrites_depth || !renewed_before || self.renews_told >= 16 || !facts.may_overwrite_depth_values() {
            return;
        }
        self.renews_told += 1;
        let depth = facts.regs().framebuffer.framebuffer().depth_buffer_physical_address();
        // Not whether it covers its viewport: finding that out may read memory, which comes back to the lock.
        log::info!(
            target: "HW.GPU",
            "Unseen work: a draw of {vertices} vertices that writes depth with the test at always is not taken to renew \
             the depth buffer at {:08X}: writes all of depth and stencil {}, viewport spans the target {} (if so, it \
             does not cover its viewport)",
            depth.0, facts.may_overwrite_depth(), facts.viewport_spans_target()
        );
    }

    /// For a look that was not the look before again.
    pub fn note_difference(&mut self, previous: &[Step], current: &[Step]) {
        if let Some(difference) = Difference::between(previous, current) {
            self.difference = difference;
        }
    }
}

impl State {
    /// `"3 of 5 draws, ..."` of the frame under way.
    pub fn left_out_text(&self) -> String {
        let count = |kind: StepKind| format!("{} of {}", self.left_out[kind as usize], self.seen[kind as usize]);
        format!(
            "{} draws, {} texture copies, {} display transfers and {} memory fills",
            count(StepKind::Draw),
            count(StepKind::Copy),
            count(StepKind::Transfer),
            count(StepKind::Fill)
        )
    }

    /// Which work that was left out wrote what is needed now, and what the frame was made of up to here.
    pub fn log_what_was_needed(&mut self, range: &MemoryRange) {
        if PROFILING {
            for line in self.what_was_needed(range) {
                log::info!(target: "HW.GPU", "Unseen work: {line}");
            }
            self.log.left_out_steps.clear();
        }
    }
    fn what_was_needed(&self, range: &MemoryRange) -> Vec<String> {
        const MOST_LINES: usize = 10;
        let mut lines = Vec::new();
        // What was read, then what the steps that made that stale had read themselves
        let mut asked = vec![*range];
        let mut told = vec![false; self.log.left_out_steps.len()];
        let mut at = 0;
        while at < asked.len() && lines.len() < MOST_LINES {
            for (left, told) in self.log.left_out_steps.iter().zip(&mut told) {
                if *told || !left.write.overlaps(&asked[at]) || lines.len() >= MOST_LINES {
                    continue;
                }
                *told = true;
                let over = if left.from.is_empty() {
                    String::new()
                } else {
                    format!(", carried out over stale memory at {}", place(&left.from))
                };
                lines.push(format!(
                    "{} at {}: a {} into {} rows {}-{}, step {} of its frame{over}, first {} frames ago (kind {:016X})",
                    if left.from.is_empty() { "left out" } else { "stale" },
                    place(&asked[at]),
                    kind_name(left.kind),
                    place(&left.write),
                    left.rows.0,
                    left.rows.1,
                    left.index,
                    self.frame.wrapping_sub(left.frame),
                    left.key
                ));
                if !left.from.is_empty() && asked.len() < 8 {
                    asked.push(left.from);
                }
            }
            at += 1;
        }
        lines.extend(step_list("the frame so far", &self.current, &self.log.current_left));
        lines.extend(step_list("the frame before", &self.previous, &self.log.previous_left));
        lines
    }

    /// Once in 300 frames.
    pub fn log_status(&mut self) {
        self.log.frames_since_status += 1;
        if self.log.frames_since_status >= 300 {
            for line in self.status() {
                log::info!(target: "HW.GPU", "Unseen work{line}");
            }
            self.log = Diagnostics {
                frames_since_status: 0,
                draws_asked: 0,
                draws_repeated: 0,
                memo_sampling: 0,
                memo_after_sampling: 0,
                memo_after_other: 0,
                memo_other_signature: 0,
                ..std::mem::take(&mut self.log)
            };
            self.solver.reset_stats();
        }
        let [draws, transfers] = [StepKind::Draw, StepKind::Transfer].map(|kind| kind as usize);
        let draws_kept = self.trust.distrust() == 0
            && self.left_out[transfers] != 0
            && self.left_out[draws] == 0
            && self.seen[draws] >= 20;
        let streak = self.log.outline_streak;
        self.log.outline_streak = if draws_kept { streak + 1 } else { streak.min(0) };
        if self.log.outline_streak >= 120 && self.log.outlines_logged < 2 {
            self.log.outlines_logged += 1;
            self.log.outline_streak = -3600;
            for line in self.outline() {
                log::info!(target: "HW.GPU", "Unseen work, {line}");
            }
        }
    }
    fn status(&self) -> [String; 2] {
        let log = &self.log;
        let kept = |kind: StepKind| self.kept_for_later[kind as usize];
        let looks = self.solver.looks_repeated() + self.solver.looks_made();
        let difference = &log.difference;
        [
            format!(
                ": left out {}; not left out though nothing reads it: {} draws, {} copies, {} fills; {} reads by the \
                 game, {} kinds of work known, {} stale places, {} frames of distrust left, {} wrong guesses; in the \
                 last 300 frames {} of {} draws were the draw before again ({} compared, {} of them another one after \
                 all), {} of {looks} looks at the last frames were the look before again",
                self.left_out_text(),
                kept(StepKind::Draw),
                kept(StepKind::Copy),
                kept(StepKind::Fill),
                self.seen[StepKind::GuestRead as usize],
                self.trust.known_count(),
                self.unseen.stale.len(),
                self.trust.distrust(),
                self.trust.wrong_guesses(),
                log.draws_repeated,
                log.draws_asked,
                log.memo_hits / 64,
                log.memo_differences,
                self.solver.looks_repeated(),
            ),
            format!(
                ", draws not taken for the one before: {} sample what the GPU wrote, {} follow one that does, {} follow \
                 other work, {} are other draws. The last frame unlike the one before it: {} steps after {}, unlike \
                 from step {} ({}) in {}",
                log.memo_sampling,
                log.memo_after_sampling,
                log.memo_after_other,
                log.memo_other_signature,
                difference.steps[1],
                difference.steps[0],
                difference.index,
                difference.kind.map_or("no step", kind_name),
                difference.what
            ),
        ]
    }

    pub fn log_run_ahead(&mut self) {
        let stats = self.run_ahead_skip.stats();
        if stats.skipped_draws + stats.skipped_fills + stats.skipped_transfers + stats.mispredictions == 0 {
            return;
        }
        log::info!(
            target: "HW.GPU",
            "[RUNAHEAD-GPU] replay skipped: {} draws, {} fills, {} transfers | mispred={} full_rate={} distrust={} \
             known={}",
            stats.skipped_draws, stats.skipped_fills, stats.skipped_transfers, stats.mispredictions,
            self.run_ahead_skip.is_full_rate(), self.run_ahead_skip.distrust(), self.run_ahead_skip.known_count()
        );
        self.run_ahead_skip.reset_stats();
    }

    /// The last look once more, with who reads what kept beside what is read: each kind of work of `current` once, last
    /// to first, whether it is needed, for which rows, and the step that reads what it makes.
    pub fn explain(&self, previous: &[Step], current: &[Step]) -> Vec<String> {
        #[derive(Clone)]
        struct Wanted {
            range: MemoryRange,
            reader: usize,
        }
        let step_at = |index: usize| previous.get(index).unwrap_or_else(|| &current[index - previous.len()]);
        let describe = |index: usize| {
            let step = step_at(index);
            let mut text = format!("#{index} {}", kind_name(step.kind));
            for (write, joint) in step.writes.iter().zip([" into ", " and "]).filter(|(write, _)| !write.is_empty()) {
                text += joint;
                text += &place(write);
            }
            if step.follows_rows() {
                let _ = write!(text, " rows {}-{}", step.rows.0, step.rows.1);
            }
            text
        };
        let mut live = MemoryRanges::default();
        let mut who: Vec<Wanted> = Vec::new();
        let mut lines = Vec::new();
        for _ in 0..Solver::MAX_ROUNDS {
            let at_end = live.clone();
            lines.clear();
            let mut told = Vec::new();
            for index in (0..previous.len() + current.len()).rev() {
                let step = step_at(index);
                // Who reads what it writes: the step nearest after it that does
                let reads_from = |wanted: &&Wanted| {
                    step.writes.iter().any(|write| {
                        !write.is_empty() && wanted.range.overlaps(write) && wanted.range.same_image(write)
                    })
                };
                let reader = who.iter().filter(reads_from).min_by_key(|wanted| wanted.reader);

                let mut reads = MemoryRanges::default();
                let mut rows = None;
                let found = if step.follows_rows() {
                    rows = if step.kind == StepKind::Transfer {
                        step.transfer_rows(&live, &self.shown_places, false)
                    } else {
                        step.needed_rows(&live)
                    };
                    if let Some((first, last)) = rows {
                        step.add_reads_for(first, last, &mut reads);
                    }
                    rows.is_some()
                } else {
                    let colour_is_read = if step.lines.line != 0 {
                        live.intersects_lines(&step.writes[0], &step.lines)
                    } else {
                        live.intersects(&step.writes[0])
                    };
                    for (read, _) in &step.reads {
                        reads.add(*read);
                    }
                    step.shown || colour_is_read || step.writes[1..].iter().any(|write| live.intersects(write))
                };
                if index >= previous.len() && !told.contains(&step.key) {
                    told.push(step.key);
                    let mut line = describe(index);
                    line += if found { ": needed" } else { ": not needed" };
                    if let Some((first, last)) = rows {
                        let _ = write!(line, " for rows {first}-{last}");
                    }
                    if let Some(Wanted { range, reader }) = reader.filter(|_| found) {
                        let (place, by) = (place(range), describe(*reader));
                        let _ = write!(line, ", read at {place} (layout {:X}) by {by}", range.layout);
                    } else if found && step.shown {
                        line += ", on display";
                    }
                    lines.push(line);
                }
                if !found {
                    continue;
                }
                let mut forget = |range: &MemoryRange, same_layout_only| {
                    cut_out_range(&mut who, range, same_layout_only, |wanted| &mut wanted.range);
                };
                if step.replaces {
                    live.remove(&step.writes[0]);
                    forget(&step.writes[0], false);
                } else if !step.follows_rows() {
                    live.remove_lines(&step.writes[0], &step.lines);
                }
                if step.follows_rows() {
                    step.remove_replaced_depth(&mut live);
                    if step.replaces_depth && step.replaces_stencil {
                        forget(&step.writes[1], false);
                    } else if step.replaces_depth {
                        forget(&step.writes[1], true);
                    } else if step.replaces_stencil {
                        forget(&step.writes[2], true);
                    }
                }
                for read in reads.iter() {
                    live.add(*read);
                    who.push(Wanted { range: *read, reader: index });
                }
            }
            if live == at_end {
                break;
            }
        }
        let head = format!("the last frame's {} steps by kind, last to first ({} kinds):", current.len(), lines.len());
        lines.insert(0, head);
        lines
    }

    /// For a frame of which a transfer is left out but none of the draws before it, after the last look at it: a game
    /// that none of the rules covers.
    fn outline(&self) -> Vec<String> {
        const MOST_LINES: usize = 28;
        let needed = self.solver.last_needed();
        if needed.len() != self.previous.len() + self.current.len() {
            return Vec::new();
        }
        let needed = &needed[self.previous.len()..];
        let seen = |kind: StepKind| self.seen[kind as usize];
        let mut lines = vec![format!(
            "a frame in outline: a transfer is left out but none of the {} draws ({} fills, {} transfers, {} copies)",
            seen(StepKind::Draw),
            seen(StepKind::Fill),
            seen(StepKind::Transfer),
            seen(StepKind::Copy)
        )];
        // Draws one after the other to the same buffers are one line.
        let same_buffers = |(a, _): &(&Step, &bool), (b, _): &(&Step, &bool)| {
            a.kind == StepKind::Draw && b.kind == StepKind::Draw && a.buffer_start == b.buffer_start
        };
        let steps: Vec<_> = self.current.iter().zip(needed).collect();
        for steps in steps.chunk_by(same_buffers).take(MOST_LINES) {
            let (step, needed) = steps[0];
            let write = place(&step.writes[0]);
            if step.kind == StepKind::Draw {
                let count = |is_one: fn(&(&Step, &bool)) -> bool| steps.iter().filter(|step| is_one(step)).count();
                lines.push(format!(
                    "outline: {} kinds of draw to colour {:08X}, depth {:08X}: {} needed, {} replace the colour the \
                     target held and {} its depth, the first writes {write}",
                    steps.len(),
                    step.buffer_start[0].0,
                    step.buffer_start[1].0,
                    count(|(_, needed)| **needed),
                    count(|(step, _)| step.replaces),
                    count(|(step, _)| step.replaces_depth),
                ));
                continue;
            }
            let read = step.reads.first().map_or(MemoryRange::default(), |(read, _)| *read);
            let state = match (step.shown, *needed) {
                (true, _) => "shown",
                (_, true) => "needed",
                _ => "not needed",
            };
            let left_out = if self.trust.has_reached_unneeded(step.key) { ", left out" } else { "" };
            lines.push(format!(
                "outline: {} from {} to {write}: {state}{left_out}",
                kind_name(step.kind),
                place(&read)
            ));
        }
        lines
    }
}

/// The steps of a frame, some to a line. `*` on display, `~` left out.
fn step_list(which: &str, steps: &[Step], left: &[bool]) -> Vec<String> {
    const A_LINE: usize = 24;
    /// Enough to see what the frame was, and no flood in the log.
    const MOST: usize = 240;
    let shown = &steps[..steps.len().min(MOST)];
    let lines = shown.chunks(A_LINE).enumerate().map(|(line, chunk)| {
        let mut text = format!("{which}, {} steps:", steps.len());
        for (at, step) in chunk.iter().enumerate() {
            let index = line * A_LINE + at;
            let _ = write!(text, " #{index} {}", kind_name(step.kind));
            if !step.writes[0].is_empty() {
                let _ = write!(text, " {:08X}", step.writes[0].start.0);
            }
            if step.follows_rows() {
                let _ = write!(text, " r{}-{}", step.rows.0, step.rows.1);
            }
            if step.shown {
                text.push('*');
            }
            if left.get(index) == Some(&true) {
                text.push('~');
            }
        }
        text
    });
    lines.collect()
}
