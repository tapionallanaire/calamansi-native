//! a vertex shader program turned into GLSL ahead of time, doing op for op what shade.vert does interpreting it,
//! so the GPU runs the title's instructions instead of an interpreter
//! everything the program fixes gets worked out here (the instructions, their swizzles and masks,
//! where each input sits and where each output goes),
//! only what changes from draw to draw (the uniforms and the viewport) gets read as it runs
//!
//! a program whose flow nests, ifs and their else blocks, loops, calls and
//! jumps ahead inside the block they are in, becomes structured code: ifs,
//! bounded for loops, breaks, and calls as functions, or inlined where a
//! subroutine is called once or breaks out of a loop of its caller's. no
//! block stack, no dispatcher. drivers such as Qualcomm's turn down the
//! dispatcher's big loop round a switch. a program that does not nest, or
//! may run into shade.vert's limit on instructions, becomes runs of
//! instructions between the addresses execution can come in at, with
//! shade.vert's block stack between them, so calls, ifs, loops, jumps and
//! breaks behave exactly as interpreted, odd ones too. either way a
//! translation longer than LARGEST is not made, and the program is shaded
//! on the CPU.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write;
use std::sync::Arc;

use super::isa::OpCode;
use super::{Op, Operand, Program, ShaderUnit, PROGRAM_SIZE};

/// the semantics shade.vert's main reads, one per output component
pub(crate) const SEMANTICS: usize = 24;

/// executed instructions after which shade.vert gives up on a program
/// the translation counts a run's at its start,
/// and stops a run that crosses the limit b4 it writes an output shade.vert wouldn't have,
/// what it ran past the limit till then only touching what nobody reads after
const BUDGET: u32 = 0x10000;

/// the addr an end sends execution to, past any block's end
const FINISHED: u32 = u32::MAX;

/// reachable instructions past which a program stays interpreted
/// real ones are way shorter, but execution falling into the words after a program runs to the end of the program
/// memory, and a shader that long takes ages to compile
const LONGEST: usize = 1024;

/// the blocks shade.vert's stack holds, pushes past them get dropped
const BLOCK_LIMIT: usize = 16;

/// the states (where execution is and the blocks open) the translation follows a program thru b4 it leaves it to the interpreter
const STATES: usize = 1 << 16;

/// the bytes of GLSL past which a translation is not used. Qualcomm's
/// driver took an 11 KB translation and turned down every one of 38 KB and
/// more, all of those dispatchers, so this keeps well under those.
pub(crate) const LARGEST: usize = 32 * 1024;

/// how many times a loop runs at most, its count a byte plus one.
const MOST_ITERATIONS: u64 = 256;

impl ShaderUnit {
    /// the program from its entry point translated, like translate does
    #[cfg(test)]
    pub(crate) fn translate(&self, semantics: &[u32; SEMANTICS]) -> Result<String, String> {
        let program = self.prepared().ok_or("the program was not prepared")?;
        translate(&program, self.entry_point, semantics, &ANY_LAYOUT)
    }

    /// the program as prepare decoded it, to translate it elsewhere
    pub(crate) fn prepared(&self) -> Option<Arc<Program>> {
        self.decoded.clone()
    }
}

/// how each input register's attribute lies in memory, see layout_of
pub(crate) type Layout = [u8; 16];

/// any way at all, the shader asking the draw's attributes at each vertex
pub(crate) const ANY_LAYOUT: Layout = [0xFF; 16];

/// a register's part of a Layout: its attribute's components and their type, as RawField has them,
/// and whether every vertex has it at the start of a word
pub(crate) fn layout_of(count: u32, ty: u32, start: u32, stride: u32) -> u8 {
    (count << 4 | ty << 1) as u8 | (start | stride).is_multiple_of(4) as u8
}

/// an input register read from its attribute: known to lie some way, a few whole words, otherwise by input_register,
/// whose branches and byte reads cost a phone's GPU more than the rest of most programs
fn input(out: &mut String, register: usize, layout: u8) {
    let (count, ty, aligned) = (layout >> 4, layout >> 1 & 7, layout & 1 == 1);
    if layout == 0xFF {
        let _ = writeln!(out, "    v{register} = input_register({register}u);");
        return;
    }
    let _ = writeln!(out, "    v{register} = defaults[{register}];");
    if count == 0 {
        return;
    }
    let field = format!("attributes[{register}]");
    let _ = writeln!(out, "    uint a{register} = {field}.x + uint(gl_VertexIndex) * {field}.y + ({field}.z & 0xFFu);");
    let size = [1, 1, 2, 4][ty as usize & 3];
    if aligned {
        let _ = writeln!(out, "    a{register} >>= 2u;");
        for word in 0..(count * size).div_ceil(4) {
            let _ = writeln!(out, "    uint a{register}w{word} = vertex_bytes[a{register} + {word}u];");
        }
    }
    for component in 0..count {
        let at = component * size;
        let word = format!("a{register}w{}", at / 4);
        let value = match (aligned, ty) {
            (false, _) => format!("component(a{register} + {at}u, {ty}u)"),
            (true, 0) => format!("float(bitfieldExtract(int({word}), {}, 8))", at % 4 * 8),
            (true, 1) => format!("float(({word} >> {}u) & 0xFFu)", at % 4 * 8),
            (true, 2) => format!("float(bitfieldExtract(int({word}), {}, 16))", at % 4 * 8),
            (true, _) => format!("uintBitsToFloat({word})"),
        };
        let _ = writeln!(out, "    v{register}.{} = {value};", ['x', 'y', 'z', 'w'][component as usize]);
    }
}

/// a program from an entry point as a GLSL vertex shader w/ shade.vert's interface,
/// its outputs going where semantics says, the output register times four plus the component for each,
/// or MISSING or ZERO like hardware.rs has them
pub(crate) fn translate(program: &Program, entry_point: u32, semantics: &[u32; SEMANTICS], layout: &Layout) -> Result<String, String> {
    let source = match structure(&program.ops, entry_point) {
        Ok(structure) => Translator::structured(program, entry_point).shader(semantics, layout, Some(&structure)),
        Err(_) => {
            let translator = Translator::new(program, entry_point)?;
            let length: usize = translator.runs.values().map(|run| run.length() as usize).sum();
            if length > LONGEST {
                return Err(format!("{length} reachable instructions, more than {LONGEST}"));
            }
            translator.shader(semantics, layout, None)
        }
    };
    if source.len() > LARGEST {
        return Err(format!("{} bytes of GLSL, more than {LARGEST}", source.len()));
    }
    Ok(source)
}

/// a vertex shader in GLSL to SPIR-V for vkCreateShaderModule, or why not
/// naga can panic on some inputs, so a panic is an error too, and the caller keeps the interpreter to fall back on
pub(crate) fn compile(source: &str) -> Result<Vec<u32>, String> {
    use naga::back::spv;
    use naga::front::glsl;
    use naga::valid::{Capabilities, ValidationFlags, Validator};
    let run = || -> Result<Vec<u32>, String> {
        let module = glsl::Frontend::default()
            .parse(&glsl::Options::from(naga::ShaderStage::Vertex), source)
            .map_err(|errors| errors.emit_to_string_with_path(source, "translated vertex shader"))?;
        let info = Validator::new(ValidationFlags::all(), Capabilities::empty())
            .validate(&module)
            .map_err(|error| error.emit_to_string_with_path(source, "translated vertex shader"))?;
        let options = spv::Options {
            // no newer, naga's private arrays carry a stride later versions reject
            lang_version: (1, 0),
            // the default flags flip y like WebGPU wants and label everything
            flags: spv::WriterFlags::empty(),
            // the default counts every loop's iterations
            force_loop_bounding: false,
            ..spv::Options::default()
        };
        let pipeline = spv::PipelineOptions { shader_stage: naga::ShaderStage::Vertex, entry_point: "main".into() };
        spv::write_vec(&module, &info, &options, Some(&pipeline)).map_err(|error| error.to_string())
    };
    std::panic::catch_unwind(run).unwrap_or_else(|_| Err("naga panicked".to_owned()))
}

/// instructions from one addr up to the next place execution can come in at or go elsewhere
struct Run {
    /// the arithmetic instructions, by addr
    body: Vec<u32>,
    exit: Exit,
}

#[derive(Clone, Copy)]
enum Exit {
    /// on to the next addr, maybe past the program
    Fall(u32),
    End,
    /// the flow instruction at an addr
    Flow(u32),
}

impl Run {
    /// the instructions it runs, as shade.vert counts them
    fn length(&self) -> u32 {
        self.body.len() as u32 + u32::from(!matches!(self.exit, Exit::Fall(_)))
    }
}

struct Translator<'a> {
    ops: &'a [Op],
    /// the input registers stage_shading packs, those any word reads
    packed: u16,
    entry: u32,
    /// the runs execution can reach, by their first address, for the
    /// dispatch.
    runs: BTreeMap<u32, Run>,
    /// the input registers the reachable code reads
    read: u16,
    /// the temporaries and the output registers the code touches.
    temps: u16,
    outputs: u16,
}

