// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-work-rules`: Work rules that leave out repeated eye passes and second scene passes.
//!
//! What the eye rules keep of a draw to recognize it again, and of the screens to know whose image a transfer takes.

use cal3ds_api::PAddr;
use cal3ds_pica::facts::{DrawFacts, UniformSet};
use cal3ds_pica::regs::{ColorFormat, FramebufferConfig, RegsInternal};
use cal3ds_pica::shader::FloatUniforms;
use std::fmt::Write;
use std::ops::{Deref, DerefMut, Range};

/// Two draws whose uniforms differ by no more than this share of their matrix make the same image: a millionth of a
/// matrix that puts a vertex on a screen of a few thousand pixels moves it by a thousandth of a pixel. (Mario Kart 7
/// draws one quad of its right eye with terms of 0.0001 of its matrix at the other sign, a shift of 1.4e-7; the other
/// 230 draws are the left eye's bit for bit.)
pub(crate) const MAX_SAME_SHIFT: f32 = 1e-6;

// `f32::min` and `max` drop a NaN. These hand on one in the first place, as `std::min` and `std::max` do.
pub(crate) fn min(a: f32, b: f32) -> f32 {
    if b < a { b } else { a }
}
pub(crate) fn max(a: f32, b: f32) -> f32 {
    if a < b { b } else { a }
}

/// A draw to compare a later one against: the hash over its registers and vertex shader, and the float uniforms as they
/// were.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DrawRecord {
    pub state_hash: u64,
    /// Compared by what the fragments of a clear go by. Its uniforms are not kept.
    pub clear: bool,
    /// What its vertex shader put out, where whoever keeps the record asked for it.
    pub output_hash: Option<u64>,
    pub colour: PAddr,
    pub depth: PAddr,
    pub uniforms_read: UniformSet,
    /// The bits of the floats.
    pub uniforms: Vec<[u32; 4]>,
}
impl DrawRecord {
    /// All there is to know of a draw. The rules use `set`, which asks for no more than they need.
    pub fn of(facts: &mut dyn DrawFacts) -> Self {
        let target = facts.regs().framebuffer.framebuffer();
        let mut record = Self {
            colour: target.color_buffer_physical_address(),
            depth: target.depth_buffer_physical_address(),
            ..Self::default()
        };
        let state_hash = facts.state_hash(false);
        record.set(facts, state_hash, false);
        record.output_hash = facts.output_hash();
        record.uniforms_read = facts.uniforms_read();
        record
    }
    /// The same draw but for the values of its uniforms. By how much those differ is for the caller to judge.
    pub fn is_other_eye_of(&self, other: &Self) -> bool {
        (self.state_hash, self.clear) == (other.state_hash, other.clear)
    }

    pub(crate) fn set(&mut self, facts: &dyn DrawFacts, state_hash: u64, clear: bool) {
        self.state_hash = state_hash;
        self.clear = clear;
        self.output_hash = None;
        self.uniforms.clear();
        if clear {
            self.uniforms.resize(facts.uniforms().len(), [0; 4]);
        } else {
            self.uniforms.extend_from_slice(bits_of(facts.uniforms()));
        }
    }

    /// Compares only the uniforms the program reads: the others hold what earlier draws left there. Gives up, with what
    /// it found so far, once more than `give_up_after` differ or one differs by more than `give_up_above`.
    pub(crate) fn compare_uniforms(
        &self,
        facts: &mut dyn DrawFacts,
        give_up_after: u32,
        give_up_above: f32,
    ) -> UniformDifference {
        let mut found = UniformDifference::default();
        if bits_of(facts.uniforms()) == self.uniforms {
            return found;
        }
        let zero_sign = facts.uniforms_zero_sign();
        for (i, was, is) in self.changed_uniforms(facts) {
            // Other bytes and the same numbers: a zero with the other sign (a game works out the same matrix twice, for
            // each eye, and a product that comes to nothing has the sign of what it was multiplied by). No difference
            // unless the shader takes a reciprocal.
            if !is_in(&zero_sign, i) && is == was {
                continue;
            }
            if found.differing == 0 {
                (found.first, found.was, found.is) = (i, was, is);
            }
            found.differing += 1;
            let around = &self.uniforms[i.saturating_sub(3)..(i + 4).min(self.uniforms.len())];
            let scale = around.iter().flatten().fold(1e-4, |scale, &value| max(scale, f32::from_bits(value).abs()));
            // Also taken as too large: a value that is not a number. (The C++ means to do that and misses one behind the
            // first part of the uniform, which its `std::max` drops: the draw would be left out as no different.)
            let shift = if was.iter().chain(&is).any(|value| value.is_nan()) {
                f32::INFINITY
            } else {
                [0, 1, 2, 3].map(|part| (is[part] - was[part]).abs()).into_iter().reduce(max).unwrap() / scale
            };
            #[allow(clippy::neg_cmp_op_on_partial_ord)]
            if !(shift <= found.largest_shift) {
                found.largest_shift = if shift <= f32::MAX { shift } else { f32::INFINITY };
            }
            #[allow(clippy::neg_cmp_op_on_partial_ord)]
            if found.differing > give_up_after || !(shift <= give_up_above) {
                break;
            }
        }
        found
    }

