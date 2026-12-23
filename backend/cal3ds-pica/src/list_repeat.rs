// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-list-repeat`: Shader program analysis and command-list repeat (reuse of unchanged render results).
//!
//! Command lists a game sends again unchanged: their picture is kept and put back in place of drawing them again.
//!
//! A game redraws what has not changed, frame after frame. Monster Hunter 4 Ultimate makes its touch screen anew with one
//! list of some 214 draws every frame, in the buffer it draws the top screen in next, though nothing on it moves: two lists
//! take turns, each the same as the one two frames before, draw for draw. On an Adreno 610 at 1.5x that is a fifth of the
//! GPU's frame, and the vertices of most of those draws are shaded on the processor.
//!
//! Such a list is recorded when it is carried out: a [key](key) for each of its draws, and whether its result could be put
//! back without drawing. For that it has to have one colour and depth target, know what an area of it [held](prior) before
//! (mostly because the first draw overwrites it), keep every later draw within that area, and read nothing of the target
//! that it did not draw itself first. When a run has the keys of the run before at its address, colour and depth of the area
//! are kept ([`ListResults::capture`](crate::rasterizer::ListResults::capture)).
//!
//! The next time the list comes it is checked: run without drawing. Its registers are written as always, its draws only get
//! their keys, which are compared. If every one is the same, the area gets back what was kept and the draws are not made,
//! nor their vertices shaded. If one is not, what the run changed is put back as it was and the list is carried out as
//! usual. If only draws after the kept ones are different, those are drawn over what is put back.
//!
//! Here is what is remembered and decided. `core/repeat.rs` runs the lists, as only it gets at the command processor.

mod key;
mod policy;
mod prior;

use crate::core::PicaState;
use crate::rasterizer::Rasterizer;
use crate::regs::{ColorFormat, DepthFormat, RasterizerRegs, RegsInternal, ScissorMode, id};
use crate::shader::GeometryPipeline;
use bytemuck::{Pod, Zeroable};
use cal3ds_api::{PAddr, State, StateMode, StateWriter};
use cal3ds_common::logging::Experiment;
use cal3ds_common::math::{Rect, hash_combine};
use cal3ds_mem::GuestMemory;
pub(crate) use key::Draw;
use key::{DrawKey, Hasher, Tally};
pub use prior::PriorRule;
use prior::{Buffer, PriorContent, contains};

/// How a list that was carried out ended: why its picture was not kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum RepeatEnd {
    Same,
    Differed,
    FirstRun,
    ShadowOrFlipped,
    AssemblerBusy,
    ScissorExcluding,
    FirstNotOverwriting,
    FirstNotCovering,
    OtherTarget,
    OutsideArea,
    DepthNotKept,
    TooManyVertices,
    IndexData,
    VertexData,
    ShadowTexture,
    OwnDepthRead,
    OwnColourRead,
    OwnColourOutside,
    TooManyTextureBytes,
    TextureData,
    Immediate,
    /// No longer an end: a list is followed into those it jumps to.
    Jumped,
    NoDraws,
    AssemblerAtEnd,
    CaptureFailed,
    NotFollowed,
    BackedOff,
    GsUniformInput,
    GsBusyAtEnd,
    /// Too few draws to be worth it.
    FewDraws,
    /// Too many lists kept that came lately.
    NoRoom,
    /// No memory left of what is set aside.
    OverBudget,
    /// The renderer left a draw of the run out.
    DrawLeftOut,
}
impl RepeatEnd {
    pub const COUNT: usize = Self::DrawLeftOut as usize + 1;
    /// For the statistics, by number.
    pub const NAMES: [&str; Self::COUNT] = [
        "same",
        "different",
        "first run",
        "shadow or flipped",
        "assembler busy",
        "scissor out",
        "first not over",
        "first not covering",
        "other target",
        "outside area",
        "depth not kept",
        "too many vertices",
        "index data",
        "vertex data",
        "shadow texture",
        "own depth read",
        "own colour read",
        "own colour outside",
        "texture bytes",
        "texture data",
        "immediate",
        "jumped",
        "no draws",
        "assembler at end",
        "capture failed",
        "not followed",
        "backed off",
        "gs uniform input",
        "gs busy at end",
        "few draws",
        "no room",
        "over budget",
        "a draw left out",
    ];
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct ListRepeatFigures {
    /// Lists that were not drawn again. The next too: of all, and of those for the bottom screen.
    pub repeated: [u32; 2],
    pub draws_left_out: [u32; 2],
    /// By [`RepeatEnd`].
    pub ends: [[u32; RepeatEnd::COUNT]; 2],
    /// Checked and different.
    pub different: u32,
    pub not_put_back: u32,
    pub kept: u32,
    /// Of those, of colour alone, as the draws write no depth or stencil.
    pub kept_colour_only: u32,
    /// Lists found by where they draw, not by their address.
    pub found_by_role: u32,
    /// Runs whose colour, and whose depth, each [`PriorRule`] told the prior content of.
    pub prior: [[u32; PriorRule::COUNT]; 2],
    pub verified: u32,
    pub verified_different: u32,
}
impl Default for ListRepeatFigures {
    fn default() -> Self {
        Self::zeroed()
    }
}

/// Where a list draws first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FirstDraw {
    /// It does not draw. Such a list has nothing to put back and gets no record: games send many (a dozen a frame and more),
    /// which would push out those that do.
    None,
    /// The first draw is behind a jump, or the list ends in the middle of a command.
    Unknown,
    /// A hash of target and viewport.
    At(u64),
}
impl FirstDraw {
    /// Of a list of `len` words, before it runs.
    pub fn of(regs: &RegsInternal, len: u32, word: impl Fn(u32) -> u32) -> Self {
        const PLACE: [u32; 5] = [
            id::DEPTH_BUFFER_ADDRESS,
            id::COLOR_BUFFER_ADDRESS,
            id::COLOR_BUFFER_ADDRESS + 1, // width and height
            id::VIEWPORT_SIZE_X,
            id::VIEWPORT_SIZE_Y,
        ];
        let mut place = PLACE.map(|register| regs.words()[register as usize]);
        let mut at = 0;
        while at + 1 < len {
            let (first, header) = (word(at), crate::core::CommandHeader(word(at + 1)));
            at += 2;
            let mask = crate::core::expand_mask(header.mask());
            for i in 0..=header.extra() {
                let value = match i {
                    0 => first,
                    _ if at >= len => return Self::Unknown,
                    _ => {
                        at += 1;
                        word(at - 1)
                    }
                };
                match header.id() + if header.sequential() { i } else { 0 } {
                    id::TRIGGER_DRAW | id::TRIGGER_DRAW_INDEXED => {
                        return Self::At(place.map(u64::from).into_iter().reduce(hash_combine).unwrap_or(0));
                    }
                    register if id::COMMAND_BUFFER_TRIGGER.contains(&register) => return Self::Unknown,
                    register => {
                        if let Some(which) = PLACE.iter().position(|&it| it == register) {
                            place[which] = place[which] & !mask | value & mask;
                        }
                    }
                }
            }
            at += at % 2;
        }
        if at <= len { Self::None } else { Self::Unknown }
    }
}