impl<'a> Translator<'a> {
    /// a translator printing a structure, which needs no runs.
    fn structured(program: &'a Program, entry: u32) -> Translator<'a> {
        Translator { ops: &program.ops[..], packed: program.inputs, entry, runs: BTreeMap::new(), read: 0, temps: 0, outputs: 0 }
    }

    fn new(program: &'a Program, entry: u32) -> Result<Translator<'a>, String> {
        let ops = &program.ops[..];
        // split where any word could send execution, find what's reachable,
        // then split again only where the reachable flow sends it,
        // words of earlier programs left in memory don't cut it up anymore
        let everywhere = starts(ops, entry, 0..ops.len() as u32);
        let first = reachable(ops, &everywhere, entry)?;
        let flows: Vec<u32> = first
            .values()
            .filter_map(|run| match run.exit {
                Exit::Flow(at) => Some(at),
                _ => None,
            })
            .collect();
        let runs = reachable(ops, &starts(ops, entry, flows), entry)?;
        Ok(Translator { ops, packed: program.inputs, entry, runs, read: 0, temps: 0, outputs: 0 })
    }

    /// is anything reachable a flow instruction, that needs the block stack, otherwise the program runs straight to its end
    fn flows(&self) -> bool {
        self.runs.values().any(|run| matches!(run.exit, Exit::Flow(_)))
    }

    /// the shader, printing the structure given, or else the runs, through
    /// the dispatch where they have flow.
    fn shader(mut self, semantics: &[u32; SEMANTICS], layout: &Layout, structure: Option<&Structure>) -> String {
        let dispatches = structure.is_none() && self.flows();
        let (mut run, mut functions) = (String::new(), String::new());
        let mut finishes = false;
        match structure {
            Some(structure) => {
                // the subroutines worth a function of their own, inner ones
                // first, as GLSL wants them declared before they are called
                for (index, subroutine) in structure.subroutines.iter().enumerate() {
                    if !subroutine.inlined() {
                        let _ = writeln!(functions, "void call{index}() {{");
                        self.nodes(&mut functions, structure, &subroutine.body, 1, true, 0);
                        functions.push_str("}\n\n");
                        finishes |= subroutine.ends;
                    }
                }
                self.nodes(&mut run, structure, &structure.main, 1, false, 0);
            }
            None if dispatches => self.dispatch(&mut run),
            None => self.straight(&mut run),
        }
        // what the outputs the semantics name are read from
        for &slot in semantics {
            if slot < 64 {
                self.outputs |= 1 << (slot >> 2);
            }
        }

        let mut out = String::with_capacity(run.len() + functions.len() + 8192);
        out.push_str(HEADER);
        // the registers, globals the subroutines' functions share
        let declare = |out: &mut String, prefix: char, used: u16| {
            let names: Vec<String> = (0..16).filter(|r| used & (1 << r) != 0).map(|r| format!("{prefix}{r}")).collect();
            if !names.is_empty() {
                let _ = writeln!(out, "vec4 {};", names.join(", "));
            }
        };
        declare(&mut out, 'v', self.read);
        declare(&mut out, 't', self.temps);
        declare(&mut out, 'o', self.outputs);
        if finishes {
            out.push_str("bool finished;\n");
        }
        if let Some(structure) = structure.filter(|structure| structure.flags > 0) {
            let flags: Vec<String> = (0..structure.flags).map(|flag| format!("g{flag}")).collect();
            let _ = writeln!(out, "bool {};", flags.join(", "));
        }
        out.push('\n');
        if dispatches {
            out.push_str(BLOCKS);
        }
        out.push_str(&functions);
        out.push_str("void run() {\n");
        out.push_str(&run);
        out.push_str("}\n\n");

        out.push_str("void main() {\n");
        // the inputs the code reads, each worked out once from the arrays
        // the way the draw's attributes say
        for register in (0..16).filter(|register| self.read & (1 << register) != 0) {
            input(&mut out, register, layout[register]);
        }
        for register in (0..16).filter(|register| self.temps & (1 << register) != 0) {
            let _ = writeln!(out, "    t{register} = vec4(0.0, 0.0, 0.0, 1.0);");
        }
        for register in (0..16).filter(|register| self.outputs & (1 << register) != 0) {
            let _ = writeln!(out, "    o{register} = vec4(0.0);");
        }
        out.push_str("    address = ivec3(0);\n");
        out.push_str("    condition = bvec2(false);\n");
        if dispatches {
            out.push_str("    blocks = 0;\n");
        }
        if finishes {
            out.push_str("    finished = false;\n");
        }
        out.push_str("    run();\n");
        let component = |which: usize, missing: &str| semantic(semantics[which], missing);
        let vector = |range: std::ops::Range<usize>, missing: &str| {
            range.map(|which| component(which, missing)).collect::<Vec<_>>().join(", ")
        };
        let _ = writeln!(out, "    vec4 position = vec4({});", vector(0..4, "0.0"));
        out.push_str(EPILOGUE);
        let _ = writeln!(out, "    out_color = vec4({});", vector(4..8, "1.0"));
        let _ = writeln!(out, "    out_texcoords01 = vec4({});", vector(8..12, "0.0"));
        let _ = writeln!(out, "    out_texcoord2 = vec2({});", vector(12..14, "0.0"));
        out.push_str("    out_depth = position.z / position.w * depth_map.x + depth_map.y;\n");
        let _ = writeln!(out, "    out_quaternion = vec4({});", vector(14..18, "0.0"));
        let _ = writeln!(out, "    out_view = vec4({}, {});", vector(18..21, "0.0"), component(21, "1.0"));
        out.push_str("}\n");
        out
    }

    /// statements, at a depth of indentation, in a subroutine's function or
    /// in run, inside as many loops of that function as given, and how
    /// they leave. none are written past where execution cannot go on,
    /// naga turns down a call there.
    fn nodes(&mut self, out: &mut String, structure: &Structure, nodes: &[Node], depth: usize, function: bool, loops: usize) -> Leaves {
        let indent = "    ".repeat(depth);
        for node in nodes {
            let exit = match node {
                &Node::Op(at) => {
                    self.instruction(out, at, &indent);
                    Leaves::Falls
                }
                Node::If(at, then, otherwise) => {
                    let taken = taken(&self.ops[*at as usize]);
                    match (then.is_empty(), otherwise.is_empty()) {
                        (true, true) => Leaves::Falls,
                        (false, true) => {
                            let _ = writeln!(out, "{indent}if ({taken}) {{");
                            self.nodes(out, structure, then, depth + 1, function, loops);
                            let _ = writeln!(out, "{indent}}}");
                            Leaves::Falls
                        }
                        (true, false) => {
                            let _ = writeln!(out, "{indent}if (!({taken})) {{");
                            self.nodes(out, structure, otherwise, depth + 1, function, loops);
                            let _ = writeln!(out, "{indent}}}");
                            Leaves::Falls
                        }
                        (false, false) => {
                            let _ = writeln!(out, "{indent}if ({taken}) {{");
                            let then = self.nodes(out, structure, then, depth + 1, function, loops);
                            let _ = writeln!(out, "{indent}}} else {{");
                            let otherwise = self.nodes(out, structure, otherwise, depth + 1, function, loops);
                            let _ = writeln!(out, "{indent}}}");
                            then.either(otherwise)
                        }
                    }
                }
                Node::Skip(at, body) => {
                    if !body.is_empty() {
                        let _ = writeln!(out, "{indent}if (!({})) {{", taken(&self.ops[*at as usize]));
                        self.nodes(out, structure, body, depth + 1, function, loops);
                        let _ = writeln!(out, "{indent}}}");
                    }
                    Leaves::Falls
                }
                Node::Loop(at, body) => {
                    // the count plus one times round, the counter stepped
                    // after each time round that is not broken out of
                    let integer = format!("integers[{}]", self.ops[*at as usize].instruction.integer_index());
                    let _ = writeln!(out, "{indent}address.z = {integer}.y;");
                    let _ = writeln!(out, "{indent}for (uint i{loops} = uint({integer}.x) + 1u; i{loops} > 0u; i{loops}--) {{");
                    let body = self.nodes(out, structure, body, depth + 1, function, loops + 1);
                    if body == Leaves::Falls {
                        let _ = writeln!(out, "{indent}    address.z += {integer}.z;");
                    }
                    let _ = writeln!(out, "{indent}}}");
                    // a break goes on past the loop
                    match body {
                        Leaves::Returns => Leaves::Returns,
                        _ => Leaves::Falls,
                    }
                }
                &Node::Call(at, index) => {
                    let taken = taken(&self.ops[at as usize]);
                    let subroutine = &structure.subroutines[index];
                    let (open, inner) = match taken.as_str() {
                        "true" => (false, depth),
                        _ => (true, depth + 1),
                    };
                    if open {
                        let _ = writeln!(out, "{indent}if ({taken}) {{");
                    }
                    let exit = if subroutine.inlined() {
                        self.nodes(out, structure, &subroutine.body, inner, function, loops)
                    } else {
                        let inner_indent = "    ".repeat(inner);
                        let _ = writeln!(out, "{inner_indent}call{index}();");
                        if subroutine.ends {
                            let _ = writeln!(out, "{inner_indent}if (finished) {{");
                            let _ = writeln!(out, "{inner_indent}    return;");
                            let _ = writeln!(out, "{inner_indent}}}");
                        }
                        Leaves::Falls
                    };
                    if open {
                        let _ = writeln!(out, "{indent}}}");
                        Leaves::Falls
                    } else {
                        exit
                    }
                }
                &Node::Break(at) => {
                    let op = &self.ops[at as usize];
                    if op.opcode == OpCode::Break {
                        let _ = writeln!(out, "{indent}break;");
                        Leaves::Breaks
                    } else {
                        let _ = writeln!(out, "{indent}if ({}) {{", taken(op));
                        let _ = writeln!(out, "{indent}    break;");
                        let _ = writeln!(out, "{indent}}}");
                        Leaves::Falls
                    }
                }
                Node::End => {
                    if function {
                        let _ = writeln!(out, "{indent}finished = true;");
                    }
                    let _ = writeln!(out, "{indent}return;");
                    Leaves::Returns
                }
                &Node::Goto(at, flag) => {
                    let _ = writeln!(out, "{indent}if ({}) {{", taken(&self.ops[at as usize]));
                    let _ = writeln!(out, "{indent}    g{flag} = true;");
                    let _ = writeln!(out, "{indent}}}");
                    Leaves::Falls
                }
                &Node::Reset(flag) => {
                    let _ = writeln!(out, "{indent}g{flag} = false;");
                    Leaves::Falls
                }
                Node::Guard(flag, body) => {
                    let _ = writeln!(out, "{indent}if (!g{flag}) {{");
                    self.nodes(out, structure, body, depth + 1, function, loops);
                    let _ = writeln!(out, "{indent}}}");
                    Leaves::Falls
                }
            };
            if exit != Leaves::Falls {
                return exit;
            }
        }
        Leaves::Falls
    }

    /// a program without flow, its runs one after another from the entry.
    fn straight(&mut self, out: &mut String) {
        let mut at = self.entry;
        while let Some(run) = self.runs.get(&at) {
            let (body, exit) = (run.body.clone(), run.exit);
            for address in body {
                self.instruction(out, address, "    ");
            }
            match exit {
                Exit::Fall(next) => at = next,
                _ => break,
            }
        }
    }

    /// a program w/ flow, its runs picked by addr, the block stack handled between them like shade.vert handles it between instructions
    /// every addr a block can end at starts a run, so no end goes by unseen
    fn dispatch(&mut self, out: &mut String) {
        let _ = writeln!(out, "    uint pc = {}u;", self.entry);
        out.push_str("    uint budget = 0u;\n");
        out.push_str("    while (true) {\n");
        out.push_str(BLOCK_ENDS);
        let _ = writeln!(out, "        if (pc >= {PROGRAM_SIZE}u || budget >= {BUDGET}u) {{");
        out.push_str("            return;\n");
        out.push_str("        }\n");
        out.push_str("        switch (pc) {\n");
        let starts: Vec<u32> = self.runs.keys().copied().collect();
        for start in starts {
            let run = &self.runs[&start];
            let (length, body, exit) = (run.length(), run.body.clone(), run.exit);
            let _ = writeln!(out, "        case {start}u:");
            let _ = writeln!(out, "            budget += {length}u;");
            for (i, address) in (0u32..).zip(body) {
                // shade.vert only runs instruction i of the run while the budget b4 the run plus i is under the limit
                let op = &self.ops[address as usize];
                if i > 0 && op.opcode.writes() && op.destination < 0x10 {
                    let _ = writeln!(out, "            if (budget >= {}u) {{", BUDGET + length - i);
                    out.push_str("                return;\n");
                    out.push_str("            }\n");
                }
                self.instruction(out, address, "            ");
            }
            match exit {
                Exit::Fall(next) => {
                    let _ = writeln!(out, "            pc = {next}u;");
                }
                Exit::End => {
                    let _ = writeln!(out, "            pc = {FINISHED}u;");
                }
                Exit::Flow(at) => self.flow(out, at),
            }
            out.push_str("            break;\n");
        }
        out.push_str("        default:\n");
        let _ = writeln!(out, "            pc = {FINISHED}u;");
        out.push_str("            break;\n");
        out.push_str("        }\n");
        out.push_str("    }\n");
    }

    /// a flow instruction, like shade.vert's run does it
    fn flow(&self, out: &mut String, at: u32) {
        let op = &self.ops[at as usize];
        let (destination, count) = op.instruction.flow_target();
        let next = at + 1;
        let taken = taken(op);
        let indent = "            ";
        match op.opcode {
            OpCode::Call | OpCode::CallC | OpCode::CallU => {
                let _ = writeln!(out, "{indent}if ({taken}) {{");
                let _ = writeln!(out, "{indent}    pc = enter({destination}u, {count}u, {next}u);");
                let _ = writeln!(out, "{indent}}} else {{");
                let _ = writeln!(out, "{indent}    pc = {next}u;");
                let _ = writeln!(out, "{indent}}}");
            }
            OpCode::JmpC | OpCode::JmpU => {
                let _ = writeln!(out, "{indent}pc = {taken} ? {destination}u : {next}u;");
            }
            OpCode::IfU | OpCode::IfC => {
                // the body, then on past the else block, or the else block
                let body = destination - next.min(destination);
                let after = destination + count;
                let _ = writeln!(out, "{indent}if ({taken}) {{");
                let _ = writeln!(out, "{indent}    pc = enter({next}u, {body}u, {after}u);");
                let _ = writeln!(out, "{indent}}} else {{");
                let _ = writeln!(out, "{indent}    pc = enter({destination}u, {count}u, {after}u);");
                let _ = writeln!(out, "{indent}}}");
            }
            OpCode::Loop => {
                let integer = op.instruction.integer_index();
                let end = destination + 1;
                let _ = writeln!(out, "{indent}{{");
                let _ = writeln!(out, "{indent}    ivec4 integer = integers[{integer}];");
                let _ = writeln!(out, "{indent}    address.z = integer.y;");
                let _ = writeln!(out, "{indent}    if (blocks < 16) {{");
                let _ = writeln!(out, "{indent}        block_end[blocks] = {end}u;");
                let _ = writeln!(out, "{indent}        block_return[blocks] = {end}u;");
                let _ = writeln!(out, "{indent}        block_repeat[blocks] = uint(integer.x);");
                let _ = writeln!(out, "{indent}        block_increment[blocks] = integer.z;");
                let _ = writeln!(out, "{indent}        block_start[blocks] = {next}u;");
                let _ = writeln!(out, "{indent}        block_loop[blocks] = true;");
                let _ = writeln!(out, "{indent}        blocks++;");
                let _ = writeln!(out, "{indent}    }}");
                let _ = writeln!(out, "{indent}    pc = {next}u;");
                let _ = writeln!(out, "{indent}}}");
            }
            OpCode::Break | OpCode::BreakC => {
                // out of the innermost loop and anything open inside it
                let _ = writeln!(out, "{indent}{{");
                let _ = writeln!(out, "{indent}    uint next = {next}u;");
                let _ = writeln!(out, "{indent}    if ({taken}) {{");
                let _ = writeln!(out, "{indent}        while (blocks > 0) {{");
                let _ = writeln!(out, "{indent}            blocks--;");
                let _ = writeln!(out, "{indent}            if (block_loop[blocks]) {{");
                let _ = writeln!(out, "{indent}                next = block_return[blocks];");
                let _ = writeln!(out, "{indent}                break;");
                let _ = writeln!(out, "{indent}            }}");
                let _ = writeln!(out, "{indent}        }}");
                let _ = writeln!(out, "{indent}    }}");
                let _ = writeln!(out, "{indent}    pc = next;");
                let _ = writeln!(out, "{indent}}}");
            }
            _ => unreachable!("only flow instructions end a run with flow"),
        }
    }

    /// an arithmetic instruction, as shade.vert's arithmetic and
    /// multiply_add do it, on a line, all its sources read before anything
    /// is written, each source written out once.
    fn instruction(&mut self, out: &mut String, at: u32, indent: &str) {
        use OpCode::*;
        let op = self.ops[at as usize];
        let sources = match op.opcode {
            Mad | MadI => 3,
            Add | Dp3 | Dp4 | Dph | DphI | Dst | DstI | Mul | Sge | SgeI | Slt | SltI | Max | Min | Cmp => 2,
            Ex2 | Lg2 | LitP | Flr | Rcp | Rsq | Mov | Mova => 1,
            // nop, emits and the encodings that do nothing
            _ => return,
        };
        let mask = mask(op.mask);
        let effect = match op.opcode {
            Mova => op.mask & 0b1100 != 0,
            Cmp | LitP => true,
            _ => !mask.is_empty(),
        };
        if !effect {
            return;
        }
        let [a, b, c] = [0, 1, 2].map(|i| if i < sources { self.operand(&op.sources[i]) } else { String::new() });
        // one component of the first or the second source
        let mut x = |which: usize, component: usize| self.component(&op.sources[which], component);
        let result = match op.opcode {
            Add => format!("{a} + {b}"),
            Dp3 => format!("vec4(dot3({a}, {b}))"),
            Dp4 => format!("vec4(dot4({a}, {b}))"),
            Dph | DphI => format!("vec4(dph({a}, {b}))"),
            Dst | DstI => format!("dst4({a}, {b})"),
            Ex2 => format!("vec4(exp2({}))", x(0, 0)),
            Lg2 => format!("vec4(log2({}))", x(0, 0)),
            LitP => {
                let _ = writeln!(out, "{indent}condition = bvec2({} >= 0.0, {} >= 0.0);", x(0, 0), x(0, 3));
                format!("lit4({a})")
            }
            Mul => format!("multiply4({a}, {b})"),
            Sge | SgeI => format!("vec4(greaterThanEqual({a}, {b}))"),
            Slt | SltI => format!("vec4(lessThan({a}, {b}))"),
            Flr => format!("floor({a})"),
            Max => format!("max4({a}, {b})"),
            Min => format!("min4({a}, {b})"),
            Rcp => format!("vec4(1.0 / {})", x(0, 0)),
            Rsq => format!("vec4(1.0 / sqrt({}))", x(0, 0)),
            Mov => a,
            Mad | MadI => format!("multiply4({a}, {b}) + {c}"),
            Mova => {
                if op.mask & 0b1000 != 0 {
                    let _ = writeln!(out, "{indent}address.x = to_int({});", x(0, 0));
                }
                if op.mask & 0b0100 != 0 {
                    let _ = writeln!(out, "{indent}address.y = to_int({});", x(0, 1));
                }
                return;
            }
            Cmp => {
                let [mode_x, mode_y] = op.instruction.compare_modes();
                let compared_x = compare(mode_x, &x(0, 0), &x(1, 0));
                let compared_y = compare(mode_y, &x(0, 1), &x(1, 1));
                let _ = writeln!(out, "{indent}condition = bvec2({compared_x}, {compared_y});");
                return;
            }
            _ => unreachable!("every opcode with sources has a result"),
        };
        if mask.is_empty() {
            return;
        }
        let destination = self.register(op.destination);
        if mask.len() == 4 {
            let _ = writeln!(out, "{indent}{destination} = {result};");
        } else {
            // only the masked components, the others keep their values
            let _ = writeln!(out, "{indent}{destination}.{mask} = ({result}).{mask};");
        }
    }

    /// an output or temporary register a destination names.
    fn register(&mut self, destination: u32) -> String {
        if destination < 0x10 {
            self.outputs |= 1 << destination;
            format!("o{destination}")
        } else {
            self.temps |= 1 << (destination - 0x10);
            format!("t{}", destination - 0x10)
        }
    }

    /// the register a source reads, before its swizzle and negation.
    fn source(&mut self, operand: &Operand) -> String {
        let register = operand.register;
        if register < 0x10 {
            if self.packed & (1 << register) == 0 {
                // nothing packed for it, shade.vert reads zero
                "vec4(0.0)".to_owned()
            } else {
                self.read |= 1 << register;
                format!("v{register}")
            }
        } else if register < 0x20 {
            self.temps |= 1 << (register - 0x10);
            format!("t{}", register - 0x10)
        } else {
            let uniform = register - 0x20;
            match operand.index {
                0 => format!("floats[{uniform}]"),
                index => format!("uniform_at({uniform} + address.{})", ["x", "y", "z"][(index as usize - 1).min(2)]),
            }
        }
    }

    /// a source's value with its swizzle and negation, as shade.vert's
    /// source and operand read it.
    fn operand(&mut self, operand: &Operand) -> String {
        let value = self.source(operand);
        let swizzled = if operand.swizzle == [0, 1, 2, 3] {
            value
        } else {
            let swizzle: String = operand.swizzle.iter().map(|&component| b"xyzw"[component as usize & 3] as char).collect();
            format!("{value}.{swizzle}")
        };
        if operand.negate {
            format!("-{swizzled}")
        } else {
            swizzled
        }
    }

    /// one component of a source's value, its swizzle and negation applied.
    fn component(&mut self, operand: &Operand, component: usize) -> String {
        let value = self.source(operand);
        let picked = b"xyzw"[operand.swizzle[component] as usize & 3] as char;
        let sign = if operand.negate { "-" } else { "" };
        format!("{sign}{value}.{picked}")
    }
}

/// every addr execution can come in at, the entry and whatever the flow instructions at some addrs can send it to,
/// a block's end included, so runs split there
fn starts(ops: &[Op], entry: u32, flows: impl IntoIterator<Item = u32>) -> BTreeSet<u32> {
    let mut starts = BTreeSet::from([entry]);
    for at in flows {
        let op = &ops[at as usize];
        let (destination, count) = op.instruction.flow_target();
        let next = at + 1;
        match op.opcode {
            OpCode::Call | OpCode::CallC | OpCode::CallU => starts.extend([destination, destination + count, next]),
            // the body's end is the destination, or the body's start when the destination comes first
            OpCode::IfU | OpCode::IfC => starts.extend([next, destination, destination + count]),
            OpCode::JmpC | OpCode::JmpU => starts.extend([destination, next]),
            OpCode::Loop => starts.extend([next, destination + 1]),
            OpCode::Break | OpCode::BreakC | OpCode::End => {
                starts.insert(next);
            }
            _ => {}
        }
    }
    starts
}

/// the run from start, up to the next start, an end or a flow instruction
fn scan(ops: &[Op], starts: &BTreeSet<u32>, start: u32) -> Run {
    let mut body = Vec::new();
    let mut at = start;
    let exit = loop {
        if at as usize >= PROGRAM_SIZE || (at != start && starts.contains(&at)) {
            break Exit::Fall(at);
        }
        match ops[at as usize].opcode {
            OpCode::End => break Exit::End,
            OpCode::Call
            | OpCode::CallC
            | OpCode::CallU
            | OpCode::IfU
            | OpCode::IfC
            | OpCode::JmpC
            | OpCode::JmpU
            | OpCode::Loop
            | OpCode::Break
            | OpCode::BreakC => break Exit::Flow(at),
            _ => body.push(at),
        }
        at += 1;
    };
    Run { body, exit }
}

/// a block open on the stack as the translation follows execution,
/// all of it except how many more times a loop goes round, the uniforms decide that
#[derive(Clone, PartialEq, Eq, Hash)]
struct Open {
    end: u32,
    /// where execution goes once the block is done
    back: u32,
    /// where a loop goes round again from
    start: u32,
    is_loop: bool,
}

/// the runs execution can reach from the entry, following it w/ the blocks it has open like shade.vert does,
/// every way a condition or a loop's count could send it
/// a block's end is only an end w/ the block open, so the code a subroutine runs into at its end doesn't run
fn reachable(ops: &[Op], starts: &BTreeSet<u32>, entry: u32) -> Result<BTreeMap<u32, Run>, String> {
    let mut runs = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut pending = vec![(entry, Vec::new())];
    while let Some((at, open)) = pending.pop() {
        for (at, open) in settle(at, open) {
            if at as usize >= PROGRAM_SIZE || !seen.insert((at, open.clone())) {
                continue;
            }
            if seen.len() > STATES {
                return Err(format!("its flow goes more than {STATES} ways"));
            }
            let exit = runs.entry(at).or_insert_with(|| scan(ops, starts, at)).exit;
            match exit {
                Exit::Fall(next) => pending.push((next, open)),
                Exit::End => {}
                Exit::Flow(flow) => pending.extend(follow(&ops[flow as usize], flow, open)),
            }
        }
    }
    Ok(runs)
}

/// where execution goes once the blocks ending where it is are done, innermost first,
/// like the top of the dispatch loop works it out, a loop going round again or not
fn settle(at: u32, open: Vec<Open>) -> Vec<(u32, Vec<Open>)> {
    let mut settled = Vec::new();
    let mut seen = HashSet::new();
    let mut pending = vec![(at, open)];
    while let Some((at, mut open)) = pending.pop() {
        if !seen.insert((at, open.clone())) {
            continue;
        }
        match open.last().cloned() {
            Some(top) if top.end == at => {
                if top.is_loop {
                    pending.push((top.start, open.clone()));
                }
                open.pop();
                pending.push((top.back, open));
            }
            _ => settled.push((at, open)),
        }
    }
    settled
}

/// where a flow instruction can send execution and the blocks it leaves open, both ways where its condition decides
fn follow(op: &Op, at: u32, open: Vec<Open>) -> Vec<(u32, Vec<Open>)> {
    let (destination, count) = op.instruction.flow_target();
    let next = at + 1;
    let push = |mut open: Vec<Open>, block: Open| {
        if open.len() < BLOCK_LIMIT {
            open.push(block);
        }
        open
    };
    let call = Open { end: destination + count, back: next, start: destination, is_loop: false };
    match op.opcode {
        OpCode::Call => vec![(destination, push(open, call))],
        OpCode::CallC | OpCode::CallU => vec![(destination, push(open.clone(), call)), (next, open)],
        OpCode::IfU | OpCode::IfC => {
            let after = destination + count;
            let body = Open { end: next + (destination - next.min(destination)), back: after, start: next, is_loop: false };
            let otherwise = Open { end: after, back: after, start: destination, is_loop: false };
            vec![(next, push(open.clone(), body)), (destination, push(open, otherwise))]
        }
        OpCode::JmpC | OpCode::JmpU => vec![(destination, open.clone()), (next, open)],
        OpCode::Loop => {
            let block = Open { end: destination + 1, back: destination + 1, start: next, is_loop: true };
            vec![(next, push(open, block))]
        }
        OpCode::Break => vec![broken(open, next)],
        OpCode::BreakC => vec![broken(open.clone(), next), (next, open)],
        _ => Vec::new(),
    }
}

/// a break, out of the innermost loop and whatever's open inside it, or on w/ nothing open when no loop is
fn broken(mut open: Vec<Open>, next: u32) -> (u32, Vec<Open>) {
    while let Some(block) = open.pop() {
        if block.is_loop {
            return (block.back, open);
        }
    }
    (next, open)
}

/// a statement of a program whose flow nests, by the address of the
/// instruction it comes from.
#[derive(Debug, Clone)]
enum Node {
    /// an instruction that is not flow, maybe one that does nothing.
    Op(u32),
    /// an if, its body when taken and its else block when not.
    If(u32, Vec<Node>, Vec<Node>),
    /// a jump ahead, inside the block it is in, and what it jumps over.
    Skip(u32, Vec<Node>),
    /// a loop and its body.
    Loop(u32, Vec<Node>),
    /// a call, of the subroutine of that index.
    Call(u32, usize),
    /// a break, out of the innermost loop and whatever is open inside it.
    Break(u32),
    /// an end, or execution running past the program.
    End,
    /// a jump out of the skipped statements it is in, setting its flag.
    Goto(u32, usize),
    /// a flag cleared, before the statements a jump setting it is in.
    Reset(usize),
    /// statements a jump setting the flag goes past.
    Guard(usize, Vec<Node>),
}

/// how statements leave, going on to what follows them, breaking out of a
/// loop or returning.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Leaves {
    Falls,
    Breaks,
    Returns,
}

impl Leaves {
    /// how one of two ways leaves, either one going on being enough.
    fn either(self, other: Leaves) -> Leaves {
        match (self, other) {
            (Leaves::Falls, _) | (_, Leaves::Falls) => Leaves::Falls,
            (Leaves::Breaks, _) | (_, Leaves::Breaks) => Leaves::Breaks,
            _ => Leaves::Returns,
        }
    }
}

/// a range of instructions some call runs, as statements.
#[derive(Debug)]
struct Subroutine {
    body: Vec<Node>,
    /// whether it breaks out of a loop its caller is in, so is inlined.
    escapes: bool,
    /// whether it can end the program.
    ends: bool,
    /// how many calls in the statements name it.
    uses: usize,
}

impl Subroutine {
    /// whether calls of it are written out in place, rather than as a call
    /// of its function.
    fn inlined(&self) -> bool {
        self.escapes || self.uses == 1
    }
}

/// a program whose flow nests, as statements from its entry point and the
/// subroutines they call, those inside others first.
#[derive(Debug)]
struct Structure {
    main: Vec<Node>,
    subroutines: Vec<Subroutine>,
    /// how many flags jumps out of skipped statements set.
    flags: usize,
}

/// a program from an entry point as statements, or why it does not nest:
/// an if, jump or loop reaching past the block it is in or back, a
/// subroutine calling itself, a break with no loop to break out of, more
/// blocks open at once than shade.vert keeps, or a way through it longer
/// than shade.vert runs, whose stopping only the dispatch follows.
fn structure(ops: &[Op], entry: u32) -> Result<Structure, String> {
    let mut structurer = Structurer { ops, subroutines: Vec::new(), by_range: HashMap::new(), active: Vec::new(), length: 0, flags: 0 };
    let mut escapes = false;
    let (main, _) = structurer.region(entry, None, false, 0, &mut escapes)?;
    if escapes {
        return Err("a break with no loop open".to_owned());
    }
    let structurer_flags = structurer.flags;
    let mut subroutines = structurer.subroutines;
    // whether each subroutine can end the program, how many blocks it
    // opens and how long it runs, those it calls coming before it
    let (mut depths, mut lengths) = (Vec::new(), Vec::new());
    for index in 0..subroutines.len() {
        let ends = can_end(&subroutines, &subroutines[index].body);
        subroutines[index].ends = ends;
        depths.push(depth(&depths, &subroutines[index].body));
        lengths.push(executed(&lengths, &subroutines[index].body));
    }
    let deepest = depth(&depths, &main);
    if deepest > BLOCK_LIMIT {
        return Err(format!("{deepest} blocks open at once"));
    }
    let longest = executed(&lengths, &main);
    if longest >= u64::from(BUDGET) {
        return Err(format!("as many as {longest} instructions run"));
    }
    Ok(Structure { main, subroutines, flags: structurer_flags })
}

struct Structurer<'a> {
    ops: &'a [Op],
    subroutines: Vec<Subroutine>,
    /// the subroutines by the range of instructions they run.
    by_range: HashMap<(u32, u32), usize>,
    /// the subroutines being worked out, which calling again is recursion.
    active: Vec<(u32, u32)>,
    /// the instructions in the statements so far.
    length: usize,
    /// the flags jumps out of skipped statements set so far.
    flags: usize,
}

