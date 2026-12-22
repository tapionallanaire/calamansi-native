// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-glsl-gen`: a game's vertex program in GLSL.
//!
//! Each piece of the program becomes a function that returns whether the program has ended.

use super::control_flow::{
    Blocks, Exit, Failure, KnownBools, PROGRAM_END, Piece, Program, Range, Result, Stretch, blocks, source_count,
};
use super::put;
use crate::shader::ShaderSetup;
use crate::shader::bytecode::{ConditionOp, Instruction, Op, Operands, Swizzle};
use crate::shader_gen::VsConfig;

/// A product in which 0 times infinity is 0, as on the PICA. Not a number stays so if an operand was that already.
const SANITIZE_MUL: &str = "\
vec4 sanitize_mul(vec4 lhs, vec4 rhs) {
    vec4 product = lhs * rhs;
    return mix(product, mix(mix(vec4(0.0), product, isnan(rhs)), product, isnan(lhs)), isnan(product));
}

";
/// Behind the 96 uniforms the one after them, which holds ones: one instruction, where a comparison and a choice for
/// each component were six.
const RELATIVE: &str = "\
vec4 get_offset_register(int base_index, int offset) {
    int fixed_offset = offset >= -128 && offset <= 127 ? offset : 0;
    uint index = uint((base_index + fixed_offset) & 0x7F);
    return uniforms.f[min(index, 96u)];
}

";

/// The functions, `exec_shader` among them, and the input registers they name.
///
/// `accurate` is about results that are no numbers: as on the PICA, or just kept away.
pub fn translate(setup: &ShaderSetup, config: &VsConfig, accurate: bool) -> Result<(String, u16)> {
    let bools = KnownBools { mask: config.bool_mask, values: config.bool_values };
    let program = Program::new(setup, config.entry, bools)?;
    let mut out = String::new();
    if accurate {
        out += SANITIZE_MUL;
    }
    out += RELATIVE;
    out += "bvec2 conditional_code = bvec2(false);\nivec3 address_registers = ivec3(0);\n";
    if program.nested_loops {
        out += "uint loop_depth = 0u;\n";
    }
    for n in 0..16 {
        put!(out, "vec4 reg_tmp{n} = vec4(0.0, 0.0, 0.0, 1.0);\n");
    }
    out.push('\n');
    for &piece in program.pieces.keys() {
        put!(out, "bool {}();\n", name(piece));
    }
    out.push('\n');

    let mut writer = Writer { program: &program, setup, config, accurate, inputs: 0, out, indent: 1 };
    writer.out += "bool exec_shader() {\n";
    writer.run((config.entry, PROGRAM_END))?;
    writer.out += "}\n\n";
    for (&range, piece) in &program.pieces {
        writer.function(range, piece)?;
    }
    Ok((writer.out, writer.inputs))
}
fn name((begin, end): Range) -> String {
    format!("sub_{begin}_{end}")
}

/// How the function being written carries out jumps.
enum Jumps {
    /// All of them go forward, which is what programs have, as their loops are `loop` instructions. The stretches
    /// follow one another, each run if `jmp_to` is not past its label, and what follows a jump in its stretch is run
    /// only if the jump was not taken. That needs no loop and no switch, which the host's compiler could not take
    /// apart again: a program for skinned models got 10 to 30% longer by them.
    Forward {
        /// The stretch being written.
        stretch: u32,
        /// How many "if the jump was not taken" blocks are open in it.
        open: usize,
    },
    /// The stretches are the cases of a switch inside of a loop, and a jump goes round the loop.
    Any,
}

struct Writer<'a> {
    program: &'a Program<'a>,
    setup: &'a ShaderSetup,
    config: &'a VsConfig,
    accurate: bool,
    /// Input registers that came up.
    inputs: u16,
    out: String,
    indent: usize,
}
/// Writes one line.
macro_rules! line {
    ($writer:expr, $($text:tt)*) => {{
        let indent = 4 * $writer.indent;
        put!($writer.out, "{:indent$}{}\n", "", format_args!($($text)*));
    }};
}