/// The buffers that the registers name.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Target {
    pub colour: Buffer,
    pub depth: Buffer,
    pub colour_format: ColorFormat,
    depth_format: DepthFormat,
    pub width: u32,
    pub height: u32,
}
impl Target {
    pub fn of(regs: &RegsInternal) -> Self {
        let target = regs.framebuffer.framebuffer();
        let (width, height) = (target.width(), target.height());
        let (colour_format, depth_format) = (target.color_format(), target.depth_format());
        // One format does not exist.
        let exists = matches!(depth_format, DepthFormat::D16 | DepthFormat::D24 | DepthFormat::D24S8);
        let depth_bytes = if exists { depth_format.bytes_per_pixel() } else { 0 };
        Self {
            colour: Buffer {
                addr: target.color_buffer_physical_address(),
                bytes: width * height * colour_format.bytes_per_pixel(),
            },
            depth: Buffer { addr: target.depth_buffer_physical_address(), bytes: width * height * depth_bytes },
            colour_format,
            depth_format,
            width,
            height,
        }
    }
}
/// Where the draw can reach, in the terms of the viewport.
fn draw_area(regs: &RasterizerRegs) -> Rect<i32> {
    let mut area = regs.viewport_rect();
    let scissor = regs.scissor_test();
    if scissor.mode() == ScissorMode::INCLUDE {
        area.left = area.left.max(scissor.x1() as i32);
        area.bottom = area.bottom.max(scissor.y1() as i32);
        area.right = area.right.min(scissor.x2() as i32 + 1);
        area.top = area.top.min(scissor.y2() as i32 + 1);
    }
    area
}

/// What the first draw of a list overwrites completely.
#[derive(Clone, Copy, Default)]
pub(crate) struct Overwritten {
    pub may_colour: bool,
    pub colour: bool,
    pub depth: bool,
}
/// Of the list under way or its last run.
#[derive(Clone, Copy)]
struct Place {
    target: Target,
    area: Rect<i32>,
    /// What depth and stencil held before is known, so that they can be kept too. If not, no draw of the list may go by
    /// them.
    with_depth: bool,
}