/// a guard opened for a jump out of skipped statements to target, the
/// statements after it, up to where it goes, run only while its flag is
/// clear. one opened inside another goes no further than it.
fn open(nodes: &mut Vec<Node>, guards: &mut Vec<(u32, usize, Vec<Node>)>, target: u32, flag: usize) -> Result<(), String> {
    if guards.last().is_some_and(|&(outer, ..)| target > outer) {
        return Err(format!("jumps to {target} and before it cross"));
    }
    guards.push((target, flag, std::mem::take(nodes)));
    Ok(())
}

/// the innermost guard closed, the statements since it opened under it.
fn close(nodes: &mut Vec<Node>, guards: &mut Vec<(u32, usize, Vec<Node>)>) {
    let (_, flag, before) = guards.pop().expect("a guard is open");
    let guarded = std::mem::replace(nodes, before);
    if !guarded.is_empty() {
        nodes.push(Node::Guard(flag, guarded));
    }
}

impl Structurer<'_> {
    /// the statements from start up to the end of the block they are in,
    /// none for the whole program, inside as many loops of the subroutine
    /// as given. a break out of a loop of a caller's says so in escapes.
    /// in statements a jump skips, which are no block, a jump can go on
    /// past their end, which a flag the statements up to where it goes
    /// test follows; those jumps are given back, by where they go and
    /// their flag.
    fn region(
        &mut self,
        start: u32,
        end: Option<u32>,
        skipped: bool,
        loops: usize,
        escapes: &mut bool,
    ) -> Result<(Vec<Node>, Vec<(u32, usize)>), String> {
        let mut nodes = Vec::new();
        // jumps ahead taken out of statements inside, innermost last, with
        // the statements before the ones they guard
        let mut guards: Vec<(u32, usize, Vec<Node>)> = Vec::new();
        let mut pc = start;
        let mut leaving = Vec::new();
        loop {
            while let Some(&(target, ..)) = guards.last() {
                if target != pc {
                    break;
                }
                close(&mut nodes, &mut guards);
            }
            // a block ends before the program does, as shade.vert has it
            if Some(pc) == end {
                break;
            }
            if pc as usize >= PROGRAM_SIZE {
                nodes.push(Node::End);
                break;
            }
            self.length += 1;
            if self.length > LONGEST {
                return Err(format!("more than {LONGEST} instructions"));
            }
            // what the statements here can reach to, the block's end or
            // where a jump out of statements inside goes
            let limit = guards.last().map(|&(target, ..)| target).or(end);
            let within = |to: u32| limit.is_none_or(|limit| to <= limit);
            let op = &self.ops[pc as usize];
            let (destination, count) = op.instruction.flow_target();
            let next = pc + 1;
            match op.opcode {
                OpCode::End => {
                    nodes.push(Node::End);
                    break;
                }
                OpCode::IfU | OpCode::IfC => {
                    let after = destination + count;
                    if destination < next || !within(after) {
                        return Err(format!("the if at {pc} does not nest"));
                    }
                    let (then, _) = self.region(next, Some(destination), false, loops, escapes)?;
                    let (otherwise, _) = self.region(destination, Some(after), false, loops, escapes)?;
                    nodes.push(Node::If(pc, then, otherwise));
                    pc = after;
                }
                OpCode::JmpC | OpCode::JmpU if destination > pc && within(destination) => {
                    let (body, jumps) = self.region(next, Some(destination), true, loops, escapes)?;
                    // the jumps out of the skipped statements, outermost
                    // first, their flags cleared before them where they land
                    let mut jumps = jumps;
                    jumps.sort_by(|a, b| b.0.cmp(&a.0));
                    for &(target, flag) in &jumps {
                        if end.is_none_or(|end| target <= end) {
                            nodes.push(Node::Reset(flag));
                        } else if !skipped {
                            return Err(format!("a jump to {target} leaves a block"));
                        }
                    }
                    nodes.push(Node::Skip(pc, body));
                    for (target, flag) in jumps {
                        open(&mut nodes, &mut guards, target, flag)?;
                    }
                    pc = destination;
                }
                OpCode::JmpC | OpCode::JmpU => {
                    // on past the statements a jump skips, which no block
                    // ends inside
                    if !skipped || destination <= pc || end.is_some_and(|end| destination <= end) {
                        return Err(format!("the jump at {pc} does not nest"));
                    }
                    let flag = self.flags;
                    self.flags += 1;
                    nodes.push(Node::Goto(pc, flag));
                    open(&mut nodes, &mut guards, destination, flag)?;
                    pc = next;
                }
                OpCode::Loop => {
                    let after = destination + 1;
                    if after < next || !within(after) {
                        return Err(format!("the loop at {pc} does not nest"));
                    }
                    // its breaks stay inside it
                    let (body, _) = self.region(next, Some(after), false, loops + 1, &mut false)?;
                    nodes.push(Node::Loop(pc, body));
                    pc = after;
                }
                OpCode::Call | OpCode::CallC | OpCode::CallU => {
                    let index = self.subroutine(destination, destination + count)?;
                    if self.subroutines[index].escapes && loops == 0 {
                        *escapes = true;
                    }
                    nodes.push(Node::Call(pc, index));
                    pc = next;
                }
                OpCode::Break | OpCode::BreakC => {
                    if loops == 0 {
                        *escapes = true;
                    }
                    nodes.push(Node::Break(pc));
                    // what follows a break runs only if something jumps to
                    // it, which a jump ahead does inside its own statements
                    if op.opcode == OpCode::Break {
                        break;
                    }
                    pc = next;
                }
                _ => {
                    nodes.push(Node::Op(pc));
                    pc = next;
                }
            }
        }
        // the jumps on past the end go back to the statements outside, any
        // others guard statements nothing reaches
        while let Some(&(target, flag, _)) = guards.last() {
            if end.is_some_and(|end| target > end) {
                leaving.push((target, flag));
            }
            close(&mut nodes, &mut guards);
        }
        Ok((nodes, leaving))
    }

    /// the subroutine running from start up to end, worked out the first
    /// time it is called.
    fn subroutine(&mut self, start: u32, end: u32) -> Result<usize, String> {
        if let Some(&index) = self.by_range.get(&(start, end)) {
            self.subroutines[index].uses += 1;
            return Ok(index);
        }
        if self.active.contains(&(start, end)) {
            return Err(format!("the subroutine at {start} calls itself"));
        }
        self.active.push((start, end));
        let mut escapes = false;
        let (body, _) = self.region(start, Some(end), false, 0, &mut escapes)?;
        self.active.pop();
        self.subroutines.push(Subroutine { body, escapes, ends: false, uses: 1 });
        let index = self.subroutines.len() - 1;
        self.by_range.insert((start, end), index);
        Ok(index)
    }
}