impl Writer<'_> {
    // Functions.

    fn function(&mut self, range: Range, piece: &Piece) -> Result<()> {
        put!(self.out, "bool {}() {{\n", name(range));
        let stretches = piece.stretches(range.1);
        if !piece.jumps {
            // Without jumps there is one stretch, and nothing asks how they are carried out.
            if self.stretch(stretches[0], &mut Jumps::Any)? != PROGRAM_END {
                line!(self, "return false;");
            }
        } else {
            line!(self, "uint jmp_to = {}u;", range.0);
            if piece.forward {
                self.forward_stretches(&stretches)?;
            } else {
                self.any_stretches(&stretches)?;
            }
            line!(self, "return false;");
        }
        self.out += "}\n\n";
        Ok(())
    }
    fn forward_stretches(&mut self, stretches: &[Stretch]) -> Result<()> {
        for stretch in stretches {
            let label = stretch.begin;
            self.open(format_args!("if (jmp_to <= {label}u) {{"));
            line!(self, "jmp_to = {label}u;");
            let mut jumps = Jumps::Forward { stretch: label, open: 0 };
            self.labelled(*stretch, &mut jumps)?;
            let Jumps::Forward { open, .. } = jumps else { unreachable!() };
            for _ in 0..=open {
                self.close();
            }
        }
        Ok(())
    }
    fn any_stretches(&mut self, stretches: &[Stretch]) -> Result<()> {
        self.open(format_args!("while (true) {{"));
        line!(self, "switch (jmp_to) {{");
        for stretch in stretches {
            self.open(format_args!("case {}u: {{", stretch.begin));
            self.labelled(*stretch, &mut Jumps::Any)?;
            self.close();
        }
        line!(self, "default: return false;");
        line!(self, "}}");
        self.close();
        Ok(())
    }
    fn labelled(&mut self, stretch: Stretch, jumps: &mut Jumps) -> Result<()> {
        let end = self.stretch(stretch, jumps)?;
        if end == PROGRAM_END {
        } else if end > stretch.end {
            // This happens only when there is a label inside of an `if` or a loop.
            self.jump(end, jumps);
        } else if stretch.returns {
            line!(self, "return false;");
        }
        Ok(())
    }
    /// Returns where it is left: behind its end if there is a label inside of an `if` or a loop.
    fn stretch(&mut self, stretch: Stretch, jumps: &mut Jumps) -> Result<u32> {
        let mut at = stretch.begin;
        while at < stretch.end {
            at = self.instruction(at, jumps)?;
        }
        Ok(at)
    }
    fn open(&mut self, head: std::fmt::Arguments) {
        line!(self, "{head}");
        self.indent += 1;
    }
    fn close(&mut self) {
        self.indent -= 1;
        line!(self, "}}");
    }

    // Control flow. Each of these returns where it goes on, `PROGRAM_END` if nowhere.

    fn instruction(&mut self, at: u32, jumps: &mut Jumps) -> Result<u32> {
        let instruction = self.program.instruction(at)?;
        let op = instruction.op();
        line!(self, "// {at}: {op:?}");
        if let Some(operands) = instruction.operands() {
            self.arithmetic(instruction, operands)?;
            return Ok(at + 1);
        }
        let taken = self.program.bools.taken(instruction);
        let Blocks { first, second, next } = blocks(at, instruction)?;
        match op {
            Op::End => {
                line!(self, "return true;");
                return Ok(PROGRAM_END);
            }
            Op::Nop => {}
            Op::Emit | Op::SetEmit => {
                log::error!(target: "HW.GPU", "Geometry shader operation detected in vertex shader");
            }
            Op::JmpC | Op::JmpU => match taken {
                Some(false) => {}
                Some(true) => {
                    // Nothing that follows runs, up to the next label.
                    self.jump(instruction.target(), jumps);
                    return Ok(PROGRAM_END);
                }
                None => self.jump_if(instruction, jumps),
            },
            Op::Loop => return self.repeat(at, instruction, first, next),
            Op::Call | Op::CallC | Op::CallU | Op::IfC | Op::IfU => {
                let second = (second.0 != second.1).then_some(second);
                let ends = match taken {
                    None => self.choose(instruction, first, second)?,
                    Some(taken) => match if taken { Some(first) } else { second } {
                        Some(range) => {
                            self.open(format_args!("{{"));
                            let ends = self.run(range)?;
                            self.close();
                            ends
                        }
                        None => false,
                    },
                };
                if ends {
                    return Ok(PROGRAM_END);
                }
            }
            _ => return Err(Failure("unhandled instruction")),
        }
        Ok(next)
    }
    fn jump(&mut self, to: u32, jumps: &Jumps) {
        match jumps {
            Jumps::Forward { .. } => line!(self, "jmp_to = {to}u;"),
            Jumps::Any => line!(self, "{{ jmp_to = {to}u; break; }}"),
        }
    }
    fn jump_if(&mut self, instruction: Instruction, jumps: &mut Jumps) {
        self.open(format_args!("if ({}) {{", condition(instruction)));
        self.jump(instruction.target(), jumps);
        self.close();
        if let Jumps::Forward { stretch, open } = jumps {
            self.open(format_args!("if (jmp_to == {stretch}u) {{"));
            *open += 1;
        }
    }
    /// Returns whether the program always ends in it.
    fn choose(&mut self, instruction: Instruction, first: Range, second: Option<Range>) -> Result<bool> {
        self.open(format_args!("if ({}) {{", condition(instruction)));
        let mut ends = self.run(first)?;
        if let Some(second) = second {
            self.indent -= 1;
            self.open(format_args!("}} else {{"));
            ends &= self.run(second)?;
        } else {
            ends = false;
        }
        self.close();
        Ok(ends)
    }
    /// Runs a piece, and ends the program if that did. Returns whether it always does.
    fn run(&mut self, range: Range) -> Result<bool> {
        let exit = self.program.piece(range)?.exit;
        let name = name(range);
        match exit {
            Exit::AlwaysEnd => {
                line!(self, "{name}();");
                line!(self, "return true;");
            }
            Exit::Conditional => line!(self, "if ({name}()) {{ return true; }}"),
            _ => line!(self, "{name}();"),
        }
        Ok(exit == Exit::AlwaysEnd)
    }
    /// x of the uniform is how often the body runs again, y the start of the loop counter, and z what is added to it.
    fn repeat(&mut self, at: u32, instruction: Instruction, body: Range, next: u32) -> Result<u32> {
        let uniform = format!("uniforms.i[{}]", instruction.int_uniform());
        let nested = self.program.nested_loops;
        if nested {
            line!(self, "int outer{at} = address_registers.z;");
            line!(self, "++loop_depth;");
        }
        line!(self, "address_registers.z = int({uniform}.y);");
        self.open(format_args!(
            "for (uint loop{at} = 0u; loop{at} <= {uniform}.x; address_registers.z += int({uniform}.z), ++loop{at}) {{"
        ));
        let ends = self.run(body)?;
        self.close();
        if nested && !ends {
            // A surrounding loop gets its counter back. The C++ leaves it with that of the inner loop, so its picture
            // depends on where a vertex is shaded.
            line!(self, "if (--loop_depth != 0u) {{ address_registers.z = outer{at}; }}");
        }
        Ok(if ends { PROGRAM_END } else { next })
    }

    // Arithmetic.

    /// Operand `n` as the instruction sees it, with all four components.
    fn source(&mut self, operands: &Operands, swizzle: Swizzle, n: usize) -> String {
        let register = operands.sources[n];
        let sign = if swizzle.negates(n) { "-" } else { "" };
        let name = match register {
            0..0x10 => {
                self.inputs |= 1 << register;
                format!("vs_in_reg{register}")
            }
            0x10..0x20 => format!("reg_tmp{}", register - 0x10),
            _ if n == operands.wide && operands.address != 0 => {
                let offset = ["x", "y", "z"][operands.address - 1];
                format!("get_offset_register({}, address_registers.{offset})", register - 0x20)
            }
            _ => format!("uniforms.f[{}]", register - 0x20),
        };
        let selector: String = (0..4).map(|component| XYZW[swizzle.selector(n, component)]).collect();
        format!("{sign}{name}.{selector}")
    }
    /// `None` for an output that nothing reads.
    fn dest(&self, operands: &Operands) -> Option<String> {
        match operands.dest {
            register @ 0..0x10 => {
                let output = self.config.output_map[register];
                (output < self.config.outputs).then(|| format!("vs_out_attr{output}"))
            }
            register => Some(format!("reg_tmp{}", register - 0x10)),
        }
    }
    fn arithmetic(&mut self, instruction: Instruction, operands: Operands) -> Result<()> {
        let op = instruction.op();
        source_count(op)?;
        let swizzle = Swizzle(self.setup.swizzles[operands.descriptor]);
        // As in the C++, an operand counts as used even if the operation has fewer.
        let a = self.source(&operands, swizzle, 0);
        let b = self.source(&operands, swizzle, 1);
        let product = if self.accurate { format!("sanitize_mul({a}, {b})") } else { format!("{a} * {b}") };

        let vector = |value| Value { text: value, is_scalar: false };
        let scalar = |value| Value { text: value, is_scalar: true };
        let mut guard = None;
        let value = match op {
            Op::Add => vector(format!("{a} + {b}")),
            Op::Mul => vector(product),
            Op::Mad | Op::MadI => vector(format!("{product} + {}", self.source(&operands, swizzle, 2))),
            Op::Flr => vector(format!("floor({a})")),
            Op::Max if self.accurate => vector(format!("mix({b}, {a}, greaterThan({a}, {b}))")),
            Op::Max => vector(format!("max({a}, {b})")),
            Op::Min if self.accurate => vector(format!("mix({b}, {a}, lessThan({a}, {b}))")),
            Op::Min => vector(format!("min({a}, {b})")),
            Op::Mov => vector(a),
            Op::Sge | Op::SgeI => vector(format!("vec4(greaterThanEqual({a}, {b}))")),
            Op::Slt | Op::SltI => vector(format!("vec4(lessThan({a}, {b}))")),

            Op::Dp3 if self.accurate => scalar(format!("dot(vec3(sanitize_mul({a}, {b})), vec3(1.0))")),
            Op::Dp3 => scalar(format!("dot(vec3({a}), vec3({b}))")),
            Op::Dp4 | Op::Dph | Op::DphI => {
                // The homogeneous dot product takes its first operand as (x, y, z, 1), whatever its fourth component
                // holds. That has nothing to do with how multiplications are done: without it a shader that leaves
                // something else there (Shinobi 3D's skinning: products of a quaternion) puts its vertices in the wrong
                // place, and the player's model was not drawn.
                let a = if op == Op::Dp4 { a } else { format!("vec4({a}.xyz, 1.0)") };
                scalar(match self.accurate {
                    true => format!("dot(sanitize_mul({a}, {b}), vec4(1.0))"),
                    false => format!("dot({a}, {b})"),
                })
            }
            // Without accurate multiplication, what is not a number is not really handled. The guard of these two is a
            // cheap way to keep it out. It mends the picture of Ocarina of Time.
            Op::Rcp => {
                guard = Some(format!("if ({a}.x != 0.0)"));
                scalar(format!("(1.0 / {a}.x)"))
            }
            Op::Rsq => {
                guard = Some(format!("if ({a}.x > 0.0)"));
                scalar(format!("inversesqrt({a}.x)"))
            }
            Op::Ex2 => scalar(format!("exp2({a}.x)")),
            Op::Lg2 => scalar(format!("log2({a}.x)")),

            Op::Mova => {
                let written = written(swizzle, 2);
                match written.len() {
                    0 => {}
                    2 => line!(self, "address_registers.xy = ivec2({a});"),
                    _ => line!(self, "address_registers.{written} = (ivec2({a})).{written};"),
                }
                return Ok(());
            }
            Op::Cmp => {
                self.compare(instruction.comparisons(), &a, &b);
                return Ok(());
            }
            _ => return Err(Failure("unhandled arithmetic instruction")),
        };

        let written = written(swizzle, 4);
        let Some(dest) = self.dest(&operands).filter(|_| !written.is_empty()) else { return Ok(()) };
        if let Some(guard) = guard.filter(|_| !self.accurate) {
            line!(self, "{guard}");
        }
        let Value { text, is_scalar } = value;
        match (is_scalar, written.len()) {
            (true, 1) | (false, 4) => line!(self, "{dest}.{written} = {text};"),
            (true, count) => line!(self, "{dest}.{written} = vec{count}({text});"),
            (false, _) => line!(self, "{dest}.{written} = ({text}).{written};"),
        }
        Ok(())
    }
    fn compare(&mut self, [x, y]: [usize; 2], a: &str, b: &str) {
        const OPERATORS: [(&str, &str); 6] = [
            ("==", "equal"),
            ("!=", "notEqual"),
            ("<", "lessThan"),
            ("<=", "lessThanEqual"),
            (">", "greaterThan"),
            (">=", "greaterThanEqual"),
        ];
        let (Some((operator_x, function)), Some((operator_y, _))) = (OPERATORS.get(x), OPERATORS.get(y)) else {
            log::error!(target: "HW.GPU", "Unknown compare mode in {x:x}, {y:x}");
            return;
        };
        if x == y {
            line!(self, "conditional_code = {function}(vec2({a}), vec2({b}));");
        } else {
            line!(self, "conditional_code.x = {a}.x {operator_x} {b}.x;");
            line!(self, "conditional_code.y = {a}.y {operator_y} {b}.y;");
        }
    }
}