/// What draws through the geometry shader leave that the registers do not tell: b15, which the pipeline sets after every
/// run, and the shader unit, whose registers last from one run to the next. Put back with the picture, as the draws would
/// have left them.
pub(crate) struct KeptGeometry {
    pub b15: u8,
    /// State of the [`GeometryPipeline`].
    pub pipeline: Vec<u8>,
}
pub(crate) struct Kept {
    /// All of the list, or the first ones where its later draws change from run to run (Monster Hunter's map marker on a
    /// panel of 214 draws).
    draws: usize,
    pub area: Rect<i32>,
    pub target: Target,
    /// Depth and stencil are kept with the colour: only where a draw writes them, as otherwise they stay what they were.
    pub depth: bool,
    pub geometry: Option<KeptGeometry>,
}
#[derive(Default)]
struct Record {
    addr: PAddr,
    len: u32,
    /// When it came last, by the clock.
    used: u64,
    /// The draws of its last run that was carried out.
    keys: Vec<DrawKey>,
    /// Whether that run's result can be put back.
    repeatable: bool,
    place: Option<Place>,
    /// The picture is in the slot of the record's number.
    kept: Option<Kept>,
    /// Where it draws and how many lists that drew there had come since the last transfer when it came. A list sent from
    /// another place each time is found by these (Metal Gear Solid's touch screen comes from two buffers in turn, a little
    /// further on in them every frame).
    role: Option<u64>,
    ordinal: u32,
    /// Runs in a row that were not the run before, and the clock before which it is not recorded again: a list that changes
    /// every frame costs no keys for long.
    changed: u32,
    record_after: u64,
    /// Checks in a row that found it different.
    check_failures: u32,
    /// The draws at the beginning that were the same as in the run before, the last time it differed, if they are enough: the
    /// next recorded run keeps its picture there.
    stable: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Phase {
    /// The list is not followed.
    #[default]
    Off,
    Recording,
    /// It runs without its draws being made.
    Checking,
}
/// How far a check is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Check {
    #[default]
    Same,
    Different,
    /// The first draws were put back, and the rest is drawn.
    Switched,
}
/// The list under way.
#[derive(Default)]
struct Following {
    phase: Phase,
    /// Its record.
    slot: usize,
    keys: Vec<DrawKey>,
    /// Why it cannot be put back.
    stopped: Option<RepeatEnd>,
    /// The same for the log.
    note: String,
    place: Option<Place>,
    /// What the area held before, for the key of the first draw.
    prior: u64,
    tally: Tally,
    /// Draws in the picture that was kept during this run.
    kept_during: Option<usize>,
    /// Viewport and colour target of the first draw, whatever becomes of the run.
    view: Option<(Rect<i32>, PAddr)>,
    /// [`Rasterizer::draws_not_drawn`] when the run began: if that counts up, the target does not hold all that its draws
    /// tell.
    not_drawn_before: u64,
    /// A draw writes depth or stencil.
    writes_depth: bool,
    /// Checking: the draws that were the same so far.
    at: usize,
    check: Check,
}
/// What to do before a draw that is recorded.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Due {
    Nothing,
    /// The draws so far are those that stayed the same the last time.
    Keep,
    /// They are those of the kept picture, and it is to be compared with them.
    Verify,
}

/// Limits what is written to the log.
#[derive(Default)]
struct Told {
    ends: Vec<(PAddr, RepeatEnd)>,
    verified: Vec<PAddr>,
    no_room: bool,
    long: u32,
    bottom: u32,
    /// When the last of those was told.
    bottom_clock: u64,
}
impl Told {
    /// Once for each list and reason.
    fn is_new(&mut self, list: PAddr, end: RepeatEnd, most: usize) -> bool {
        let new = self.ends.len() < most && !self.ends.contains(&(list, end));
        if new {
            self.ends.push((list, end));
        }
        new
    }
}

/// Records of lists and what is known of their pictures.
#[derive(Default)]
pub struct ListRepeat {
    /// Up to [`policy::RECORDS`].
    records: Vec<Record>,
    /// Counts lists.
    clock: u64,
    run: Following,
    prior: PriorContent,
    hasher: Hasher,
    /// Lists since the last transfer, for each place they draw to.
    roles: Vec<(u64, u32)>,
    /// The clock at that transfer. A record used after it is not taken for another list.
    transfer_clock: u64,
    /// A list found unchanged is drawn after all, to compare.
    verify_pending: bool,
    verify_turn: u32,
    /// As if the experiment were on.
    #[cfg(test)]
    pub(crate) verifies: bool,
    figures: ListRepeatFigures,
    told: Told,
}

/// For [`ListRepeat`] at a time when no draw is made.
pub(crate) struct Surroundings<'a> {
    pub memory: &'a GuestMemory,
    pub pica: &'a PicaState,
    pub geometry: &'a GeometryPipeline,
    pub assembler_empty: bool,
    pub rasterizer: &'a mut dyn Rasterizer,
}

impl ListRepeat {
    /// A fill was carried out.
    pub fn note_fill(&mut self, memory: &GuestMemory, start: PAddr, end: PAddr, value: u32, mode: u32) {
        self.prior.note_fill(memory, start, end, value, mode);
    }
    pub fn note_transfer(&mut self) {
        self.roles.clear();
        self.transfer_clock = self.clock;
    }
    /// What memory holds is new, and not by writes that were counted.
    pub fn forget(&mut self, rasterizer: &mut dyn Rasterizer) {
        for (slot, record) in self.records.iter_mut().enumerate() {
            release(record, slot, rasterizer);
        }
        self.records.clear();
        self.note_transfer();
        self.prior = PriorContent::default();
        self.hasher.forget_tables();
    }
    pub fn take_figures(&mut self) -> ListRepeatFigures {
        std::mem::take(&mut self.figures)
    }

    pub(crate) fn phase(&self) -> Phase {
        self.run.phase
    }
    pub(crate) fn check(&self) -> Check {
        self.run.check
    }
    fn record(&mut self) -> &mut Record {
        &mut self.records[self.run.slot]
    }
    pub(crate) fn kept(&self) -> Option<(u32, &Kept)> {
        let kept = self.records.get(self.run.slot)?.kept.as_ref()?;
        Some((self.run.slot as u32, kept))
    }

