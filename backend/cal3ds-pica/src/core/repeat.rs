// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-list-repeat`: runs the lists that [`ListRepeat`](crate::list_repeat::ListRepeat) follows.

#[cfg(test)]
mod tests;

use super::commands::Run;
#[cfg(not(test))]
use crate::draw_facts::facts;
use crate::list_repeat::{Check, Draw, Due, FirstDraw, Overwritten, Phase, Surroundings, Target};
use crate::regs::{DirtyRegs, PackedAttribute, Regs};
use crate::shader::{AttributeBuffer, PROGRAM_WORDS, ShaderSetup, Uniforms};
use cal3ds_api::{State, StateMode, StateReader, StateWriter};
// A test can say what the facts are.
#[cfg(test)]
use super::tests::facts;
use super::{DelayGenerator, Immediate, Luts};

/// What a list changes that is checked, to be put back if it is different. No vertex gets anywhere meanwhile, so the
/// geometry pipeline stays as it is.
struct Snapshot {
    regs: Regs,
    dirty: DirtyRegs,
    vs: Setup,
    gs: Setup,
    luts: Luts,
    default_attributes: AttributeBuffer,
    immediate: Immediate,
    delay: DelayGenerator,
    /// Its state.
    assembler: Vec<u8>,
    called_next: usize,
    /// How many there were. Those of a list that is different are taken back: it raises them again when it is carried
    /// out.
    interrupts: usize,
}
struct Setup {
    uniforms: Uniforms,
    queue: PackedAttribute,
    program: Box<[u32; PROGRAM_WORDS]>,
    swizzles: Box<[u32; PROGRAM_WORDS]>,
    lens: [u32; 2],
}
impl Setup {
    fn of(setup: &ShaderSetup) -> Self {
        Self {
            uniforms: setup.uniforms,
            queue: setup.uniform_queue,
            program: setup.program.clone(),
            swizzles: setup.swizzles.clone(),
            lens: [setup.program_len, setup.swizzle_len],
        }
    }
    fn put_back(self, setup: &mut ShaderSetup) {
        setup.uniforms = self.uniforms;
        setup.uniform_queue = self.queue;
        let [program_len, swizzle_len] = self.lens;
        if setup.program_len != program_len || setup.program != self.program {
            setup.replace_program(&self.program, program_len);
            setup.program_len = program_len;
        }
        if setup.swizzle_len != swizzle_len || setup.swizzles != self.swizzles {
            setup.replace_swizzles(&self.swizzles, swizzle_len);
            setup.swizzle_len = swizzle_len;
        }
        // What is worked out from the uniforms may be of those the list had set.
        setup.uniforms_dirty = true;
        setup.uniforms_epoch = setup.uniforms_epoch.wrapping_add(1);
    }
}