/// whether statements can end the program, the subroutines they call
/// already known to or not.
fn can_end(subroutines: &[Subroutine], nodes: &[Node]) -> bool {
    nodes.iter().any(|node| match node {
        Node::End => true,
        Node::If(_, then, otherwise) => can_end(subroutines, then) || can_end(subroutines, otherwise),
        Node::Skip(_, body) | Node::Loop(_, body) | Node::Guard(_, body) => can_end(subroutines, body),
        &Node::Call(_, index) => subroutines[index].ends,
        Node::Op(_) | Node::Break(_) | Node::Goto(..) | Node::Reset(_) => false,
    })
}

/// the most blocks statements open at once, as shade.vert's stack holds
/// them, given each subroutine's.
fn depth(subroutines: &[usize], nodes: &[Node]) -> usize {
    nodes
        .iter()
        .map(|node| match node {
            Node::If(_, then, otherwise) => 1 + depth(subroutines, then).max(depth(subroutines, otherwise)),
            Node::Loop(_, body) => 1 + depth(subroutines, body),
            Node::Skip(_, body) | Node::Guard(_, body) => depth(subroutines, body),
            &Node::Call(_, index) => 1 + subroutines[index],
            Node::Op(_) | Node::Break(_) | Node::End | Node::Goto(..) | Node::Reset(_) => 0,
        })
        .max()
        .unwrap_or(0)
}