    /// Before a list. `first` is `None` if it is not followed. [`Phase::Checking`] if it may repeat.
    pub(crate) fn begin(
        &mut self,
        list: PAddr,
        len: u32,
        first: Option<FirstDraw>,
        rasterizer: &mut dyn Rasterizer,
    ) -> Phase {
        self.run.phase = Phase::Off;
        let role = match first {
            None => {
                self.figures.ends[0][RepeatEnd::NotFollowed as usize] += 1;
                return Phase::Off;
            }
            Some(FirstDraw::None) => {
                self.figures.ends[0][RepeatEnd::NoDraws as usize] += 1;
                return Phase::Off;
            }
            Some(FirstDraw::Unknown) => None,
            Some(FirstDraw::At(role)) => Some(role),
        };
        self.clock += 1;
        let ordinal = role.map_or(0, |role| self.next_ordinal(role));
        let slot = self.find(list, len, role, ordinal, rasterizer);
        let record = &mut self.records[slot];
        (record.role, record.ordinal, record.used) = (role, ordinal, self.clock);
        self.run.slot = slot;
        if record.kept.is_some() && record.repeatable {
            self.restart(Phase::Checking);
        } else {
            self.begin_recording(rasterizer.draws_not_drawn());
        }
        self.run.phase
    }
    fn restart(&mut self, phase: Phase) {
        let run = &mut self.run;
        run.keys.clear();
        run.note.clear();
        run.tally.clear();
        *run = Following {
            phase,
            slot: run.slot,
            keys: std::mem::take(&mut run.keys),
            note: std::mem::take(&mut run.note),
            tally: std::mem::take(&mut run.tally),
            ..Following::default()
        };
    }
    /// The list is carried out. One that changes from one run to the next is not looked at for a while.
    pub(crate) fn begin_recording(&mut self, not_drawn: u64) {
        if self.clock < self.record().record_after {
            self.run.phase = Phase::Off;
            self.figures.ends[0][RepeatEnd::BackedOff as usize] += 1;
            return;
        }
        self.restart(Phase::Recording);
        self.run.not_drawn_before = not_drawn;
    }
    /// How many lists that draw there came before this one since the last transfer.
    fn next_ordinal(&mut self, role: u64) -> u32 {
        const MOST: usize = 64;
        let at = self.roles.iter().position(|&(it, _)| it == role).unwrap_or_else(|| {
            if self.roles.len() >= MOST {
                self.roles.clear();
            }
            self.roles.push((role, 0));
            self.roles.len() - 1
        });
        let count = &mut self.roles[at].1;
        *count += 1;
        *count - 1
    }
    /// Its record: the one of its address, else the nearest one of a list that drew where it draws, in its place, that has
    /// not come since the last transfer, a little before or after it in memory and of about its size. (Its keys say whether
    /// it is the same.) Games that send from two buffers in turn have a list of the other buffer come in between, far off:
    /// that one is not taken (Monster Hunter 4's stay where they are).
    fn find(
        &mut self,
        list: PAddr,
        len: u32,
        role: Option<u64>,
        ordinal: u32,
        rasterizer: &mut dyn Rasterizer,
    ) -> usize {
        if let Some(slot) = self.records.iter().position(|record| (record.addr, record.len) == (list, len)) {
            return slot;
        }
        let distance = |record: &Record| record.addr.0.abs_diff(list.0);
        let moved = self.records.iter_mut().enumerate().filter(|(_, record)| {
            role.is_some()
                && record.role == role
                && record.ordinal == ordinal
                && record.used <= self.transfer_clock
                && policy::may_have_moved(distance(record), record.len, len)
        });
        if let Some((slot, record)) = moved.min_by_key(|(_, record)| distance(record)) {
            (record.addr, record.len) = (list, len);
            self.figures.found_by_role += 1;
            return slot;
        }
        let new = Record { addr: list, len, ..Record::default() };
        if self.records.len() < policy::RECORDS {
            self.records.push(new);
            return self.records.len() - 1;
        }
        let (slot, oldest) = self.records.iter_mut().enumerate().min_by_key(|(_, record)| record.used).unwrap();
        release(oldest, slot, rasterizer);
        *oldest = new;
        slot
    }

    /// A vertex is given through registers. It gets no key, so such a list is drawn as it comes. `true` if the list is
    /// only checked: the vertex is not drawn.
    pub(crate) fn note_immediate(&mut self) -> bool {
        match self.run.phase {
            Phase::Off => false,
            Phase::Recording => {
                // The keys so far stay for the log.
                self.run.stopped.get_or_insert(RepeatEnd::Immediate);
                false
            }
            Phase::Checking => {
                self.run.check = Check::Different;
                true
            }
        }
    }

    // While a list is recorded, before each draw: `accepts`, `accepts_target`, `due`, `add`.