impl<'r, 'a: 'r> Run<'r, 'a> {
    /// The whole list, or what is not the same as the last time.
    pub fn list(&mut self, followed: bool) {
        let (at, words) = (self.processor.at, self.words);
        let first = followed.then(|| FirstDraw::of(&self.state.regs.internal, at.len, |index| words.word(index)));
        let phase = self.repeat.begin(at.addr, at.len * 4, first, self.cx.rasterizer);
        if phase == Phase::Checking && self.check_list() {
            return;
        }
        self.commands();
        let around = Surroundings {
            memory: self.memory,
            pica: self.state,
            geometry: &self.processor.geometry,
            assembler_empty: self.processor.assembler.is_empty(),
            rasterizer: self.cx.rasterizer,
        };
        self.repeat.end(around);
    }

    /// `false` if the list is still to be carried out. All is then as it was before.
    fn check_list(&mut self) -> bool {
        let (at, words) = (self.processor.at, self.words);
        let before = self.snapshot();
        self.commands();
        if self.repeat.check() == Check::Switched {
            return true;
        }
        if self.repeat.is_same()
            && self.processor.assembler.is_empty()
            && !self.repeat.turns_to_verify()
            && self.put_picture_back()
        {
            return true;
        }
        self.go_back_to(before);
        (self.processor.at, self.words, self.stop) = (at, words, false);
        self.repeat.end_failed_check(self.cx.rasterizer);
        false
    }
    fn snapshot(&self) -> Snapshot {
        let (state, processor) = (&*self.state, &*self.processor);
        let mut assembler = Vec::new();
        processor.assembler.save(&mut StateWriter::new(&mut assembler, StateMode::RunAhead));
        Snapshot {
            regs: state.regs,
            dirty: state.dirty,
            vs: Setup::of(&state.vs),
            gs: Setup::of(&state.gs),
            luts: state.luts.clone(),
            default_attributes: state.default_attributes,
            immediate: processor.immediate,
            delay: processor.delay,
            assembler,
            called_next: processor.called_next,
            interrupts: self.cx.interrupts.len(),
        }
    }
    fn go_back_to(&mut self, before: Snapshot) {
        let (state, processor) = (&mut *self.state, &mut *self.processor);
        state.regs = before.regs;
        state.dirty = before.dirty;
        before.vs.put_back(&mut state.vs);
        before.gs.put_back(&mut state.gs);
        state.luts = before.luts;
        state.default_attributes = before.default_attributes;
        processor.immediate = before.immediate;
        processor.delay = before.delay;
        let assembler = processor.assembler.load(&mut StateReader::new(&before.assembler, StateMode::RunAhead));
        debug_assert!(assembler.is_ok(), "{assembler:?}");
        processor.called_next = before.called_next;
        self.cx.interrupts.truncate(before.interrupts);
    }
    /// The area gets what was kept in place of the draws that were not made. `false` if it cannot (the target is no longer
    /// of that size or format).
    fn put_picture_back(&mut self) -> bool {
        let Some((slot, kept)) = self.repeat.kept() else { return false };
        // It goes into the target that the registers name.
        let restored = kept.target == Target::of(&self.state.regs.internal) && {
            self.cx.judge.other_work();
            let results = self.cx.rasterizer.list_results();
            results.is_some_and(|results| results.restore(self.state, slot, &kept.area, kept.depth))
        };
        if !restored {
            self.repeat.note_not_put_back();
            return false;
        }
        // All of the unit, as in the C++: a temporary that the list neither reads nor writes gets what it held when the
        // picture was kept, not what it holds now. Only a program that reads one it never set could tell.
        if let Some(geometry) = &kept.geometry {
            self.state.gs.uniforms.b[15] = geometry.b15;
            self.state.gs.uniforms_dirty = true;
            let mut state = StateReader::new(&geometry.pipeline, StateMode::RunAhead);
            let loaded = self.processor.geometry.load(&mut state);
            debug_assert!(loaded.is_ok(), "{loaded:?}");
        }
        self.repeat.note_put_back(self.memory);
        true
    }

    /// A draw of a list that is followed. `true` if it is not to be made.
    pub(super) fn leaves_draw_to_repeat(&mut self, indexed: bool) -> bool {
        match self.repeat.phase() {
            Phase::Off => false,
            Phase::Recording => {
                self.record_draw(indexed);
                false
            }
            Phase::Checking => self.check_draw(indexed),
        }
    }
    fn check_draw(&mut self, indexed: bool) -> bool {
        if self.repeat.is_at_end_of_kept() {
            // To compare it the list is drawn from the beginning, up to here.
            if !self.repeat.turns_to_verify() && self.put_picture_back() {
                return false;
            }
            self.repeat.set_different();
        } else {
            // As a draw that is made does.
            let pipeline = &self.state.regs.internal.pipeline;
            self.processor.delay.add_vertices(pipeline.num_vertices(), pipeline.triangle_topology());
            let first = self.overwritten(indexed);
            let (draw, repeat) = self.draw_to_repeat(indexed);
            repeat.compare(draw, first);
        }
        self.stop |= self.repeat.check() == Check::Different;
        true
    }
    fn record_draw(&mut self, indexed: bool) {
        if !self.repeat.accepts(&self.state.regs.internal, self.processor.assembler.is_empty()) {
            return;
        }
        let first = self.overwritten(indexed);
        if !self.repeat.accepts_target(self.memory, &self.state.regs.internal, first) {
            return;
        }
        let due = self.repeat.due();
        if due != Due::Nothing {
            // The draws that wait belong to the picture.
            self.flush_software_batch();
        }
        match due {
            Due::Nothing => {}
            Due::Verify => self.repeat.verify(self.state, self.cx.rasterizer),
            Due::Keep => self.repeat.keep_prefix(Surroundings {
                memory: self.memory,
                pica: self.state,
                geometry: &self.processor.geometry,
                assembler_empty: self.processor.assembler.is_empty(),
                rasterizer: self.cx.rasterizer,
            }),
        }
        let (draw, repeat) = self.draw_to_repeat(indexed);
        repeat.add(draw);
    }
    fn draw_to_repeat(&mut self, indexed: bool) -> (Draw<'_>, &mut crate::list_repeat::ListRepeat) {
        let processor = &mut *self.processor;
        let draw = Draw {
            memory: self.memory,
            pica: self.state,
            programs: &mut processor.programs,
            geometry: &processor.geometry,
            indexed,
        };
        (draw, self.repeat)
    }
    /// Only of the first draw of a list. Its vertices may be shaded for it.
    fn overwritten(&mut self, indexed: bool) -> Overwritten {
        if !self.repeat.is_first() {
            return Overwritten::default();
        }
        let processor = &mut *self.processor;
        let mut facts = facts(
            self.memory,
            self.state,
            &mut *processor.engine,
            &mut processor.caches,
            &mut processor.programs,
            indexed,
            None,
        );
        let covers = facts.covers_viewport_exactly();
        let may_colour = facts.may_overwrite_colour();
        Overwritten { may_colour, colour: may_colour && covers, depth: facts.may_overwrite_depth() && covers }
    }
}