/// the most instructions statements can run, as shade.vert counts them,
/// given each subroutine's.
fn executed(subroutines: &[u64], nodes: &[Node]) -> u64 {
    nodes
        .iter()
        .map(|node| match node {
            Node::Op(_) | Node::Break(_) | Node::End | Node::Goto(..) => 1,
            Node::Reset(_) => 0,
            Node::Guard(_, body) => executed(subroutines, body),
            Node::If(_, then, otherwise) => 1u64.saturating_add(executed(subroutines, then).max(executed(subroutines, otherwise))),
            Node::Skip(_, body) => 1u64.saturating_add(executed(subroutines, body)),
            Node::Loop(_, body) => 1u64.saturating_add(MOST_ITERATIONS.saturating_mul(executed(subroutines, body))),
            &Node::Call(_, index) => 1u64.saturating_add(subroutines[index]),
        })
        .fold(0u64, u64::saturating_add)
}

/// whether a flow instruction is taken, as shade.vert's flow_condition
/// works it out, its fields folded in.
fn taken(op: &Op) -> String {
    let instruction = op.instruction;
    let set = format!("((bools & {}u) != 0u)", 1u32 << instruction.bool_index());
    match op.opcode {
        OpCode::Call | OpCode::Break => "true".to_owned(),
        OpCode::CallU | OpCode::IfU => set,
        // the low bit of its count flips it
        OpCode::JmpU if instruction.0 & 1 == 0 => set,
        OpCode::JmpU => format!("!{set}"),
        _ => {
            let [x, y] = instruction.condition_reference();
            let x = if x { "condition.x" } else { "!condition.x" };
            let y = if y { "condition.y" } else { "!condition.y" };
            match instruction.condition_op() {
                0 => format!("({x} || {y})"),
                1 => format!("({x} && {y})"),
                2 => x.to_owned(),
                _ => y.to_owned(),
            }
        }
    }
}

/// a comparison like shade.vert's compare makes it
/// not equal is true for NaN there, only negating equal keeps that whatever the compiler does
fn compare(mode: u32, a: &str, b: &str) -> String {
    match mode {
        0 => format!("{a} == {b}"),
        1 => format!("!({a} == {b})"),
        2 => format!("{a} < {b}"),
        3 => format!("{a} <= {b}"),
        4 => format!("{a} > {b}"),
        5 => format!("{a} >= {b}"),
        _ => "true".to_owned(),
    }
}

/// the components a write mask picks, its most significant bit x
fn mask(mask: u32) -> String {
    [(8, 'x'), (4, 'y'), (2, 'z'), (1, 'w')]
        .iter()
        .filter(|&&(bit, _)| mask & bit != 0)
        .map(|&(_, component)| component)
        .collect()
}

/// a semantic component's value, as shade.vert's semantic reads it, the
/// default for one no register carries, zero for one past the enabled
/// registers.
fn semantic(slot: u32, missing: &str) -> String {
    if slot == u32::MAX {
        missing.to_owned()
    } else if slot >= 64 {
        "0.0".to_owned()
    } else {
        format!("o{}.{}", slot >> 2, ['x', 'y', 'z', 'w'][(slot & 3) as usize])
    }
}