    fn stop(&mut self, why: RepeatEnd) -> bool {
        use std::fmt::Write;
        let run = &mut self.run;
        let _ = write!(run.note, " (stopped at draw {})", run.keys.len());
        run.stopped = Some(why);
        run.keys.clear();
        false
    }
    /// `false` if the draw needs no key.
    pub(crate) fn accepts(&mut self, regs: &RegsInternal, assembler_empty: bool) -> bool {
        let framebuffer = regs.framebuffer.framebuffer();
        self.run
            .view
            .get_or_insert_with(|| (regs.rasterizer.viewport_rect(), framebuffer.color_buffer_physical_address()));
        if self.run.stopped.is_some() {
            return false;
        }
        if regs.framebuffer.is_shadow_rendering() || framebuffer.is_flipped() {
            return self.stop(RepeatEnd::ShadowOrFlipped);
        }
        if !assembler_empty {
            return self.stop(RepeatEnd::AssemblerBusy);
        }
        if !matches!(regs.rasterizer.scissor_test().mode(), ScissorMode::INCLUDE | ScissorMode::DISABLED) {
            return self.stop(RepeatEnd::ScissorExcluding);
        }
        true
    }
    /// Whether this is the first draw, for which [`Self::accepts_target`] and [`Self::compare`] have to know what it
    /// overwrites.
    pub(crate) fn is_first(&self) -> bool {
        match self.run.phase {
            Phase::Checking => self.run.at == 0,
            _ => self.run.keys.is_empty(),
        }
    }
    /// One target, an area of it whose content before is known, and every draw within it.
    pub(crate) fn accepts_target(&mut self, memory: &GuestMemory, regs: &RegsInternal, first: Overwritten) -> bool {
        let (target, area) = (Target::of(regs), draw_area(&regs.rasterizer));
        let place = match self.run.place {
            Some(place) if place.target != target => return self.stop(RepeatEnd::OtherTarget),
            Some(place) if !contains(&place.area, &area) => return self.stop(RepeatEnd::OutsideArea),
            Some(place) => place,
            None => {
                let Some((prior, rules)) = self.prior_key(memory, &target, &area, first) else {
                    return self.stop(if first.may_colour {
                        RepeatEnd::FirstNotCovering
                    } else {
                        RepeatEnd::FirstNotOverwriting
                    });
                };
                for (figures, rule) in self.figures.prior.iter_mut().zip(rules) {
                    if let Some(rule) = rule {
                        figures[rule as usize] += 1;
                    }
                }
                self.run.prior = prior;
                *self.run.place.insert(Place { target, area, with_depth: rules[1].is_some() })
            }
        };
        let merger = regs.framebuffer.output_merger();
        let uses_depth = merger.depth_test_enable() || merger.depth_write_enable() || merger.stencil_test().enable();
        if uses_depth && !place.with_depth {
            return self.stop(RepeatEnd::DepthNotKept);
        }
        true
    }
    /// What the area held before the first draw, and whether that is known of the depth too.
    fn prior_key(
        &self,
        memory: &GuestMemory,
        target: &Target,
        area: &Rect<i32>,
        first: Overwritten,
    ) -> Option<(u64, [Option<PriorRule>; 2])> {
        let (colour, colour_rule) = self.prior.key(memory, target.colour, area, first.colour)?;
        let depth = self.prior.key(memory, target.depth, area, first.depth);
        let key = depth.map_or(colour, |(depth, _)| hash_combine(hash_combine(colour, depth), 0x6470));
        Some((key, [Some(colour_rule), depth.map(|(_, rule)| rule)]))
    }
    pub(crate) fn due(&self) -> Due {
        let (index, record) = (self.run.keys.len(), &self.records[self.run.slot]);
        match &record.kept {
            _ if index == 0 => Due::Nothing,
            Some(kept) if self.verify_pending && index == kept.draws && index < record.keys.len() => Due::Verify,
            None if self.run.kept_during.is_none() && record.stable == Some(index) => Due::Keep,
            _ => Due::Nothing,
        }
    }
    /// The picture of the draws so far.
    pub(crate) fn keep_prefix(&mut self, around: Surroundings<'_>) {
        let draws = self.run.keys.len();
        if self.keep(draws, around) == RepeatEnd::Same {
            self.run.kept_during = Some(draws);
        }
    }
    /// The draw is made after this.
    pub(crate) fn add(&mut self, mut draw: Draw<'_>) {
        let Some(place) = self.run.place else { return };
        let is_first = self.run.keys.is_empty();
        let parts = draw.parts(&mut self.run.tally, &mut self.hasher, &place.target, &place.area, is_first);
        let mut key = match parts {
            Ok(parts) => DrawKey::new(parts),
            Err((why, text)) => {
                self.run.note += &text;
                self.stop(why);
                return;
            }
        };
        if is_first {
            key.hash = hash_combine(key.hash, self.run.prior);
        }
        self.run.keys.push(key);
        // As the software rasterizer writes them: depth where its write is on, stencil where the test is, both only where
        // the target lets them be written.
        let framebuffer = &draw.pica.regs.internal.framebuffer;
        let merger = framebuffer.output_merger();
        self.run.writes_depth |= framebuffer.framebuffer().allow_depth_stencil_write() != 0
            && (merger.depth_write_enable() || merger.stencil_test().enable());
    }

    // While a list is checked.

