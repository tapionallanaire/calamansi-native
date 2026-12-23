// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-fs-spirv`: the six stages of the texture combiner.
//!
//! Where an input is known to be zero or one, an operation may come down to passing another input on as it is: games blend
//! by the colour of lighting that is off, add a highlight that is not there. What is passed on needs no arithmetic and, if
//! it was rounded, no rounding after it. That is exact: x * 1, x + 0 and a blend by a factor of 0 or 1 give x itself.

use super::interface::member;
use super::lighting::Lights;
use super::module::{Known, Ty, V};
use super::{Generator, round_to_bytes};
use crate::regs::{AlphaModifier, ColorModifier, TevOperation, TevSource, TevStageConfig};

/// What a stage can take.
struct Sources<'m> {
    primary: V<'m>,
    lights: Lights<'m>,
    /// The combiner buffer.
    buffer: V<'m>,
    /// The result of the stage before.
    previous: V<'m>,
}

/// Whether a stage does nothing, so that it needs no code.
fn passes_through(stage: &TevStageConfig) -> bool {
    stage.color_op() == TevOperation::REPLACE
        && stage.alpha_op() == TevOperation::REPLACE
        && stage.color_source1() == TevSource::PREVIOUS
        && stage.alpha_source1() == TevSource::PREVIOUS
        && stage.color_modifier1() == ColorModifier::SOURCE_COLOR
        && stage.alpha_modifier1() == AlphaModifier::SOURCE_ALPHA
        && stage.color_multiplier() == 1
        && stage.alpha_multiplier() == 1
}