/// shade.vert's interface and the helpers its math uses, the same layouts so stage_shading fills it the same way, and no program buffer
const HEADER: &str = r#"#version 450

layout(location = 0) out vec4 out_color;
layout(location = 1) out vec4 out_texcoords01;
layout(location = 2) out vec2 out_texcoord2;
layout(location = 3) noperspective out float out_depth;
layout(location = 4) out vec4 out_quaternion;
layout(location = 5) out vec4 out_view;

layout(std140, set = 0, binding = 6) uniform Shading {
    vec4 floats[96];
    ivec4 integers[4];
    uint bools;
    uint entry;
    uvec2 pad;
    uvec4 semantics[6];
    vec4 depth_map;
    vec4 viewport;
    uvec4 attributes[16];
    vec4 defaults[16];
};

layout(std430, set = 0, binding = 7) readonly buffer Inputs {
    uint vertex_bytes[];
};

ivec3 address;
bvec2 condition;

float multiply(float a, float b) {
    float product = a * b;
    return isnan(product) && !isnan(a) && !isnan(b) ? 0.0 : product;
}

int to_int(float value) {
    return isnan(value) ? 0 : int(clamp(value, -2147483648.0, 2147483520.0));
}

vec4 multiply4(vec4 a, vec4 b) {
    return vec4(multiply(a.x, b.x), multiply(a.y, b.y), multiply(a.z, b.z), multiply(a.w, b.w));
}

float dot3(vec4 a, vec4 b) {
    return multiply(a.x, b.x) + multiply(a.y, b.y) + multiply(a.z, b.z);
}

float dot4(vec4 a, vec4 b) {
    return dot3(a, b) + multiply(a.w, b.w);
}

// the first source's w taken as one
float dph(vec4 a, vec4 b) {
    return dot3(a, b) + b.w;
}

vec4 dst4(vec4 a, vec4 b) {
    return vec4(1.0, multiply(a.y, b.y), a.z, b.w);
}

vec4 lit4(vec4 a) {
    return vec4(max(a.x, 0.0), clamp(a.y, -127.9961, 127.9961), 0.0, max(a.w, 0.0));
}

// NaN behaving as on hardware, max(0, NaN) is NaN but max(NaN, 0) is 0
vec4 max4(vec4 a, vec4 b) {
    return vec4(a.x > b.x ? a.x : b.x, a.y > b.y ? a.y : b.y, a.z > b.z ? a.z : b.z, a.w > b.w ? a.w : b.w);
}

vec4 min4(vec4 a, vec4 b) {
    return vec4(a.x < b.x ? a.x : b.x, a.y < b.y ? a.y : b.y, a.z < b.z ? a.z : b.z, a.w < b.w ? a.w : b.w);
}

vec4 uniform_at(int index) {
    return index >= 0 && index < 96 ? floats[index] : vec4(0.0);
}

uint byte_at(uint at) {
    return (vertex_bytes[at >> 2u] >> ((at & 3u) * 8u)) & 0xFFu;
}

uint word_at(uint at) {
    uint shift = (at & 3u) * 8u;
    uint low = vertex_bytes[at >> 2u];
    if (shift == 0u) {
        return low;
    }
    return (low >> shift) | (vertex_bytes[(at >> 2u) + 1u] << (32u - shift));
}

float component(uint at, uint type) {
    if (type == 0u) {
        float value = float(byte_at(at));
        return value >= 128.0 ? value - 256.0 : value;
    }
    if (type == 1u) {
        return float(byte_at(at));
    }
    if (type == 2u) {
        float value = float(word_at(at) & 0xFFFFu);
        return value >= 32768.0 ? value - 65536.0 : value;
    }
    return uintBitsToFloat(word_at(at));
}

vec4 input_register(uint r) {
    uvec4 field = attributes[r];
    vec4 value = defaults[r];
    uint count = field.z >> 16u;
    if (count == 0u) {
        return value;
    }
    uint type = (field.z >> 8u) & 0xFFu;
    uint size = type == 3u ? 4u : (type == 2u ? 2u : 1u);
    uint at = field.x + uint(gl_VertexIndex) * field.y + (field.z & 0xFFu);
    value.x = component(at, type);
    if (count > 1u) {
        value.y = component(at + size, type);
    }
    if (count > 2u) {
        value.z = component(at + 2u * size, type);
    }
    if (count > 3u) {
        value.w = component(at + 3u * size, type);
    }
    return value;
}

"#;

/// shade.vert's block stack and enter, for programs w/ flow
const BLOCKS: &str = r#"uint block_end[16];
uint block_return[16];
uint block_repeat[16];
int block_increment[16];
uint block_start[16];
bool block_loop[16];
int blocks;

uint enter(uint start, uint count, uint return_address) {
    if (blocks < 16) {
        block_end[blocks] = start + count;
        block_return[blocks] = return_address;
        block_repeat[blocks] = 0u;
        block_increment[blocks] = 0;
        block_start[blocks] = start;
        block_loop[blocks] = false;
        blocks++;
    }
    return start;
}

"#;

/// shade.vert's handling of the blocks that end where execution is, a loop going round again, anything else returning, innermost first
/// naga evaluates both sides of &&, so the stack only gets looked at once it holds something
const BLOCK_ENDS: &str = r#"        while (blocks > 0) {
            int top = blocks - 1;
            if (pc != block_end[top]) {
                break;
            }
            address.z += block_increment[top];
            if (block_repeat[top] == 0u) {
                pc = block_return[top];
                blocks--;
            } else {
                block_repeat[top]--;
                pc = block_start[top];
            }
        }
"#;