    /// The draws so far are those of the kept picture, and the list goes on: this draw and the rest are to be drawn over it.
    pub(crate) fn is_at_end_of_kept(&self) -> bool {
        let record = &self.records[self.run.slot];
        self.run.check == Check::Same
            && record.kept.as_ref().is_some_and(|kept| self.run.at == kept.draws && kept.draws < record.keys.len())
    }
    /// Whether the draw is the same as in the run before. It counts if so.
    pub(crate) fn compare(&mut self, mut draw: Draw<'_>, first: Overwritten) {
        if self.run.check != Check::Same {
            return;
        }
        let record = &self.records[self.run.slot];
        let (at, regs) = (self.run.at, &draw.pica.regs.internal);
        let (target, empty) = (Target::of(regs), draw.pica.draw.assembler_empty);
        let first_area = draw_area(&regs.rasterizer);
        let mut key = None;
        if let Some(place) = record.place
            && at < record.keys.len()
            && empty
            && let Ok(parts) = draw.parts(&mut self.run.tally, &mut self.hasher, &target, &place.area, at == 0)
        {
            let mut made = DrawKey::new(parts);
            let mut fits = true;
            if at == 0 {
                let prior = self.prior_key(draw.memory, &target, &first_area, first);
                fits = prior.is_some_and(|(_, [_, depth])| depth.is_some() == place.with_depth);
                made.hash = hash_combine(made.hash, prior.map_or(0, |(key, _)| key));
            }
            if fits && made.hash == record.keys[at].hash {
                self.run.at += 1;
                return;
            }
            key = Some(made);
        }
        self.run.check = Check::Different;
        if self.told.is_new(record.addr, RepeatEnd::Differed, 64) {
            log::info!(
                target: "HW.GPU",
                "List {:08X} checked and different at draw {at} of {}: assembler {}, key {}, parts{}",
                record.addr.0,
                record.keys.len(),
                if empty { "empty" } else { "busy" },
                if key.is_some() { "made" } else { "not made" },
                key.map_or(String::new(), |key| key.differing(&record.keys[at]))
            );
        }
    }
    pub(crate) fn set_different(&mut self) {
        self.run.check = Check::Different;
    }
    /// All draws of the record were the same.
    pub(crate) fn is_same(&self) -> bool {
        self.run.check == Check::Same && self.run.at == self.records[self.run.slot].keys.len()
    }
    /// Whether this list is drawn after all and compared with what would have been put back.
    pub(crate) fn turns_to_verify(&mut self) -> bool {
        let on = Experiment::VerifyListRepeat.on();
        #[cfg(test)]
        let on = on || self.verifies;
        if !on {
            return false;
        }
        self.verify_turn = self.verify_turn.wrapping_add(1);
        self.verify_pending = (self.verify_turn - 1).is_multiple_of(policy::VERIFY_EVERY);
        self.verify_pending
    }
    pub(crate) fn note_not_put_back(&mut self) {
        self.figures.not_put_back += 1;
    }
    /// The picture is back in the target. `true` if draws of the list come after it.
    pub(crate) fn note_put_back(&mut self, memory: &GuestMemory) -> bool {
        self.run.phase = Phase::Off;
        let record = &mut self.records[self.run.slot];
        record.check_failures = 0;
        let Some(kept) = &record.kept else { return false };
        let of = 0..1 + usize::from(policy::is_bottom_screen(&kept.area));
        self.figures.repeated[of.clone()].iter_mut().for_each(|lists| *lists += 1);
        self.figures.draws_left_out[of].iter_mut().for_each(|draws| *draws += kept.draws as u32);
        let goes_on = kept.draws < record.keys.len();
        crate::frame_state::line(|| format!("list repeated: {} draws not made", kept.draws));
        if goes_on {
            self.run.check = Check::Switched;
        } else {
            self.note_result(memory);
        }
        goes_on
    }
    /// The state is back to what it was before the list, which is carried out now. It is not kept again at once if it was
    /// different, and the longer the more often that happened: keeping it costs a copy each time.
    pub(crate) fn end_failed_check(&mut self, rasterizer: &mut dyn Rasterizer) {
        self.hasher.forget_tables();
        if !self.verify_pending {
            self.figures.different += 1;
            let (clock, slot) = (self.clock, self.run.slot);
            let record = &mut self.records[slot];
            release(record, slot, rasterizer);
            record.check_failures = (record.check_failures + 1).min(5);
            record.record_after = policy::record_after_failure(clock, record.check_failures);
        }
        self.begin_recording(rasterizer.draws_not_drawn());
    }

    // Pictures.