    /// The uniforms the program reads of which any bit is another: which, what it held on record and what it holds now.
    pub(crate) fn changed_uniforms<'a>(
        &'a self,
        facts: &'a mut dyn DrawFacts,
    ) -> impl Iterator<Item = (usize, [f32; 4], [f32; 4])> + 'a {
        let read = facts.uniforms_read();
        let both = self.uniforms.iter().zip(bits_of(facts.uniforms())).enumerate();
        both.filter(move |(i, (was, is))| is_in(&read, *i) && was != is)
            .map(|(i, (was, is))| (i, was.map(f32::from_bits), is.map(f32::from_bits)))
    }

    /// For a draw with the registers and the shader of this one: how its uniforms differ, if that can show.
    ///
    /// A draw that was given other uniforms may put out the same for all that. The first draw of a run does: its shader
    /// reads uniforms the game does not set for it, and they hold what the draw before left, which is another draw
    /// before each of the two runs (New Super Mario Bros. 2: the bottom screen's last draw before the first run, the
    /// scene's last before the second).
    pub(crate) fn visible_difference(&self, facts: &mut dyn DrawFacts) -> Option<UniformDifference> {
        let found = self.compare_uniforms(facts, 96, MAX_SAME_SHIFT);
        let same = found.differing == 0
            || found.largest_shift <= MAX_SAME_SHIFT
            || self.output_hash.is_some() && facts.output_hash() == self.output_hash;
        (!same).then_some(found)
    }
}
fn bits_of(uniforms: &FloatUniforms) -> &[[u32; 4]] {
    bytemuck::cast_slice(uniforms)
}
fn is_in(set: &UniformSet, uniform: usize) -> bool {
    set[uniform / 64] >> (uniform % 64) & 1 != 0
}

/// How the float uniforms the shader of a draw reads differ from those on record.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct UniformDifference {
    pub differing: u32,
    /// The largest difference, as a share of the largest value in the registers around the uniform (the rows of its
    /// matrix). Infinite for one that is not a number.
    pub largest_shift: f32,
    /// The first that differs, what it held on record and what it holds now.
    pub first: usize,
    pub was: [f32; 4],
    pub is: [f32; 4],
}
impl std::fmt::Display for UniformDifference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { differing, largest_shift, first, was, is } = self;
        write!(
            f,
            "{differing} float uniforms its shader reads differ, the first is {first}: {was:?} in the first run, \
             {is:?} now, a shift of {largest_shift:.2e} of its matrix"
        )
    }
}

/// For the log: the registers a draw goes by.
pub(crate) fn keep_state_registers(facts: &dyn DrawFacts, kept: &mut Vec<u32>) {
    kept.clear();
    let words = facts.regs().words();
    facts.for_state_registers(false, &mut |from, to| kept.extend(&words[from as usize..to as usize]));
}
/// For the log: which of them another draw has differently.
pub(crate) fn differing_registers(facts: &dyn DrawFacts, kept: &[u32]) -> String {
    let mut text = String::from("registers or the vertex shader differ");
    let words = facts.regs().words();
    let (mut place, mut found) = (0, 0);
    facts.for_state_registers(false, &mut |from, to| {
        for id in from..to {
            let (was, is) = (kept.get(place), words[id as usize]);
            place += 1;
            if let Some(&was) = was
                && was != is
                && found < 4
            {
                let before = if found == 0 { ":" } else { "," };
                let _ = write!(text, "{before} register {id:03X} was {was:08X} and is {is:08X}");
                found += 1;
            }
        }
    });
    if place != kept.len() {
        text += ": not the same registers are gone by (a texture unit or the lights on or off)";
    } else if found == 0 {
        text += ": no register, so the vertex shader's program or its operand table";
    }
    text
}