/// shade.vert's main from the position on, the PICA placing vertices on a 16th of a pixel,
/// halves to even as both round them, and clipping z to -w..0, which Vulkan has as 0..w
const EPILOGUE: &str = r#"    if (position.w > 1e-5) {
        vec2 window = viewport.xy + (position.xy / position.w * 0.5 + 0.5) * viewport.zw;
        window = roundEven(window * 16.0) / 16.0;
        vec2 placed = ((window - viewport.xy) / viewport.zw * 2.0 - 1.0) * position.w;
        position = vec4(placed, position.z, position.w);
    }
    // z on an end of the range the PICA draws when it misses one only by
    // rounding, as clip_triangle has it
    float z_over_w = position.z / position.w;
    if (z_over_w > 0.0 && z_over_w < 1e-8) {
        position.z = 0.0;
    } else if (z_over_w < -1.0 && z_over_w > -1.00001) {
        position.z = -position.w;
    }
    gl_Position = vec4(position.xy, -position.z, position.w);
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// a lil random number generator, same numbers every run
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }

        fn below(&mut self, n: u32) -> u32 {
            self.next() % n
        }
    }

    /// an arithmetic instruction of any kind, its registers, swizzles, masks and addr registers random
    fn arithmetic(random: &mut Random) -> u32 {
        let ops = [0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x12, 0x13];
        let (destination, index, descriptor) = (random.below(32), random.below(4), random.below(128));
        let (wide, narrow) = (random.below(0x80), random.below(0x20));
        match random.below(10) {
            0..=4 => {
                let op = ops[random.below(ops.len() as u32) as usize];
                (op << 26) | (destination << 21) | (index << 19) | (wide << 12) | (narrow << 7) | descriptor
            }
            5 => {
                let op = [0x18, 0x19, 0x1A, 0x1B][random.below(4) as usize];
                (op << 26) | (destination << 21) | (index << 19) | (narrow << 14) | (wide << 7) | descriptor
            }
            6 => (0x2E << 26) | (random.below(8) << 24) | (random.below(8) << 21) | (index << 19) | (wide << 12) | (narrow << 7) | descriptor,
            7 => {
                let (src1, src3) = (random.below(0x20), random.below(0x20));
                (0b111 << 29) | (destination << 24) | (index << 22) | (src1 << 17) | (wide << 10) | (src3 << 5) | (descriptor & 0x1F)
            }
            8 => {
                let (src1, src2) = (random.below(0x20), random.below(0x20));
                (0b110 << 29) | (destination << 24) | (index << 22) | (src1 << 17) | (src2 << 12) | (wide << 5) | (descriptor & 0x1F)
            }
            // the encodings that do nothing, and a nop
            _ => [0x10 << 26, 0x1C << 26, 0x21 << 26][random.below(3) as usize] | random.below(1 << 20),
        }
    }

    /// a flow instruction of any kind, whatever it points at
    fn flow(random: &mut Random, at: u32, length: u32) -> u32 {
        let destination = random.below(length + 1);
        let count = random.below(6);
        let condition = random.below(1 << 4) << 22;
        let target = (destination << 10) | count;
        match random.below(11) {
            0 => (0x24 << 26) | target,
            1 => (0x25 << 26) | condition | target,
            2 => (0x26 << 26) | condition | target,
            3 => (0x27 << 26) | condition | target,
            4 => (0x28 << 26) | condition | target,
            5 => (0x2C << 26) | condition | target,
            6 => (0x2D << 26) | condition | target,
            // a loop whose body is the next few instructions
            7 => (0x29 << 26) | (random.below(4) << 22) | ((at + 1 + random.below(4)) << 10),
            8 => 0x20 << 26,
            9 => (0x23 << 26) | condition,
            _ => 0x22 << 26,
        }
    }

    fn unit(program: &[u32], entry: u32, random: &mut Random) -> ShaderUnit {
        let mut unit = ShaderUnit::new();
        for (i, &word) in program.iter().enumerate() {
            unit.program[i] = word;
        }
        for descriptor in unit.descriptors.iter_mut() {
            *descriptor = random.next() & 0x7FFF_FFFF;
        }
        unit.entry_point = entry;
        unit.prepare();
        unit
    }

    /// semantics the way raster.rs makes them, some components on output registers, some missing and some past the enabled ones
    fn semantics(random: &mut Random) -> [u32; SEMANTICS] {
        std::array::from_fn(|_| match random.below(8) {
            0 => u32::MAX,
            1 => u32::MAX - 1,
            _ => random.below(64),
        })
    }

    /// translates and compiles, failing w/ the source on any error, and checks the SPIR-V w/ `spirv-val` when it's installed
    fn compiles(unit: &ShaderUnit, semantics: &[u32; SEMANTICS]) -> String {
        let glsl = unit.translate(semantics).unwrap();
        let words = compile(&glsl).unwrap_or_else(|error| panic!("{error}\n{glsl}"));
        static CHECKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let check = CHECKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("zakuro-translated-{}-{check}.spv", std::process::id()));
        std::fs::write(&path, words.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
        if let Ok(output) = std::process::Command::new("spirv-val").arg("--target-env").arg("vulkan1.3").arg(&path).output() {
            assert!(output.status.success(), "{}\n{glsl}", String::from_utf8_lossy(&output.stderr));
        }
        let _ = std::fs::remove_file(path);
        glsl
    }

    /// programs of nothing but arithmetic come out straight, w/ no dispatch, and compile
    #[test]
    fn straight_programs_compile() {
        let mut random = Random(11);
        for _ in 0..150 {
            let length = 1 + random.below(40);
            let mut program: Vec<u32> = (0..length).map(|_| arithmetic(&mut random)).collect();
            program.push(0x22 << 26);
            let unit = unit(&program, 0, &mut random);
            let glsl = compiles(&unit, &semantics(&mut random));
            assert!(!glsl.contains("switch"), "{glsl}");
        }
    }

    /// programs w/ flow of every kind, wherever it points, compile, the weird ones too, jumps out of ifs,
    /// calls that never return, breaks w/ no loop and runs past the end of the program
    #[test]
    fn programs_with_flow_compile() {
        let mut random = Random(12);
        let mut compiled = 0;
        for _ in 0..250 {
            let length = 4 + random.below(40);
            let mut program = Vec::new();
            for at in 0..length {
                program.push(if random.below(4) == 0 { flow(&mut random, at, length) } else { arithmetic(&mut random) });
            }
            program.push(0x22 << 26);
            let entry = random.below(4);
            let unit = unit(&program, entry, &mut random);
            // falling into the words after the program leaves it to the interpreter
            let semantics = semantics(&mut random);
            if unit.translate(&semantics).is_ok() {
                compiles(&unit, &semantics);
                compiled += 1;
            }
        }
        assert!(compiled > 150, "only {compiled} of 250 programs translated");
    }

    /// the programs a saved programs file (jit.rs's format) holds, as
    /// (fingerprint, entry, program words, descriptor words).
    fn saved_programs(bytes: &[u8]) -> Vec<(u64, u32, Vec<u32>, Vec<u32>)> {
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let mut found = Vec::new();
        if bytes.len() < 12 || &bytes[..4] != b"ZKVP" {
            return found;
        }
        let mut at = 12;
        for _ in 0..word(8) {
            let fingerprint = u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
            let (entry, program, descriptors) = (word(at + 8), word(at + 12) as usize, word(at + 16) as usize);
            at += 20;
            let words: Vec<u32> = (0..program + descriptors).map(|i| word(at + 4 * i)).collect();
            at += 4 * (program + descriptors);
            found.push((fingerprint, entry, words[..program].to_vec(), words[program..].to_vec()));
        }
        found
    }

    /// the sizes of the translations of the programs a saved programs file
    /// holds, ZAKURO_PROGRAMS naming it, written to ZAKURO_GLSL_DUMP when
    /// set. run with --ignored --nocapture.
    #[test]
    #[ignore]
    fn sizes_of_saved_programs() {
        let Some(path) = std::env::var_os("ZAKURO_PROGRAMS") else { return };
        let dump = std::env::var_os("ZAKURO_GLSL_DUMP").map(std::path::PathBuf::from);
        let semantics: [u32; SEMANTICS] = std::array::from_fn(|i| i as u32);
        for (fingerprint, entry, words, descriptors) in saved_programs(&std::fs::read(path).unwrap()) {
            let program = Program::from_saved(&words, &descriptors);
            if let Err(error) = structure(&program.ops, entry) {
                println!("{fingerprint:016X} from {entry:4}: dispatched, {error}");
            }
            match translate(&program, entry, &semantics, &ANY_LAYOUT) {
                Ok(glsl) => {
                    let compiled = compile(&glsl).map(|spirv| spirv.len() * 4);
                    println!(
                        "{fingerprint:016X} from {entry:4}: {:6} bytes {:5} lines, SPIR-V {:?}",
                        glsl.len(),
                        glsl.lines().count(),
                        compiled
                    );
                    if let Some(dump) = &dump {
                        std::fs::create_dir_all(dump).unwrap();
                        std::fs::write(dump.join(format!("{fingerprint:016X}-{entry}.vert")), &glsl).unwrap();
                    }
                }
                Err(error) => println!("{fingerprint:016X} from {entry:4}: not translated, {error}"),
            }
        }
    }

    /// the programs a saved programs file holds, ZAKURO_PROGRAMS naming it,
    /// structured, giving what the interpreter gives. run with --ignored.
    #[test]
    #[ignore]
    fn saved_programs_agree_with_the_interpreter() {
        let Some(path) = std::env::var_os("ZAKURO_PROGRAMS") else { return };
        let mut random = Random(32);
        for (fingerprint, entry, words, descriptors) in saved_programs(&std::fs::read(path).unwrap()) {
            for _ in 0..8 {
                let mut unit = ShaderUnit::new();
                unit.program[..words.len()].copy_from_slice(&words);
                unit.descriptors[..descriptors.len()].copy_from_slice(&descriptors);
                unit.entry_point = entry;
                uniforms(&mut unit, &mut random);
                unit.prepare();
                println!("{fingerprint:016X} {entry}");
                agrees(&unit, &mut random);
            }
        }
    }

    /// execution falling into the words after a program, which run to the
    /// end of the program memory, leaves the program to the interpreter.
    #[test]
    fn programs_running_into_the_rest_of_memory_stay_interpreted() {
        let mut random = Random(14);
        // a jump past the end into words of zero, each an add
        let program = [(0x2C << 26) | (1 << 22) | (8 << 10), 0x22 << 26];
        let unit = unit(&program, 0, &mut random);
        assert!(unit.translate(&semantics(&mut random)).is_err());
    }

    /// a program running into the last word and past it, inside a call whose end is just past the program,
    /// returns from the call there like the interpreter does
    #[test]
    fn a_call_can_end_past_the_program() {
        let mut random = Random(13);
        let mut program = vec![0u32; PROGRAM_SIZE];
        // call 4090 for 6 instructions, the end at 4096, then end
        program[0] = (0x24 << 26) | (4090 << 10) | 6;
        program[1] = 0x22 << 26;
        for word in &mut program[4090..] {
            *word = arithmetic(&mut random) & !(0x3F << 26) | (0x13 << 26);
        }
        let unit = unit(&program, 0, &mut random);
        let glsl = compiles(&unit, &semantics(&mut random));
        // the call returns there, so its flow nests
        assert!(!glsl.contains("switch"), "{glsl}");
        agrees(&unit, &mut random);
    }

    /// how statements left, as evaluate follows them.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Went {
        On,
        Broke,
        Ended,
    }

    /// runs statements on a vertex the way the GLSL printed from them
    /// does, each instruction done by the interpreter's own arithmetic, so
    /// the structure can be held up against the interpreter.
    fn evaluate(
        unit: &ShaderUnit,
        program: &Program,
        structure: &Structure,
        nodes: &[Node],
        state: &mut super::super::ShaderState,
        flags: &mut Vec<bool>,
    ) -> Went {
        use super::super::{arithmetic, flow_condition, multiply_add};
        for node in nodes {
            let taken = |at: u32, state: &super::super::ShaderState| flow_condition(unit, state, program.ops[at as usize].instruction);
            let went = match node {
                &Node::Op(at) => {
                    let op = &program.ops[at as usize];
                    match op.opcode {
                        OpCode::Nop | OpCode::SetEmit | OpCode::Emit => {}
                        OpCode::Mad | OpCode::MadI => multiply_add(unit, state, op),
                        _ => arithmetic(unit, state, op),
                    }
                    Went::On
                }
                Node::If(at, then, otherwise) => {
                    let body = if taken(*at, state) { then } else { otherwise };
                    evaluate(unit, program, structure, body, state, flags)
                }
                Node::Skip(at, body) => match taken(*at, state) {
                    true => Went::On,
                    false => evaluate(unit, program, structure, body, state, flags),
                },
                Node::Loop(at, body) => {
                    let integers = unit.int_uniforms[program.ops[*at as usize].instruction.integer_index() as usize & 3];
                    state.address[2] = integers[1] as i32;
                    let mut went = Went::On;
                    for _ in 0..=integers[0] {
                        match evaluate(unit, program, structure, body, state, flags) {
                            Went::On => state.address[2] = state.address[2].wrapping_add(integers[2] as i8 as i32),
                            Went::Broke => break,
                            Went::Ended => {
                                went = Went::Ended;
                                break;
                            }
                        }
                    }
                    went
                }
                &Node::Call(at, index) => match taken(at, state) {
                    true => evaluate(unit, program, structure, &structure.subroutines[index].body, state, flags),
                    false => Went::On,
                },
                &Node::Break(at) => match program.ops[at as usize].opcode == OpCode::Break || taken(at, state) {
                    true => Went::Broke,
                    false => Went::On,
                },
                Node::End => Went::Ended,
                &Node::Goto(at, flag) => {
                    if taken(at, state) {
                        flags[flag] = true;
                    }
                    Went::On
                }
                &Node::Reset(flag) => {
                    flags[flag] = false;
                    Went::On
                }
                Node::Guard(flag, body) => match flags[*flag] {
                    true => Went::On,
                    false => evaluate(unit, program, structure, body, state, flags),
                },
            };
            if went != Went::On {
                return went;
            }
        }
        Went::On
    }

    /// a float for an input or a uniform, now and then one of the values
    /// arithmetic treats specially.
    fn value(random: &mut Random) -> f32 {
        match random.below(24) {
            0 => 0.0,
            1 => -0.0,
            2 => f32::INFINITY,
            3 => f32::NAN,
            _ => (random.next() as f32 / (1u64 << 31) as f32) * 8.0 - 4.0,
        }
    }

    /// uniforms of every kind for a unit, loops of one to four times round.
    fn uniforms(unit: &mut ShaderUnit, random: &mut Random) {
        for uniform in unit.float_uniforms.iter_mut() {
            *uniform = std::array::from_fn(|_| value(random));
        }
        for integers in &mut unit.int_uniforms {
            *integers = [random.below(4) as u8, random.below(8) as u8, (random.below(5) as i8 - 2) as u8, 0];
        }
        unit.bool_uniforms = random.next() as u16;
    }

    /// the unit's program, structured, giving each of a few vertices what
    /// the interpreter gives it, bit for bit.
    fn agrees(unit: &ShaderUnit, random: &mut Random) {
        let program = unit.prepared().unwrap();
        let structure = structure(&program.ops, unit.entry_point).unwrap();
        for _ in 0..6 {
            let input: [super::super::Vec4; 16] = std::array::from_fn(|_| std::array::from_fn(|_| value(random)));
            let mut interpreted = super::super::ShaderState::new();
            interpreted.input = input;
            super::super::run(unit, &mut interpreted);
            let mut structured = super::super::ShaderState::new();
            structured.input = input;
            evaluate(unit, &program, &structure, &structure.main, &mut structured, &mut vec![false; structure.flags]);
            let bits = |state: &super::super::ShaderState| state.output.map(|register| register.map(f32::to_bits));
            assert_eq!(bits(&structured), bits(&interpreted), "{structure:#?}\n{:08X?}", &unit.program[..64]);
        }
    }

    /// a program whose flow nests, made up at random: ifs with and without
    /// else blocks, loops, jumps ahead, breaks, ends inside blocks, and
    /// calls of subroutines placed after the end, some called from several
    /// places and some breaking out of their callers' loops.
    struct Nested<'a> {
        random: &'a mut Random,
        words: Vec<u32>,
        /// the calls whose subroutine is not placed yet, by the word and
        /// the subroutine's number.
        calls: Vec<(usize, usize)>,
        /// each subroutine's, whether it is called inside a loop.
        subroutines: Vec<bool>,
        /// the subroutine being made, which calls only those after it, so
        /// none calls itself.
        making: Option<usize>,
        /// the jumps ahead open, each with the jumps out of statements
        /// inside it to where it goes.
        skips: Vec<Vec<usize>>,
    }

    impl Nested<'_> {
        fn condition(&mut self) -> u32 {
            self.random.below(1 << 4) << 22
        }

        /// statements, jumpable of the innermost jumps ahead open reachable
        /// with no block in between.
        fn statements(&mut self, depth: u32, in_loop: bool, looped: bool, jumpable: usize) {
            for _ in 0..1 + self.random.below(5) {
                if self.words.len() > 160 {
                    return;
                }
                let at = self.words.len();
                match if depth >= 4 { 0 } else { self.random.below(16) } {
                    // a jump out of the statements jumps ahead skip, to
                    // where one of them goes
                    3..=5 if jumpable > 0 => {
                        let level = self.skips.len() - 1 - self.random.below(jumpable as u32) as usize;
                        self.skips[level].push(at);
                        let opcode = if self.random.below(2) == 0 { 0x2C } else { 0x2D };
                        let word = (opcode << 26) | self.condition() | self.random.below(2);
                        self.words.push(word);
                    }
                    0..=5 => {
                        let word = arithmetic(self.random);
                        self.words.push(word);
                    }
                    6 => {
                        // a comparison, for the conditions to differ
                        let word = (0x2E << 26)
                            | (self.random.below(6) << 24)
                            | (self.random.below(6) << 21)
                            | (self.random.below(0x80) << 12)
                            | (self.random.below(0x20) << 7)
                            | self.random.below(128);
                        self.words.push(word);
                    }
                    7 | 8 => {
                        self.words.push(0);
                        self.statements(depth + 1, in_loop, looped, 0);
                        let destination = self.words.len() as u32;
                        if self.random.below(2) == 0 {
                            self.statements(depth + 1, in_loop, looped, 0);
                        }
                        let count = self.words.len() as u32 - destination;
                        let opcode = if self.random.below(2) == 0 { 0x27 } else { 0x28 };
                        self.words[at] = (opcode << 26) | self.condition() | (destination << 10) | count;
                    }
                    9 if !looped => {
                        self.words.push(0);
                        if self.random.below(4) != 0 {
                            self.statements(depth + 1, true, true, 0);
                        }
                        let last = self.words.len() as u32 - 1;
                        self.words[at] = (0x29 << 26) | (self.random.below(4) << 22) | (last << 10);
                    }
                    10 | 15 => {
                        self.words.push(0);
                        self.skips.push(Vec::new());
                        self.statements(depth + 1, in_loop, looped, jumpable + 1);
                        let destination = self.words.len() as u32;
                        let opcode = if self.random.below(2) == 0 { 0x2C } else { 0x2D };
                        self.words[at] = (opcode << 26) | self.condition() | (destination << 10) | self.random.below(2);
                        for jump in self.skips.pop().unwrap() {
                            self.words[jump] |= destination << 10;
                        }
                    }
                    11 | 12 => {
                        // a subroutine called before from as deep in loops,
                        // or a new one
                        let pick = self.random.below(4) as usize;
                        let reused = (0..self.subroutines.len()).filter(|&i| self.subroutines[i] == in_loop && self.making.is_none_or(|making| i > making)).nth(pick);
                        let number = reused.unwrap_or_else(|| {
                            self.subroutines.push(in_loop);
                            self.subroutines.len() - 1
                        });
                        self.calls.push((at, number));
                        let opcode = [0x24, 0x25, 0x26][self.random.below(3) as usize];
                        let condition = if opcode == 0x24 { 0 } else { self.condition() };
                        self.words.push((opcode << 26) | condition);
                    }
                    13 if in_loop => {
                        let word = if self.random.below(3) == 0 { 0x20 << 26 } else { (0x23 << 26) | self.condition() };
                        self.words.push(word);
                    }
                    14 if depth > 0 => self.words.push(0x22 << 26),
                    _ => {
                        let word = arithmetic(self.random);
                        self.words.push(word);
                    }
                }
            }
        }

        /// the program, its subroutines after its end.
        fn program(random: &mut Random) -> Vec<u32> {
            let mut nested = Nested { random, words: Vec::new(), calls: Vec::new(), subroutines: Vec::new(), making: None, skips: Vec::new() };
            nested.statements(0, false, false, 0);
            nested.words.push(0x22 << 26);
            let mut placed: Vec<Option<(u32, u32)>> = Vec::new();
            while let Some(&(_, number)) = nested.calls.iter().find(|&&(_, number)| placed.get(number).is_none_or(Option::is_none)) {
                let start = nested.words.len() as u32;
                let in_loop = nested.subroutines[number];
                nested.making = Some(number);
                // a subroutine runs no loop of its own, its caller may be
                // in one
                nested.statements(1, in_loop, true, 0);
                let end = nested.words.len() as u32;
                placed.resize(placed.len().max(number + 1), None);
                placed[number] = Some((start, end - start));
            }
            for &(at, number) in &nested.calls {
                let (start, count) = placed[number].unwrap();
                nested.words[at] |= (start << 10) | count;
            }
            nested.words
        }
    }

    /// programs whose flow nests are structured, compile with no dispatch,
    /// and give what the interpreter gives.
    #[test]
    fn nested_programs_are_structured_and_agree_with_the_interpreter() {
        let mut random = Random(21);
        let (mut functions, mut loops, mut escapes, mut guards, mut long) = (0, 0, 0, 0, 0);
        for _ in 0..300 {
            let program = Nested::program(&mut random);
            let mut unit = unit(&program, 0, &mut random);
            uniforms(&mut unit, &mut random);
            // subroutines called over and over in a loop can make a way
            // through longer than shade.vert runs, which the dispatch takes
            let structured = structure(&unit.prepared().unwrap().ops, 0);
            if structured.as_ref().is_err_and(|error| error.contains("instructions run")) {
                long += 1;
                continue;
            }
            assert!(structured.is_ok(), "{structured:?} {:08X?}", &program);
            let glsl = compiles(&unit, &semantics(&mut random));
            assert!(!glsl.contains("switch"), "{glsl}");
            functions += usize::from(glsl.contains("void call"));
            loops += usize::from(glsl.contains("for (uint"));
            let structure = structure(&unit.prepared().unwrap().ops, 0).unwrap();
            escapes += usize::from(structure.subroutines.iter().any(|subroutine| subroutine.escapes));
            guards += usize::from(structure.flags > 0);
            agrees(&unit, &mut random);
        }
        // the cases worth having came up
        assert!(
            functions > 20 && loops > 40 && escapes > 5 && guards > 10 && long < 10,
            "{functions} with functions, {loops} with loops, {escapes} breaking out of a subroutine, {guards} jumping out of skipped statements, {long} too long"
        );
    }

    /// of the programs with flow anywhere, those that are structured give
    /// what the interpreter gives.
    #[test]
    fn structured_programs_with_odd_flow_agree_with_the_interpreter() {
        let mut random = Random(22);
        let mut structured = 0;
        for _ in 0..400 {
            let length = 4 + random.below(40);
            let mut program = Vec::new();
            for at in 0..length {
                program.push(if random.below(4) == 0 { flow(&mut random, at, length) } else { arithmetic(&mut random) });
            }
            program.push(0x22 << 26);
            let entry = random.below(4);
            let mut unit = unit(&program, entry, &mut random);
            uniforms(&mut unit, &mut random);
            if structure(&unit.prepared().unwrap().ops, unit.entry_point).is_ok() {
                agrees(&unit, &mut random);
                structured += 1;
            }
        }
        assert!(structured > 60, "only {structured} of 400 programs structured");
    }

    /// a jump back, which makes a loop of its own, is left to the dispatch.
    #[test]
    fn flow_that_does_not_nest_is_dispatched() {
        let mut random = Random(23);
        let program = [arithmetic(&mut random) & !(0x3F << 26), (0x2C << 26) | (1 << 22), 0x22 << 26];
        let unit = unit(&program, 0, &mut random);
        assert!(structure(&unit.prepared().unwrap().ops, 0).is_err());
        assert!(compiles(&unit, &semantics(&mut random)).contains("switch"));
    }

    /// a loop long enough that shade.vert could stop in it is dispatched,
    /// which follows the stopping.
    #[test]
    fn loops_that_could_run_past_the_limit_are_dispatched() {
        let mut random = Random(24);
        // nops, which count but print nothing, and an add
        let mut program = vec![(0x29 << 26) | (300 << 10)];
        program.extend((0..299).map(|_| 0x21 << 26));
        program.push(arithmetic(&mut random) & !(0x3F << 26));
        program.push(0x22 << 26);
        let unit = unit(&program, 0, &mut random);
        assert!(structure(&unit.prepared().unwrap().ops, 0).is_err());
        assert!(compiles(&unit, &semantics(&mut random)).contains("switch"));
    }

    /// a translation longer than LARGEST is not made, the program is shaded
    /// on the CPU.
    #[test]
    fn translations_past_the_largest_are_not_made() {
        let mut random = Random(25);
        let mut program: Vec<u32> = (0..1000).map(|_| (0x18 << 26) | (arithmetic(&mut random) & 0x03FF_FFFF)).collect();
        program.push(0x22 << 26);
        let unit = unit(&program, 0, &mut random);
        let error = unit.translate(&semantics(&mut random)).unwrap_err();
        assert!(error.contains("bytes of GLSL"), "{error}");
    }
}