    pub(crate) fn verify(&mut self, pica: &PicaState, rasterizer: &mut dyn Rasterizer) {
        self.verify_pending = false;
        let slot = self.run.slot;
        let record = &self.records[slot];
        let Some(kept) = &record.kept else { return };
        let differing = rasterizer.list_results().and_then(|results| results.verify(pica, slot as u32, &kept.area));
        self.figures.verified += 1;
        if differing == Some(0) {
            return;
        }
        self.figures.verified_different += 1;
        if self.told.verified.len() < 32 && !self.told.verified.contains(&record.addr) {
            self.told.verified.push(record.addr);
            log::warn!(
                target: "HW.GPU",
                "List {:08X} drawn again to compare: {} pixels differ from what would have been put back (image of {} draws \
                 of {})",
                record.addr.0,
                differing.map_or("could not compare,".into(), |pixels| pixels.to_string()),
                kept.draws,
                record.keys.len()
            );
        }
    }
    /// Keeps the picture that the first `draws` of the run left. The record has none. [`RepeatEnd::Same`] if it is kept.
    fn keep(&mut self, draws: usize, around: Surroundings<'_>) -> RepeatEnd {
        let Surroundings { pica, geometry, rasterizer, .. } = around;
        if draws < policy::MIN_KEPT_DRAWS {
            return RepeatEnd::FewDraws;
        }
        // The target holds the run's picture only if every draw of it was drawn. One the renderer left out, while its
        // pipeline or the source of its vertex shader was made in the background, is not in it, and would be missing from
        // every frame the picture is put back in, for as long as the list comes unchanged: Luigi's Mansion 2 sends the list
        // of its touch screen unchanged on the screen a mission is chosen on, and started with shader caches that did not
        // have its 373 draws that screen stayed black until a button was pressed (the picture was kept in the third or fourth
        // frame, of a run that had all of them left out). The run after this one is the same and is asked again.
        if rasterizer.draws_not_drawn() != self.run.not_drawn_before {
            return RepeatEnd::DrawLeftOut;
        }
        let Some(Place { target, area, with_depth }) = self.run.place else { return RepeatEnd::NoDraws };
        // The rasterizer goes by the registers, and the end of a list may have set up another target. (The C++ keeps, and
        // puts back, a part of that one then.)
        if Target::of(&pica.regs.internal) != target {
            return RepeatEnd::OtherTarget;
        }
        // Depth and stencil only where a draw wrote them: else they hold what they held before, which the first draw's key
        // has, or no draw went by.
        let depth = with_depth && self.run.writes_depth;
        // Room for one more: one whose list has not come for a while gives way, if there is one.
        let count = self.records.iter().filter(|record| record.kept.is_some()).count();
        if count >= policy::MOST_KEPT {
            let kept = self.records.iter_mut().enumerate().filter(|(_, record)| record.kept.is_some());
            let Some((slot, oldest)) = kept.min_by_key(|(_, record)| record.used) else { return RepeatEnd::NoRoom };
            if oldest.used + policy::RECENT >= self.clock {
                if !std::mem::replace(&mut self.told.no_room, true) {
                    log::info!(
                        target: "HW.GPU",
                        "List {:08X}: no room to keep its result, {count} kept of lists all sent lately",
                        self.record().addr.0
                    );
                }
                return RepeatEnd::NoRoom;
            }
            release(oldest, slot, rasterizer);
        }
        // Within the memory set aside: pictures of lists that have not come for a little while give way, the oldest first,
        // then those that leave out fewer draws than this one would.
        let slot = self.run.slot;
        while !rasterizer.list_results().is_some_and(|results| results.fits(pica, slot as u32, &area, depth)) {
            let kept = || {
                let others = self.records.iter().enumerate();
                others.filter_map(|(at, record)| Some((at, record.used, record.kept.as_ref()?.draws)))
            };
            let oldest =
                kept().filter(|(_, used, _)| used + policy::IN_USE < self.clock).min_by_key(|&(_, used, _)| used);
            let smallest = || kept().filter(|&(_, _, its)| its < draws).min_by_key(|&(_, _, its)| its);
            let Some((giving_way, ..)) = oldest.or_else(smallest) else { return RepeatEnd::OverBudget };
            release(&mut self.records[giving_way], giving_way, rasterizer);
        }
        if !rasterizer.list_results().is_some_and(|results| results.capture(pica, slot as u32, &area, depth)) {
            return RepeatEnd::CaptureFailed;
        }
        let geometry = self.run.tally.used_gs.then(|| {
            let mut state = Vec::new();
            geometry.save(&mut StateWriter::new(&mut state, StateMode::RunAhead));
            KeptGeometry { b15: pica.gs.uniforms.b[15], pipeline: state }
        });
        self.records[slot].kept = Some(Kept { draws, area, target, depth, geometry });
        self.figures.kept += 1;
        self.figures.kept_colour_only += u32::from(!depth);
        RepeatEnd::Same
    }
    /// The target holds what the keys of the record tell, for the lists after it.
    fn note_result(&mut self, memory: &GuestMemory) {
        let record = &self.records[self.run.slot];
        if let Some(Place { target, area, with_depth }) = record.place
            && !record.keys.is_empty()
        {
            let keys = record.keys.iter().map(|key| key.hash);
            self.prior.note_list(memory, keys, area, target.colour, with_depth.then_some(target.depth));
        }
    }