struct Value {
    text: String,
    /// The same for each component.
    is_scalar: bool,
}

const XYZW: [char; 4] = ['x', 'y', 'z', 'w'];
/// The components that are written, of the first `count`.
fn written(swizzle: Swizzle, count: usize) -> String {
    (0..count).filter(|&component| swizzle.writes(component)).map(|component| XYZW[component]).collect()
}

/// Whether a jump, call or branch is taken.
fn condition(instruction: Instruction) -> String {
    if matches!(instruction.op(), Op::JmpU | Op::CallU | Op::IfU) {
        let if_clear = instruction.op() == Op::JmpU && instruction.jumps_if_clear();
        let operator = if if_clear { "==" } else { "!=" };
        return format!("(uniforms.b & {}u) {operator} 0u", 1 << instruction.bool_uniform());
    }
    let reference = instruction.condition_reference();
    let sign = reference.map(|is_set| if is_set { "" } else { "!" });
    let [x, y] = [format!("{}conditional_code.x", sign[0]), format!("{}conditional_code.y", sign[1])];
    let both = match reference {
        [true, true] => "conditional_code".to_owned(),
        [false, false] => "not(conditional_code)".to_owned(),
        _ => format!("bvec2({x}, {y})"),
    };
    match instruction.condition_op() {
        ConditionOp::JustX => x,
        ConditionOp::JustY => y,
        ConditionOp::Or => format!("any({both})"),
        ConditionOp::And => format!("all({both})"),
    }
}