/// A list that keeps what its elements own when it is emptied: each frame fills it with about as much again.
#[derive(Debug, Default)]
pub(crate) struct Reused<T> {
    items: Vec<T>,
    len: usize,
}
impl<T: Default> Reused<T> {
    /// The new element still holds what an earlier one left in it.
    pub fn push(&mut self) -> &mut T {
        if self.len == self.items.len() {
            self.items.push(T::default());
        }
        self.len += 1;
        &mut self.items[self.len - 1]
    }
    pub fn clear(&mut self) {
        self.len = 0;
    }
}
impl<T> Deref for Reused<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.items[..self.len]
    }
}
impl<T> DerefMut for Reused<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        &mut self.items[..self.len]
    }
}

pub(crate) fn overlap(a: &Range<PAddr>, b: &Range<PAddr>) -> bool {
    a.start < b.end && b.start < a.end
}
/// The memory of the colour buffer a draw goes to. The C++ ends the program at a format that does not exist. Here it
/// counts as the largest one.
pub(crate) fn colour_buffer(regs: &RegsInternal) -> Range<PAddr> {
    let target = regs.framebuffer.framebuffer();
    let format = target.color_format();
    let bytes = if format.0 <= ColorFormat::RGBA4.0 { format.bytes_per_pixel() } else { 4 };
    let start = target.color_buffer_physical_address();
    start..start.offset(target.width() * target.height() * bytes)
}

/// Buffers of the left and the right eye that are on display now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EyeBuffers {
    pub left: PAddr,
    /// Null if the game gives none.
    pub right: PAddr,
    pub len: u32,
}
impl EyeBuffers {
    /// `None` if the screen shows nothing. The rules do not go by this but by [`ShownBuffers`]: a game goes through two
    /// or three buffers in turn.
    pub fn of(screen: &FramebufferConfig) -> Option<Self> {
        let (left, right) = if screen.second_fb_active() {
            (screen.address_left2(), screen.address_right2())
        } else {
            (screen.address_left1(), screen.address_right1())
        };
        (!left.is_null()).then(|| Self { left, right, len: screen.stride().wrapping_mul(screen.height()) })
    }
}

/// The last eight different addresses.
#[derive(Debug, Default)]
pub(crate) struct Addresses {
    places: [PAddr; 8],
    next: usize,
}
impl Addresses {
    fn remember(&mut self, address: PAddr) {
        if !address.is_null() && !self.places.contains(&address) {
            self.places[self.next] = address;
            self.next = (self.next + 1) % self.places.len();
        }
    }
    /// Whether memory holds where a buffer begins. (A buffer an eye is shown need not begin where a transfer to it
    /// writes: New Super Mario Bros. 2 has the screen read from sixteen rows into what its transfers fill.)
    fn any_begins_in(&self, memory: &Range<PAddr>) -> bool {
        !memory.start.is_null() && self.places.iter().any(|address| !address.is_null() && memory.contains(address))
    }
}
impl std::fmt::Display for Addresses {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.places[0].is_null() {
            return f.write_str(" none");
        }
        self.places.iter().filter(|address| !address.is_null()).try_for_each(|address| write!(f, " {:08X}", address.0))
    }
}
/// The buffers the top screen showed to the left eye lately, and those it showed to the right eye that were not also the
/// left eye's.
#[derive(Debug, Default)]
pub(crate) struct ShownBuffers {
    pub left: Addresses,
    pub right: Addresses,
}
impl ShownBuffers {
    /// The game swapped the buffers of the top screen.
    pub fn remember(&mut self, top_screen: &FramebufferConfig) {
        self.left.remember(top_screen.address_left1());
        self.left.remember(top_screen.address_left2());
        for address in [top_screen.address_right1(), top_screen.address_right2()] {
            if !self.left.places.contains(&address) {
                self.right.remember(address);
            }
        }
    }
    pub fn is_left(&self, memory: &Range<PAddr>) -> bool {
        self.left.any_begins_in(memory)
    }
    pub fn is_right(&self, memory: &Range<PAddr>) -> bool {
        !self.is_left(memory) && self.right.any_begins_in(memory)
    }
}