    /// After a list that was carried out: it is kept if it was the run before as well.
    pub(crate) fn end(&mut self, around: Surroundings<'_>) {
        if self.verify_pending {
            // The list found unchanged was drawn after all: what it drew against what was kept.
            let record = &self.records[self.run.slot];
            if record.kept.as_ref().is_some_and(|kept| kept.draws >= record.keys.len()) {
                self.verify(around.pica, around.rasterizer);
            }
            self.verify_pending = false;
        }
        if std::mem::take(&mut self.run.phase) != Phase::Recording {
            return;
        }
        let slot = self.run.slot;
        let draws = self.run.keys.len();
        let (assembler_empty, geometry_empty) = (around.assembler_empty, around.geometry.is_empty());
        let record = &self.records[slot];
        let repeatable = self.run.stopped.is_none() && draws != 0 && assembler_empty && geometry_empty;
        // The draws at the beginning that are the same as in the run before.
        let pairs = || self.run.keys.iter().zip(&record.keys);
        let alike = pairs().take_while(|(new, old)| new.hash == old.hash).count();
        let leading = if repeatable && record.repeatable { alike } else { 0 };
        let same = repeatable && record.repeatable && leading == draws && draws == record.keys.len();
        let mut end = match self.run.stopped {
            Some(why) => why,
            None if draws == 0 => RepeatEnd::NoDraws,
            None if !assembler_empty => RepeatEnd::AssemblerAtEnd,
            None if !geometry_empty => RepeatEnd::GsBusyAtEnd,
            None if same => RepeatEnd::Same,
            None if record.keys.is_empty() => RepeatEnd::FirstRun,
            None => RepeatEnd::Differed,
        };
        let differing = |at: usize| pairs().nth(at).map_or(String::new(), |(new, old)| new.differing(old));
        if end == RepeatEnd::Differed {
            self.run.note = format!(
                "{}; {draws} draws against {}, first different draw {alike}, parts{}",
                self.run.note,
                record.keys.len(),
                differing(alike)
            );
        }
        let all_drawn = around.rasterizer.draws_not_drawn() == self.run.not_drawn_before;
        let memory = around.memory;
        if same {
            let record = &mut self.records[slot];
            record.changed = 0;
            // A picture of the whole run in place of one of its first draws.
            if record.kept.as_ref().is_some_and(|kept| kept.draws != draws) {
                release(record, slot, around.rasterizer);
            }
            if record.kept.is_none() {
                end = self.keep(draws, around);
            }
        } else {
            // The kept picture stays good where it is of this run's first draws: kept during it, or kept before of draws this
            // run made the same (its keys replace those of the record below).
            let is_of_this_run = record.kept.as_ref().is_some_and(|kept| {
                self.run.kept_during == Some(kept.draws) || kept.draws < record.keys.len() && leading >= kept.draws
            });
            if draws >= 64 && record.keys.len() >= 64 && self.told.long < 40 && leading < draws {
                self.told.long += 1;
                log::info!(
                    target: "HW.GPU",
                    "List {:08X} of {draws} draws differed from its run before at draw {leading} (parts{}), kept image of {} \
                     draws",
                    record.addr.0,
                    differing(leading),
                    record.kept.as_ref().filter(|_| is_of_this_run).map_or(0, |kept| kept.draws)
                );
            }
            let clock = self.clock;
            let record = &mut self.records[slot];
            if !is_of_this_run {
                release(record, slot, around.rasterizer);
            }
            record.stable = (leading >= policy::MIN_PREFIX).then_some(leading);
            record.changed =
                if record.stable.is_some() { 0 } else { (record.changed + 1).min(policy::MAX_CHANGED_STREAK) };
            record.record_after = policy::record_after_change(clock, record.changed).unwrap_or(record.record_after);
        }
        let record = &mut self.records[slot];
        record.repeatable = repeatable;
        std::mem::swap(&mut record.keys, &mut self.run.keys);
        record.place = self.run.place;
        if repeatable && all_drawn {
            // Every draw has a key and was drawn: what the run left is known.
            self.note_result(memory);
        }
        self.tell_end(end, draws);
    }
    fn tell_end(&mut self, end: RepeatEnd, draws: usize) {
        let record = &self.records[self.run.slot];
        let (view, colour) = self.run.view.unwrap_or_default();
        let bottom = policy::is_bottom_screen(&view);
        self.figures.ends[..1 + usize::from(bottom)].iter_mut().for_each(|ends| ends[end as usize] += 1);
        let (list, len, note) = (record.addr, record.len, &self.run.note);
        let told = &mut self.told;
        // Where the bottom screen's lists differ while one plays, now and then.
        if end == RepeatEnd::Differed && bottom && told.bottom < 40 && self.clock >= told.bottom_clock + 400 {
            told.bottom += 1;
            told.bottom_clock = self.clock;
            log::info!(
                target: "HW.GPU",
                "Bottom-screen list {:08X} ({len} bytes, role {:016X}/{}) differed{note}",
                list.0,
                record.role.unwrap_or(0),
                record.ordinal
            );
        }
        if end != RepeatEnd::Same && (end != RepeatEnd::FirstRun || bottom) && told.is_new(list, end, 96) {
            log::info!(
                target: "HW.GPU",
                "List {:08X} ({len} bytes) not kept: {} after {draws} draws{note}; first draw into {:08X}, viewport {}x{}{}",
                list.0,
                RepeatEnd::NAMES[end as usize],
                colour.0,
                view.width(),
                view.height(),
                if bottom { " (bottom screen)" } else { "" }
            );
        }
    }
}
fn release(record: &mut Record, slot: usize, rasterizer: &mut dyn Rasterizer) {
    if record.kept.take().is_some()
        && let Some(results) = rasterizer.list_results()
    {
        results.release(slot as u32);
    }
}