impl<'m> Generator<'m, '_> {
    /// The colour that comes out of the last stage.
    pub fn combiners(&self, lights: Lights<'m>) -> V<'m> {
        let m = self.m;
        let zero = m.vec([0.0; 4]).noted(Known::Zero);
        let primary = round_to_bytes(self.io.primary_color.load());
        let mut sources = Sources { primary, lights, buffer: zero, previous: zero };
        // The two colours that the game sets, this one and the constant of each stage, are handed over as the floats that
        // the rounding gives for their bytes: the byte times 1/255, not the byte divided by 255.
        let mut next_buffer = self.uniform(member::COMBINER_BUFFER_COLOR).noted(Known::Rounded);

        let texture = &self.config.texture;
        for index in 0..6 {
            let stage = texture.stage(index);
            if !passes_through(&stage) {
                sources.previous = self.stage(index, &stage, &sources);
            }
            // What a stage writes to the buffer is there from the second stage after it on.
            sources.buffer = next_buffer;
            if texture.stage_updates_color(index) {
                next_buffer = sources.previous.shuffle(next_buffer, &[0, 1, 2, 7]);
            }
            if texture.stage_updates_alpha(index) {
                next_buffer = next_buffer.shuffle(sources.previous, &[0, 1, 2, 7]);
            }
        }
        sources.previous
    }

    fn stage(&self, index: usize, stage: &TevStageConfig, sources: &Sources<'m>) -> V<'m> {
        // The first stage has no previous one: its third source takes the place.
        let source = |own: TevSource, third: TevSource| {
            self.source(if index == 0 && own == TevSource::PREVIOUS { third } else { own }, index, sources)
        };
        let third = stage.color_source3();
        let inputs = [
            self.color_modifier(stage.color_modifier1(), source(stage.color_source1(), third)),
            self.color_modifier(stage.color_modifier2(), source(stage.color_source2(), third)),
            self.color_modifier(stage.color_modifier3(), source(third, third)),
        ];
        // The output of each stage is rounded, to maintain the 8 bits of precision of the PICA.
        let color = round_to_bytes(self.combine_color(stage.color_op(), inputs));
        let alpha = if stage.color_op() == TevOperation::DOT3_RGBA {
            // The result is also placed to the alpha component.
            color.at(0)
        } else {
            let third = stage.alpha_source3();
            let inputs = [
                self.alpha_modifier(stage.alpha_modifier1(), source(stage.alpha_source1(), third)),
                self.alpha_modifier(stage.alpha_modifier2(), source(stage.alpha_source2(), third)),
                self.alpha_modifier(stage.alpha_modifier3(), source(third, third)),
            ];
            round_to_bytes(self.combine(stage.alpha_op(), inputs, Ty::F32))
        };
        // The multipliers are 1, 2 and 4: a rounded value times one of them, clamped, is the rounded value of the product.
        // So what a stage puts out is always rounded.
        let color = (color * stage.color_multiplier() as f32).clamp(0.0, 1.0);
        let alpha = (alpha * stage.alpha_multiplier() as f32).clamp(0.0, 1.0);
        self.m.construct(&[color, alpha]).noted(Known::Rounded)
    }

    fn source(&self, source: TevSource, index: usize, sources: &Sources<'m>) -> V<'m> {
        match source {
            TevSource::PRIMARY_COLOR => sources.primary,
            TevSource::PRIMARY_FRAGMENT_COLOR => sources.lights.primary,
            TevSource::SECONDARY_FRAGMENT_COLOR => sources.lights.secondary,
            TevSource::TEXTURE0 => self.sample_unit(0),
            TevSource::TEXTURE1 => self.sample_unit(1),
            TevSource::TEXTURE2 => self.sample_unit(2),
            TevSource::TEXTURE3 => self.sample_unit(3),
            TevSource::PREVIOUS_BUFFER => sources.buffer,
            TevSource::CONSTANT => self.uniform_at(member::CONST_COLOR, index).noted(Known::Rounded),
            TevSource::PREVIOUS => sources.previous,
            other => {
                log::error!(target: "Render", "Unknown source op {other:?}");
                self.m.vec([0.0; 4]).noted(Known::Zero)
            }
        }
    }
    pub fn sample_unit(&self, unit: usize) -> V<'m> {
        self.m.call(self.units[unit], Ty::VEC4)
    }

    /// One minus zero and one minus one take no instruction, and are known in turn.
    fn one_minus(&self, value: V<'m>, ty: Ty) -> V<'m> {
        match value.known {
            Known::Zero => self.m.filled(ty, 1.0).noted(Known::One),
            Known::One => self.m.filled(ty, 0.0).noted(Known::Zero),
            _ => 1.0 - value,
        }
    }
    fn color_modifier(&self, modifier: ColorModifier, source: V<'m>) -> V<'m> {
        let not = |value| self.one_minus(value, Ty::VEC3);
        match modifier {
            ColorModifier::SOURCE_COLOR => source.rgb(),
            ColorModifier::ONE_MINUS_SOURCE_COLOR => not(source.rgb()),
            ColorModifier::SOURCE_RED => source.swizzle(&[0; 3]),
            ColorModifier::ONE_MINUS_SOURCE_RED => not(source.swizzle(&[0; 3])),
            ColorModifier::SOURCE_GREEN => source.swizzle(&[1; 3]),
            ColorModifier::ONE_MINUS_SOURCE_GREEN => not(source.swizzle(&[1; 3])),
            ColorModifier::SOURCE_BLUE => source.swizzle(&[2; 3]),
            ColorModifier::ONE_MINUS_SOURCE_BLUE => not(source.swizzle(&[2; 3])),
            ColorModifier::SOURCE_ALPHA => source.swizzle(&[3; 3]),
            ColorModifier::ONE_MINUS_SOURCE_ALPHA => not(source.swizzle(&[3; 3])),
            other => {
                log::error!(target: "Render", "Unknown color modifier op {other:?}");
                self.m.vec([1.0; 3]).noted(Known::One)
            }
        }
    }
    fn alpha_modifier(&self, modifier: AlphaModifier, source: V<'m>) -> V<'m> {
        let not = |value| self.one_minus(value, Ty::F32);
        match modifier {
            AlphaModifier::SOURCE_ALPHA => source.at(3),
            AlphaModifier::ONE_MINUS_SOURCE_ALPHA => not(source.at(3)),
            AlphaModifier::SOURCE_RED => source.at(0),
            AlphaModifier::ONE_MINUS_SOURCE_RED => not(source.at(0)),
            AlphaModifier::SOURCE_GREEN => source.at(1),
            AlphaModifier::ONE_MINUS_SOURCE_GREEN => not(source.at(1)),
            AlphaModifier::SOURCE_BLUE => source.at(2),
            // `ONE_MINUS_SOURCE_BLUE`. The field has no other values.
            _ => not(source.at(2)),
        }
    }

    fn combine_color(&self, op: TevOperation, inputs: [V<'m>; 3]) -> V<'m> {
        if !matches!(op, TevOperation::DOT3_RGB | TevOperation::DOT3_RGBA) {
            return self.combine(op, inputs, Ty::VEC3);
        }
        let product = (inputs[0] - 0.5).dot(inputs[1] - 0.5) * 4.0;
        product.repeat(3).saturate()
    }
    /// For the colour or for alpha: the type says which. Clamped to 0 to 1. The products over the colour channels exist
    /// for colours only.
    fn combine(&self, op: TevOperation, [a, b, c]: [V<'m>; 3], ty: Ty) -> V<'m> {
        use Known::{One, Zero};
        let zero = || self.m.filled(ty, 0.0);
        let result = match op {
            TevOperation::REPLACE => a,
            TevOperation::MODULATE => match (a.known, b.known) {
                (Zero, _) | (_, Zero) => zero().noted(Zero),
                (_, One) => a,
                (One, _) => b,
                _ => a * b,
            },
            TevOperation::ADD => match (a.known, b.known) {
                (_, Zero) => a,
                (Zero, _) => b,
                _ => a + b,
            },
            TevOperation::ADD_SIGNED => self.add_signed(a, b),
            TevOperation::LERP => match c.known {
                Zero => b,
                One => a,
                _ => b.mix(a, c),
            },
            TevOperation::SUBTRACT if b.known == Zero => a,
            TevOperation::SUBTRACT => a - b,
            TevOperation::MULTIPLY_THEN_ADD if a.known == Zero || b.known == Zero => c,
            TevOperation::MULTIPLY_THEN_ADD => a.mul_add(b, c),
            TevOperation::ADD_THEN_MULTIPLY if c.known == Zero => zero().noted(Zero),
            TevOperation::ADD_THEN_MULTIPLY => (a + b).min(1.0) * c,
            other => {
                log::error!(target: "Render", "Unknown combiner operation: {other:?}");
                zero()
            }
        };
        result.saturate()
    }
    /// The sum of two values less a half. Of two bytes that is always halfway between two bytes: where only half precision
    /// is kept, it is worked out in whole numbers, which are exact.
    fn add_signed(&self, a: V<'m>, b: V<'m>) -> V<'m> {
        if !(self.half_combiners && a.is_rounded() && b.is_rounded()) {
            return a + b - 0.5;
        }
        let whole = |value: V<'m>| (value * 255.0).round();
        let sum = whole(a) + whole(b) - 127.5;
        (sum.round() * (1.0 / 255.0)).noted(Known::Rounded)
    }
}
